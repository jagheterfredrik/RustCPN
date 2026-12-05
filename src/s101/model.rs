//! Turns the S-57 features of one MVT tile into S-101 features: class and
//! attribute codes through the feature catalogue's S-57 aliases, attribute
//! paths through complex attributes, and co-located structures and
//! equipment (a buoy with its light and topmark) linked up.

use std::collections::HashMap;

use super::fc::Fc;
use crate::mvt::{Feature, GeomType, Value};

/// How a feature's drawing instructions are used.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Everything the rules emit.
    Full,
    /// Only line instructions: the tile publishes just the outline of an area.
    Edges,
    /// Only point and text instructions: the label point of an area.
    Anchor,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Prim {
    Point,
    MultiPoint,
    Curve,
    Surface,
}

impl Prim {
    pub fn spatial_type(self, parts: usize) -> &'static str {
        match self {
            Prim::Point => "Point",
            Prim::MultiPoint => "MultiPoint",
            Prim::Curve if parts > 1 => "CompositeCurve",
            Prim::Curve => "Curve",
            Prim::Surface => "Surface",
        }
    }
}

pub struct Feature101 {
    pub code: String,
    pub mode: Mode,
    pub prim: Prim,
    /// (attribute path "a:1;b:1", simple attribute code) → values.
    pub attrs: HashMap<(String, String), Vec<String>>,
    /// (path, complex attribute code) → count.
    pub complex: HashMap<(String, String), u32>,
    /// Index of the source MVT feature in its layer: (layer, feature).
    pub src: (usize, usize),
    /// Spatial shared with co-located features.
    pub spatial: usize,
    pub structure: Option<usize>,
    pub equipment: Vec<usize>,
    /// Depth of a sounding (Z of its points).
    pub z: Option<f64>,
    /// S-57 SCAMIN: hidden at scales smaller than 1:scamin.
    pub scamin: Option<f64>,
}

impl Feature101 {
    fn set(&mut self, chain: &[String], code: &str, values: Vec<String>) {
        if values.is_empty() {
            return;
        }
        let mut path = String::new();
        for c in chain {
            self.complex.entry((path.clone(), c.clone())).or_insert(1);
            if !path.is_empty() {
                path.push(';');
            }
            path.push_str(c);
            path.push_str(":1");
        }
        self.attrs.insert((path, code.to_string()), values);
    }
}

/// Precomputed lookups from S-57 acronyms to S-101 codes.
pub struct Mapper {
    /// S-57 class → S-101 feature codes.
    classes: HashMap<String, Vec<String>>,
    simple_alias: HashMap<String, Vec<String>>,
    complex_alias: HashMap<String, String>,
    /// Feature code → simple attribute code → complex chains leading to it.
    paths: HashMap<String, HashMap<String, Vec<Vec<String>>>>,
}

const STRUCTURE_WORDS: [&str; 10] =
    ["Buoy", "Beacon", "Landmark", "LightFloat", "LightVessel", "Pile", "OffshorePlatform", "SiloTank", "Building", "Pylon"];

pub fn is_structure(code: &str) -> bool {
    STRUCTURE_WORDS.iter().any(|w| code.contains(w))
}

