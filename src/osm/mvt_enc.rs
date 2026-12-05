//! Minimal, dependency-free Mapbox Vector Tile (MVT 2.1) encoder: the
//! protobuf wire format written by hand, mirroring `crate::mvt`'s decoder.

use std::collections::{BTreeMap, HashMap};

use super::s57map::Val;

pub const EXTENT: u32 = 4096;

/// Geometry in tile units (y down). Polygon rings are open; exterior rings
/// must have positive shoelace area (clockwise on screen), holes negative.
#[derive(Debug, Clone, PartialEq)]
pub enum TileGeom {
    Point([i32; 2]),
    Lines(Vec<Vec<[i32; 2]>>),
    /// Rings in order: each exterior followed by its holes.
    Polygons(Vec<Vec<[i32; 2]>>),
}

#[derive(Default)]
struct LayerEnc {
    keys: Vec<String>,
    key_idx: HashMap<String, u32>,
    values: Vec<Val>,
    val_idx: HashMap<String, u32>,
    features: Vec<Vec<u8>>,
}

/// One tile being built, layer by layer.
#[derive(Default)]
pub struct TileEnc {
    layers: BTreeMap<String, LayerEnc>,
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn key(out: &mut Vec<u8>, field: u32, wire: u8) {
    varint(out, ((field as u64) << 3) | wire as u64);
}

fn bytes_field(out: &mut Vec<u8>, field: u32, b: &[u8]) {
    key(out, field, 2);
    varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

fn uint_field(out: &mut Vec<u8>, field: u32, v: u64) {
    key(out, field, 0);
    varint(out, v);
}

fn zigzag(n: i32) -> u32 {
    ((n << 1) ^ (n >> 31)) as u32
}

fn command(id: u32, count: usize) -> u32 {
    (id & 7) | ((count as u32) << 3)
}

/// The command/parameter integers of a geometry.
pub fn encode_geometry(g: &TileGeom) -> Vec<u32> {
    let mut out = Vec::new();
    let mut cur = [0i32, 0i32];
    let push = |out: &mut Vec<u32>, p: [i32; 2], cur: &mut [i32; 2]| {
        out.push(zigzag(p[0] - cur[0]));
        out.push(zigzag(p[1] - cur[1]));
        *cur = p;
    };
    match g {
        TileGeom::Point(p) => {
            out.push(command(1, 1));
            push(&mut out, *p, &mut cur);
        }
        TileGeom::Lines(lines) => {
            for l in lines.iter().filter(|l| l.len() >= 2) {
                out.push(command(1, 1));
                push(&mut out, l[0], &mut cur);
                out.push(command(2, l.len() - 1));
                for &p in &l[1..] {
                    push(&mut out, p, &mut cur);
                }
            }
        }
        TileGeom::Polygons(rings) => {
            for r in rings.iter().filter(|r| r.len() >= 3) {
                out.push(command(1, 1));
                push(&mut out, r[0], &mut cur);
                out.push(command(2, r.len() - 1));
                for &p in &r[1..] {
                    push(&mut out, p, &mut cur);
                }
                out.push(command(7, 1));
            }
        }
    }
    out
}

fn encode_value(v: &Val) -> Vec<u8> {
    let mut b = Vec::new();
    match v {
        Val::Str(s) => bytes_field(&mut b, 1, s.as_bytes()),
        Val::Num(x) => {
            key(&mut b, 3, 1);
            b.extend_from_slice(&x.to_le_bytes());
        }
        Val::Int(i) if *i >= 0 => uint_field(&mut b, 5, *i as u64),
        Val::Int(i) => uint_field(&mut b, 6, ((*i << 1) ^ (*i >> 63)) as u64),
    }
    b
}

fn value_key(v: &Val) -> String {
    match v {
        Val::Str(s) => format!("s{s}"),
        Val::Num(x) => format!("f{}", x.to_bits()),
        Val::Int(i) => format!("i{i}"),
    }
}

impl TileEnc {
    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    pub fn add(&mut self, layer: &str, id: u64, attrs: &[(&str, Val)], geom: &TileGeom) {
        let cmds = encode_geometry(geom);
        if cmds.is_empty() {
            return;
        }
        let l = self.layers.entry(layer.to_string()).or_default();
        let mut tags = Vec::with_capacity(attrs.len() * 2);
        for (k, v) in attrs {
            let ki = *l.key_idx.entry(k.to_string()).or_insert_with(|| {
                l.keys.push(k.to_string());
                l.keys.len() as u32 - 1
            });
            let vi = *l.val_idx.entry(value_key(v)).or_insert_with(|| {
                l.values.push(v.clone());
                l.values.len() as u32 - 1
            });
            tags.push(ki);
            tags.push(vi);
        }
        let mut f = Vec::new();
        uint_field(&mut f, 1, id);
        if !tags.is_empty() {
            let mut packed = Vec::new();
            for t in tags {
                varint(&mut packed, t as u64);
            }
            bytes_field(&mut f, 2, &packed);
        }
        let gt = match geom {
            TileGeom::Point(_) => 1,
            TileGeom::Lines(_) => 2,
            TileGeom::Polygons(_) => 3,
        };
        uint_field(&mut f, 3, gt);
        let mut packed = Vec::new();
        for c in cmds {
            varint(&mut packed, c as u64);
        }
        bytes_field(&mut f, 4, &packed);
        l.features.push(f);
    }

    /// The encoded tile (layers in name order).
    pub fn finish(self) -> Vec<u8> {
        let mut tile = Vec::new();
        for (name, l) in self.layers {
            let mut b = Vec::new();
            uint_field(&mut b, 15, 2);
            bytes_field(&mut b, 1, name.as_bytes());
            for f in &l.features {
                bytes_field(&mut b, 2, f);
            }
            for k in &l.keys {
                bytes_field(&mut b, 3, k.as_bytes());
            }
            for v in &l.values {
                bytes_field(&mut b, 4, &encode_value(v));
            }
            uint_field(&mut b, 5, EXTENT as u64);
            bytes_field(&mut tile, 3, &b);
        }
        tile
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mvt::{self, GeomType, Value};

    #[test]
    fn geometry_commands_match_spec_examples() {
        // MVT 2.1 spec examples (section 4.3.5).
        assert_eq!(encode_geometry(&TileGeom::Point([25, 17])), vec![9, 50, 34]);
        assert_eq!(encode_geometry(&TileGeom::Lines(vec![vec![[2, 2], [2, 10], [10, 10]]])), vec![9, 4, 4, 18, 0, 16, 16, 0]);
        assert_eq!(encode_geometry(&TileGeom::Polygons(vec![vec![[3, 6], [8, 12], [20, 34]]])), vec![9, 6, 12, 18, 10, 12, 24, 44, 15]);
    }

    #[test]
    fn roundtrip_through_decoder() {
        let mut t = TileEnc::default();
        let attrs = [("OBJNAM", Val::Str("Ö".into())), ("CATLAM", Val::Int(2)), ("VALNMR", Val::Num(7.5)), ("X", Val::Int(-3))];
        t.add("BOYLAT", 77, &attrs, &TileGeom::Point([100, 200]));
        t.add("BOYLAT", 78, &attrs[1..2], &TileGeom::Point([-10, 4100]));
        t.add("COALNE", 5, &[], &TileGeom::Lines(vec![vec![[0, 0], [10, 0], [10, 10]], vec![[50, 50], [60, 60]]]));
        let rings = vec![vec![[0, 0], [100, 0], [100, 100], [0, 100]], vec![[20, 20], [20, 40], [40, 40], [40, 20]]];
        t.add("LNDARE_POLYGON", 9, &[], &TileGeom::Polygons(rings.clone()));
        let data = t.finish();
        let layers = mvt::decode_tile(&data).unwrap();
        let names: Vec<&str> = layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["BOYLAT", "COALNE", "LNDARE_POLYGON"]);
        let b = &layers[0];
        assert_eq!(b.extent, 4096);
        assert_eq!(b.features.len(), 2);
        let f = &b.features[0];
        assert_eq!(f.id, 77);
        assert_eq!(f.geom_type, GeomType::Point);
        assert_eq!(f.parts, vec![vec![[100, 200]]]);
        assert_eq!(f.str("OBJNAM"), Some("Ö"));
        assert_eq!(f.num("CATLAM"), Some(2.0));
        assert_eq!(f.num("VALNMR"), Some(7.5));
        assert_eq!(f.props.get("X"), Some(&Value::Num(-3.0)));
        assert_eq!(b.features[1].parts, vec![vec![[-10, 4100]]]);
        let c = &layers[1].features[0];
        assert_eq!(c.geom_type, GeomType::Line);
        assert_eq!(c.parts, vec![vec![[0, 0], [10, 0], [10, 10]], vec![[50, 50], [60, 60]]]);
        let p = &layers[2].features[0];
        assert_eq!(p.geom_type, GeomType::Polygon);
        assert_eq!(p.parts, rings);
    }
}
