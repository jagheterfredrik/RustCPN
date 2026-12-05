//! Minimal, dependency-free Mapbox Vector Tile (MVT 2.1) decoder.
//!
//! Decodes straight from the protobuf wire format into geometry rings in tile
//! units plus a small attribute map, which is all the renderer needs.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Str(String),
    Num(f64),
    Bool(bool),
}

impl Value {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Num(n) => Some(*n),
            Value::Str(s) => s.trim().parse().ok(),
            Value::Bool(_) => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeomType {
    Unknown,
    Point,
    Line,
    Polygon,
}

#[derive(Debug)]
pub struct Feature {
    /// Feature id (0 if absent); stable across the tiles a feature spans.
    pub id: u64,
    pub geom_type: GeomType,
    /// Points: one part per point. Lines: one part per linestring.
    /// Polygons: one part per ring (exterior rings and holes, open).
    pub parts: Vec<Vec<[i32; 2]>>,
    pub props: HashMap<String, Value>,
}

impl Feature {
    pub fn num(&self, key: &str) -> Option<f64> {
        self.props.get(key).and_then(Value::as_f64)
    }
    pub fn str(&self, key: &str) -> Option<&str> {
        self.props.get(key).and_then(Value::as_str)
    }
    /// S-57 list attributes come as "[3,4,3]"; return the first element.
    pub fn list_first(&self, key: &str) -> Option<i64> {
        let s = self.str(key)?;
        s.trim_matches(|c| c == '[' || c == ']')
            .split(',')
            .next()?
            .trim()
            .parse()
            .ok()
    }
}

#[derive(Debug)]
pub struct Layer {
    pub name: String,
    pub extent: u32,
    pub features: Vec<Feature>,
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, i: 0 }
    }
    fn done(&self) -> bool {
        self.i >= self.b.len()
    }
    fn varint(&mut self) -> anyhow::Result<u64> {
        let mut r = 0u64;
        let mut shift = 0;
        loop {
            let byte = *self
                .b
                .get(self.i)
                .ok_or_else(|| anyhow::anyhow!("truncated varint"))?;
            self.i += 1;
            r |= ((byte & 0x7f) as u64) << shift;
            if byte & 0x80 == 0 {
                return Ok(r);
            }
            shift += 7;
            if shift > 63 {
                anyhow::bail!("varint too long");
            }
        }
    }
    fn bytes(&mut self, n: usize) -> anyhow::Result<&'a [u8]> {
        let end = self.i + n;
        anyhow::ensure!(end <= self.b.len(), "truncated field");
        let s = &self.b[self.i..end];
        self.i = end;
        Ok(s)
    }
    /// Returns (field number, wire type, payload) where payload is the raw
    /// varint for wire type 0 and the slice for length-delimited / fixed.
    fn field(&mut self) -> anyhow::Result<(u32, Field<'a>)> {
        let key = self.varint()?;
        let num = (key >> 3) as u32;
        let f = match key & 7 {
            0 => Field::Varint(self.varint()?),
            1 => Field::Bytes(self.bytes(8)?),
            2 => {
                let n = self.varint()? as usize;
                Field::Bytes(self.bytes(n)?)
            }
            5 => Field::Bytes(self.bytes(4)?),
            w => anyhow::bail!("unsupported wire type {w}"),
        };
        Ok((num, f))
    }
}

enum Field<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

fn packed(b: &[u8]) -> anyhow::Result<Vec<u32>> {
    let mut r = Reader::new(b);
    let mut out = Vec::with_capacity(b.len());
    while !r.done() {
        out.push(r.varint()? as u32);
    }
    Ok(out)
}

fn zigzag(n: u32) -> i32 {
    ((n >> 1) as i32) ^ -((n & 1) as i32)
}

fn decode_value(b: &[u8]) -> anyhow::Result<Value> {
    let mut r = Reader::new(b);
    let mut v = Value::Str(String::new());
    while !r.done() {
        v = match r.field()? {
            (1, Field::Bytes(s)) => Value::Str(String::from_utf8_lossy(s).into_owned()),
            (2, Field::Bytes(s)) => Value::Num(f32::from_le_bytes(s.try_into()?) as f64),
            (3, Field::Bytes(s)) => Value::Num(f64::from_le_bytes(s.try_into()?)),
            (4, Field::Varint(n)) => Value::Num(n as i64 as f64),
            (5, Field::Varint(n)) => Value::Num(n as f64),
            (6, Field::Varint(n)) => Value::Num(((n >> 1) as i64 ^ -((n & 1) as i64)) as f64),
            (7, Field::Varint(n)) => Value::Bool(n != 0),
            _ => continue,
        };
    }
    Ok(v)
}

fn decode_geometry(cmds: &[u32], _gt: GeomType) -> Vec<Vec<[i32; 2]>> {
    let mut parts: Vec<Vec<[i32; 2]>> = Vec::new();
    let (mut x, mut y) = (0i32, 0i32);
    let mut i = 0;
    while i < cmds.len() {
        let id = cmds[i] & 7;
        let count = (cmds[i] >> 3) as usize;
        i += 1;
        match id {
            1 | 2 => {
                for _ in 0..count {
                    let (Some(&dx), Some(&dy)) = (cmds.get(i), cmds.get(i + 1)) else {
                        return parts;
                    };
                    i += 2;
                    x += zigzag(dx);
                    y += zigzag(dy);
                    // Every MoveTo starts a new part (each point of a
                    // multipoint is its own part); LineTo extends the last.
                    if id == 1 || parts.is_empty() {
                        parts.push(Vec::new());
                    }
                    parts.last_mut().unwrap().push([x, y]);
                }
            }
            7 => {} // ClosePath: rings are kept open.
            _ => return parts,
        }
    }
    parts
}