fn parse_values(v: &Value) -> Vec<String> {
    match v {
        Value::Num(n) => vec![fmt_num(*n)],
        Value::Bool(b) => vec![if *b { "1".into() } else { "0".into() }],
        Value::Str(s) => {
            let t = s.trim();
            if t.starts_with('[') && t.ends_with(']') {
                t[1..t.len() - 1].split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
            } else if t.is_empty() {
                Vec::new()
            } else if t.contains(',') && t.split(',').all(|p| p.trim().parse::<i64>().is_ok()) {
                t.split(',').map(|x| x.trim().to_string()).collect()
            } else {
                vec![t.to_string()]
            }
        }
    }
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        let s = format!("{n:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Even-odd point-in-polygon test over all rings.
fn inside(rings: &[Vec<[i32; 2]>], p: [i32; 2]) -> bool {
    let (x, y) = (p[0] as f64, p[1] as f64);
    let mut c = false;
    for r in rings {
        let n = r.len();
        for i in 0..n {
            let (a, b) = (r[i], r[(i + 1) % n]);
            let (ay, by) = (a[1] as f64, b[1] as f64);
            if (ay > y) != (by > y) {
                let xi = a[0] as f64 + (y - ay) / (by - ay) * (b[0] - a[0]) as f64;
                if x < xi {
                    c = !c;
                }
            }
        }
    }
    c
}

/// The S-57 class a combined buoy or beacon layer stands for.
fn classify_mark(f: &Feature, buoy: bool) -> &'static str {
    let colours: Vec<i64> = f
        .props
        .get("COLOUR")
        .map(parse_values)
        .unwrap_or_default()
        .iter()
        .filter_map(|s| s.parse().ok())
        .collect();
    let has = |k: &str| f.props.contains_key(k);
    let pick = |b: &'static str, c: &'static str| if buoy { b } else { c };
    if has("CATLAM") {
        pick("BOYLAT", "BCNLAT")
    } else if has("CATCAM") {
        pick("BOYCAR", "BCNCAR")
    } else if colours == [2, 3, 2] {
        pick("BOYISD", "BCNISD")
    } else if colours.starts_with(&[3, 1]) {
        pick("BOYSAW", "BCNSAW")
    } else {
        pick("BOYSPP", "BCNSPP")
    }
}

impl Mapper {
    pub fn new(fc: &Fc) -> Self {
        let mut classes: HashMap<String, Vec<String>> = HashMap::new();
        let mut codes: Vec<&String> = fc.features.keys().collect();
        codes.sort();
        for code in codes {
            for a in &fc.features[code].aliases {
                classes.entry(a.clone()).or_default().push(code.clone());
            }
        }
        let mut simple_alias: HashMap<String, Vec<String>> = HashMap::new();
        for s in fc.simple.values() {
            for a in &s.aliases {
                simple_alias.entry(a.clone()).or_default().push(s.code.clone());
            }
        }
        let mut complex_alias = HashMap::new();
        for c in fc.complex.values() {
            for a in &c.aliases {
                complex_alias.insert(a.clone(), c.code.clone());
            }
        }
        let mut paths = HashMap::new();
        for (code, ft) in &fc.features {
            let mut m: HashMap<String, Vec<Vec<String>>> = HashMap::new();
            for (chain, simple) in fc.attr_paths(&ft.bindings) {
                m.entry(simple).or_default().push(chain);
            }
            paths.insert(code.clone(), m);
        }
        Mapper { classes, simple_alias, complex_alias, paths }
    }

    /// The chain to `simple` in feature `ft`, preferring one through a
    /// complex attribute carrying the same S-57 alias.
    fn chain(&self, fc: &Fc, ft: &str, simple: &str, s57: &str) -> Option<Vec<String>> {
        let chains = self.paths.get(ft)?.get(simple)?;
        chains
            .iter()
            .find(|c| c.iter().any(|x| fc.complex.get(x).is_some_and(|ca| ca.aliases.iter().any(|a| a == s57))))
            .or_else(|| chains.first())
            .cloned()
    }

    fn add_attr(&self, fc: &Fc, f: &mut Feature101, key: &str, v: &Value) {
        let values = parse_values(v);
        if values.is_empty() {
            return;
        }
        if let Some(simples) = self.simple_alias.get(key) {
            for s in simples {
                if let Some(chain) = self.chain(fc, &f.code, s, key) {
                    f.set(&chain, s, values);
                    return;
                }
            }
        }
        // An S-57 attribute that became a complex attribute (SECTR1 →
        // sectorLimitOne/sectorBearing): fill its first required member.
        if let Some(c) = self.complex_alias.get(key) {
            let Some(first) = fc.complex.get(c).and_then(|ca| ca.bindings.iter().find(|b| fc.simple.contains_key(&b.attr)))
            else {
                return;
            };
            let Some(chains) = self.paths.get(&f.code).and_then(|m| m.get(&first.attr)) else { return };
            if let Some(chain) = chains.iter().find(|ch| ch.last() == Some(c)) {
                f.set(&chain.clone(), &first.attr.clone(), values);
            }
        }
    }

    /// The S-101 features of one tile. `layers` are (name, features).
    pub fn tile(&self, fc: &Fc, layers: &[(&str, &[Feature])]) -> (Vec<Feature101>, Vec<Vec<usize>>) {
        let mut out: Vec<Feature101> = Vec::new();
        // Point position → spatial index, so co-located features share one.
        let mut at: HashMap<[i32; 2], usize> = HashMap::new();
        let mut spatial_features: Vec<Vec<usize>> = Vec::new();
        let mut topmarks: Vec<([i32; 2], &Feature)> = Vec::new();
        let point_layers: std::collections::HashSet<String> = layers
            .iter()
            .filter_map(|(n, _)| n.strip_suffix("_POINT").map(str::to_string))
            .collect();

        for (li, (name, feats)) in layers.iter().enumerate() {
            if name.ends_with("_LINE_CUT") || name.starts_with("HG_") || *name == "LIGHT_SECTORS" {
                continue;
            }
            let base = ["_POLYGON", "_AREA", "_POINT", "_LINE"]
                .iter()
                .find_map(|s| name.strip_suffix(s))
                .unwrap_or(name);
            for (fi, f) in feats.iter().enumerate() {
                let class: &str = match base {
                    "BOYS" => classify_mark(f, true),
                    "BEACONS" => classify_mark(f, false),
                    "LIGHTHOUSES" => "LNDMRK",
                    b => b,
                };
                if class == "TOPMAR" && f.geom_type == GeomType::Point {
                    if let Some(p) = f.parts.first().and_then(|p| p.first()) {
                        topmarks.push((*p, f));
                    }
                    continue;
                }
                let Some(cands) = self.classes.get(class) else { continue };
                let geom = f.geom_type;
                let wants = match geom {
                    GeomType::Point if class == "SOUNDG" => "pointSet",
                    GeomType::Point => "point",
                    GeomType::Line => "curve",
                    GeomType::Polygon => "surface",
                    GeomType::Unknown => continue,
                };
                let code = if class == "LIGHTS" {
                    let cat = f.props.get("CATLIT").map(parse_values).unwrap_or_default();
                    if cat.iter().any(|c| c == "6") {
                        "LightAirObstruction".to_string()
                    } else if f.props.contains_key("SECTR1") && f.props.contains_key("SECTR2") {
                        "LightSectored".to_string()
                    } else {
                        "LightAllAround".to_string()
                    }
                } else {
                    cands
                        .iter()
                        .find(|c| fc.features[*c].primitives.iter().any(|p| p == wants))
                        .unwrap_or(&cands[0])
                        .clone()
                };
                let Some(ft) = fc.features.get(&code) else { continue };
                let permits = |p: &str| ft.primitives.iter().any(|x| x == p);
                let (prim, mode) = match geom {
                    GeomType::Point if permits("pointSet") && class == "SOUNDG" => (Prim::MultiPoint, Mode::Full),
                    GeomType::Point if permits("point") => (Prim::Point, Mode::Full),
                    GeomType::Point if permits("surface") => (Prim::Surface, Mode::Anchor),
                    GeomType::Point => continue,
                    GeomType::Line if permits("curve") => (Prim::Curve, Mode::Full),
                    GeomType::Line if permits("surface") => (Prim::Surface, Mode::Edges),
                    GeomType::Line => continue,
                    GeomType::Polygon if permits("surface") => {
                        // For an area-only class a separate label-point layer
                        // carries the area's symbols and text; don't repeat
                        // them per tile piece.
                        let label_points = point_layers.contains(base) && !permits("point");
                        (Prim::Surface, if label_points { Mode::Edges } else { Mode::Full })
                    }
                    GeomType::Polygon if permits("curve") => (Prim::Curve, Mode::Full),
                    _ => continue,
                };
                let spatial = if matches!(prim, Prim::Point) {
                    let p = f.parts.first().and_then(|p| p.first()).copied().unwrap_or([0, 0]);
                    *at.entry(p).or_insert_with(|| {
                        spatial_features.push(Vec::new());
                        spatial_features.len() - 1
                    })
                } else {
                    spatial_features.push(Vec::new());
                    spatial_features.len() - 1
                };
                let mut g = Feature101 {
                    code,
                    mode,
                    prim,
                    attrs: HashMap::new(),
                    complex: HashMap::new(),
                    src: (li, fi),
                    spatial,
                    structure: None,
                    equipment: Vec::new(),
                    z: None,
                    scamin: f.num("SCAMIN").filter(|&v| v > 0.0),
                };
                let mut keys: Vec<&String> = f.props.keys().collect();
                keys.sort();
                for k in keys {
                    self.add_attr(fc, &mut g, k, &f.props[k]);
                }
                if base == "LIGHTHOUSES" {
                    self.add_attr(fc, &mut g, "CATLMK", &Value::Num(17.0));
                }
                if g.attrs.keys().any(|(p, c)| c == "name" && p.starts_with("featureName")) {
                    if let Some(chain) = self.chain(fc, &g.code, "nameUsage", "") {
                        g.set(&chain, "nameUsage", vec!["1".into()]);
                    }
                }
                if prim == Prim::MultiPoint {
                    g.z = ["ZVALUE", "VALSOU", "DEPTH"].iter().find_map(|k| f.num(k));
                }
                spatial_features[spatial].push(out.len());
                out.push(g);
            }
        }

        // S-101 hazards carry the depth around them; S-57 leaves that to the
        // depth area the hazard lies in.
        let areas: Vec<(f64, &Vec<Vec<[i32; 2]>>)> = layers
            .iter()
            .filter(|(n, _)| *n == "DEPARE" || *n == "DEPARE_POLYGON")
            .flat_map(|(_, fs)| fs.iter())
            .filter(|f| f.geom_type == GeomType::Polygon)
            .filter_map(|f| Some((f.num("DRVAL1")?, &f.parts)))
            .collect();
        for g in out.iter_mut().filter(|g| g.prim == Prim::Point) {
            let Some(chain) = self.paths.get(&g.code).and_then(|m| m.get("surroundingDepth")).and_then(|c| c.first().cloned())
            else {
                continue;
            };
            let (li, fi) = g.src;
            let Some(p) = layers[li].1[fi].parts.first().and_then(|p| p.first()) else { continue };
            let depth = areas.iter().filter(|(_, rings)| inside(rings, *p)).map(|(d, _)| *d).reduce(f64::min);
            if let Some(d) = depth {
                g.set(&chain, "surroundingDepth", vec![fmt_num(d)]);
            }
        }

        // Link structures and their equipment at the same position.
        for members in &spatial_features {
            if members.len() < 2 {
                continue;
            }
            let Some(&s) = members.iter().find(|&&i| is_structure(&out[i].code)) else { continue };
            for &e in members {
                if e != s && !is_structure(&out[e].code) {
                    out[e].structure = Some(s);
                    out[s].equipment.push(e);
                }
            }
        }
        // S-57 topmarks are separate features; S-101 makes them a complex
        // attribute of the buoy or beacon they stand on.
        for (p, t) in topmarks {
            let Some(&sp) = at.get(&p) else { continue };
            let Some(&s) = spatial_features[sp].iter().find(|&&i| is_structure(&out[i].code)) else { continue };
            let code = out[s].code.clone();
            for (k57, k101) in [("TOPSHP", "topmarkDaymarkShape"), ("COLOUR", "colour"), ("COLPAT", "colourPattern")] {
                let Some(v) = t.props.get(k57) else { continue };
                if let Some(chain) =
                    self.paths.get(&code).and_then(|m| m.get(k101)).and_then(|cs| cs.iter().find(|c| c.first().is_some_and(|x| x == "topmark")))
                {
                    out[s].set(&chain.clone(), k101, parse_values(v));
                }
            }
        }
        (out, spatial_features)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FC: &str = r#"<?xml version="1.0"?>
<S100FC:S100_FC_FeatureCatalogue xmlns:S100FC="x" xmlns:S100Base="y" xmlns:xsi="z">
 <S100FC:S100_FC_SimpleAttribute><S100FC:code>depthRangeMinimumValue</S100FC:code><S100FC:alias>DRVAL1</S100FC:alias><S100FC:valueType>real</S100FC:valueType></S100FC:S100_FC_SimpleAttribute>
 <S100FC:S100_FC_SimpleAttribute><S100FC:code>name</S100FC:code><S100FC:alias>OBJNAM</S100FC:alias><S100FC:valueType>text</S100FC:valueType></S100FC:S100_FC_SimpleAttribute>
 <S100FC:S100_FC_SimpleAttribute><S100FC:code>nameUsage</S100FC:code><S100FC:valueType>enumeration</S100FC:valueType></S100FC:S100_FC_SimpleAttribute>
 <S100FC:S100_FC_SimpleAttribute><S100FC:code>colour</S100FC:code><S100FC:alias>COLOUR</S100FC:alias><S100FC:valueType>enumeration</S100FC:valueType></S100FC:S100_FC_SimpleAttribute>
 <S100FC:S100_FC_SimpleAttribute><S100FC:code>topmarkDaymarkShape</S100FC:code><S100FC:alias>TOPSHP</S100FC:alias><S100FC:valueType>enumeration</S100FC:valueType></S100FC:S100_FC_SimpleAttribute>
 <S100FC:S100_FC_SimpleAttribute><S100FC:code>sectorBearing</S100FC:code><S100FC:valueType>real</S100FC:valueType></S100FC:S100_FC_SimpleAttribute>
 <S100FC:S100_FC_ComplexAttribute><S100FC:code>featureName</S100FC:code>
  <S100FC:subAttributeBinding><S100FC:attribute ref="name"/></S100FC:subAttributeBinding>
  <S100FC:subAttributeBinding><S100FC:attribute ref="nameUsage"/></S100FC:subAttributeBinding></S100FC:S100_FC_ComplexAttribute>
 <S100FC:S100_FC_ComplexAttribute><S100FC:code>topmark</S100FC:code><S100FC:alias>TOPMAR</S100FC:alias>
  <S100FC:subAttributeBinding><S100FC:attribute ref="colour"/></S100FC:subAttributeBinding>
  <S100FC:subAttributeBinding><S100FC:attribute ref="topmarkDaymarkShape"/></S100FC:subAttributeBinding></S100FC:S100_FC_ComplexAttribute>
 <S100FC:S100_FC_ComplexAttribute><S100FC:code>sectorLimitOne</S100FC:code><S100FC:alias>SECTR1</S100FC:alias>
  <S100FC:subAttributeBinding><S100FC:attribute ref="sectorBearing"/></S100FC:subAttributeBinding></S100FC:S100_FC_ComplexAttribute>
 <S100FC:S100_FC_FeatureType><S100FC:code>DepthArea</S100FC:code><S100FC:alias>DEPARE</S100FC:alias>
  <S100FC:attributeBinding><S100FC:attribute ref="depthRangeMinimumValue"/></S100FC:attributeBinding>
  <S100FC:permittedPrimitives>surface</S100FC:permittedPrimitives></S100FC:S100_FC_FeatureType>
 <S100FC:S100_FC_FeatureType><S100FC:code>LateralBuoy</S100FC:code><S100FC:alias>BOYLAT</S100FC:alias>
  <S100FC:attributeBinding><S100FC:attribute ref="colour"/></S100FC:attributeBinding>
  <S100FC:attributeBinding><S100FC:attribute ref="featureName"/></S100FC:attributeBinding>
  <S100FC:attributeBinding><S100FC:attribute ref="topmark"/></S100FC:attributeBinding>
  <S100FC:permittedPrimitives>point</S100FC:permittedPrimitives></S100FC:S100_FC_FeatureType>
 <S100FC:S100_FC_FeatureType><S100FC:code>LightSectored</S100FC:code><S100FC:alias>LIGHTS</S100FC:alias>
  <S100FC:attributeBinding><S100FC:attribute ref="sectorLimitOne"/></S100FC:attributeBinding>
  <S100FC:permittedPrimitives>point</S100FC:permittedPrimitives></S100FC:S100_FC_FeatureType>
</S100FC:S100_FC_FeatureCatalogue>"#;

    fn feat(geom: GeomType, parts: Vec<Vec<[i32; 2]>>, props: &[(&str, Value)]) -> Feature {
        Feature { id: 1, geom_type: geom, parts, props: props.iter().map(|(k, v)| (k.to_string(), v.clone())).collect() }
    }

    #[test]
    fn maps_classes_attributes_and_topmarks() {
        let fc = Fc::parse(FC).unwrap();
        let m = Mapper::new(&fc);
        let square = vec![vec![[0, 0], [100, 0], [100, 100], [0, 100]]];
        let depare = [feat(GeomType::Polygon, square, &[("DRVAL1", Value::Num(3.0))])];
        let buoy = [feat(
            GeomType::Point,
            vec![vec![[50, 50]]],
            &[("COLOUR", Value::Str("[4]".into())), ("OBJNAM", Value::Str("Kobben".into()))],
        )];
        let top = [feat(GeomType::Point, vec![vec![[50, 50]]], &[("TOPSHP", Value::Num(1.0))])];
        let light = [feat(
            GeomType::Point,
            vec![vec![[50, 50]]],
            &[("SECTR1", Value::Num(120.5)), ("SECTR2", Value::Num(200.0))],
        )];
        let layers: Vec<(&str, &[Feature])> =
            vec![("DEPARE", &depare[..]), ("BOYLAT", &buoy[..]), ("TOPMAR", &top[..]), ("LIGHTS", &light[..])];
        let (fs, spatial) = m.tile(&fc, &layers);
        assert_eq!(fs.len(), 3);
        let key = |p: &str, c: &str| (p.to_string(), c.to_string());

        assert_eq!(fs[0].code, "DepthArea");
        assert_eq!(fs[0].prim, Prim::Surface);
        assert_eq!(fs[0].attrs[&key("", "depthRangeMinimumValue")], ["3"]);

        let b = &fs[1];
        assert_eq!(b.code, "LateralBuoy");
        assert_eq!(b.attrs[&key("", "colour")], ["4"]);
        assert_eq!(b.attrs[&key("featureName:1", "name")], ["Kobben"]);
        assert_eq!(b.attrs[&key("featureName:1", "nameUsage")], ["1"]);
        assert_eq!(b.complex[&key("", "featureName")], 1);
        assert_eq!(b.attrs[&key("topmark:1", "topmarkDaymarkShape")], ["1"]);
        assert_eq!(b.equipment, vec![2]);

        let l = &fs[2];
        assert_eq!(l.code, "LightSectored");
        assert_eq!(l.attrs[&key("sectorLimitOne:1", "sectorBearing")], ["120.5"]);
        assert_eq!(l.structure, Some(1));
        assert_eq!(b.spatial, l.spatial);
        assert_eq!(spatial[b.spatial], vec![1, 2]);
    }

    #[test]
    fn list_values() {
        assert_eq!(parse_values(&Value::Str("[3,4,3]".into())), ["3", "4", "3"]);
        assert_eq!(parse_values(&Value::Num(2.5)), ["2.5"]);
        assert_eq!(parse_values(&Value::Num(4.0)), ["4"]);
        assert!(inside(&[vec![[0, 0], [10, 0], [10, 10], [0, 10]]], [5, 5]));
        assert!(!inside(&[vec![[0, 0], [10, 0], [10, 10], [0, 10]]], [15, 5]));
    }
}