pub fn decode_tile(data: &[u8]) -> anyhow::Result<Vec<Layer>> {
    let mut layers: Vec<Layer> = Vec::new();
    let mut r = Reader::new(data);
    while !r.done() {
        if let (3, Field::Bytes(lb)) = r.field()? {
            add_layer(&mut layers, decode_layer(lb)?);
        }
    }
    Ok(layers)
}

/// Layers that carry a standard S-57 class under another name: detailed
/// survey depths come as `HG_DEPARE` / `HG_DEPCNT` where a dataset has them
/// (in place of `DEPARE` / `DEPCNT`). Of `HG_DEPARE` only the polygons with a
/// `SYMBOL` are the depth areas to draw; the others are a second, partial set.
fn alias(layer: &mut Layer) {
    match layer.name.as_str() {
        "HG_DEPARE" => {
            layer.name = "DEPARE".into();
            layer.features.retain(|f| f.props.contains_key("SYMBOL"));
        }
        "HG_DEPCNT" => layer.name = "DEPCNT".into(),
        _ => {}
    }
}

/// Add a decoded layer under its S-57 name, merging it into a layer of the
/// same name and extent already in the tile.
fn add_layer(layers: &mut Vec<Layer>, mut layer: Layer) {
    alias(&mut layer);
    match layers.iter_mut().find(|l| l.name == layer.name && l.extent == layer.extent) {
        Some(l) => l.features.append(&mut layer.features),
        None => layers.push(layer),
    }
}

fn decode_layer(b: &[u8]) -> anyhow::Result<Layer> {
    let mut r = Reader::new(b);
    let mut name = String::new();
    let mut extent = 4096;
    let mut keys = Vec::new();
    let mut values = Vec::new();
    let mut raw_features = Vec::new();
    while !r.done() {
        match r.field()? {
            (1, Field::Bytes(s)) => name = String::from_utf8_lossy(s).into_owned(),
            (2, Field::Bytes(s)) => raw_features.push(s),
            (3, Field::Bytes(s)) => keys.push(String::from_utf8_lossy(s).into_owned()),
            (4, Field::Bytes(s)) => values.push(decode_value(s)?),
            (5, Field::Varint(n)) => extent = n as u32,
            _ => {}
        }
    }
    let mut features = Vec::with_capacity(raw_features.len());
    for fb in raw_features {
        let mut r = Reader::new(fb);
        let mut tags = Vec::new();
        let mut gt = GeomType::Unknown;
        let mut geom = Vec::new();
        let mut id = 0;
        while !r.done() {
            match r.field()? {
                (1, Field::Varint(n)) => id = n,
                (2, Field::Bytes(s)) => tags = packed(s)?,
                (3, Field::Varint(n)) => {
                    gt = match n {
                        1 => GeomType::Point,
                        2 => GeomType::Line,
                        3 => GeomType::Polygon,
                        _ => GeomType::Unknown,
                    }
                }
                (4, Field::Bytes(s)) => geom = packed(s)?,
                _ => {}
            }
        }
        let mut props = HashMap::with_capacity(tags.len() / 2);
        for kv in tags.chunks_exact(2) {
            if let (Some(k), Some(v)) = (keys.get(kv[0] as usize), values.get(kv[1] as usize)) {
                props.insert(k.clone(), v.clone());
            }
        }
        features.push(Feature {
            id,
            geom_type: gt,
            parts: decode_geometry(&geom, gt),
            props,
        });
    }
    Ok(Layer {
        name,
        extent,
        features,
    })
}

#[cfg(test)]
mod alias_tests {
    use super::*;

    fn feat(id: u64, props: &[(&str, f64)]) -> Feature {
        Feature {
            id,
            geom_type: GeomType::Polygon,
            parts: Vec::new(),
            props: props.iter().map(|(k, v)| (k.to_string(), Value::Num(*v))).collect(),
        }
    }

    #[test]
    fn survey_depth_layers_join_s57_layers() {
        let mut layers = Vec::new();
        add_layer(&mut layers, Layer { name: "DEPARE".into(), extent: 4096, features: vec![feat(1, &[("DRVAL1", 3.0)])] });
        add_layer(
            &mut layers,
            Layer {
                name: "HG_DEPARE".into(),
                extent: 4096,
                features: vec![feat(2, &[("DRVAL1", 0.0), ("SYMBOL", 210.0)]), feat(3, &[("DRVAL1", 6.0)])],
            },
        );
        add_layer(&mut layers, Layer { name: "HG_DEPCNT".into(), extent: 4096, features: vec![feat(4, &[("VALDCO", 2.0)])] });
        let names: Vec<&str> = layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["DEPARE", "DEPCNT"]);
        let ids: Vec<u64> = layers[0].features.iter().map(|f| f.id).collect();
        assert_eq!(ids, [1, 2], "HG_DEPARE without SYMBOL is dropped");
    }
}
