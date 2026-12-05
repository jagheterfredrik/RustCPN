//! Reads the icon rules straight out of a Mapbox GL style
//! (`icon-image`, `filter`, `icon-size`, `icon-rotate`, min/max zoom) and
//! evaluates them per feature. A small evaluator covers the expression
//! operators nautical styles use, so symbols match the style without
//! hand-copying its rules.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value as J;

use crate::mvt::{Feature, GeomType, Value};

/// Evaluated expression value.
#[derive(Clone, Debug, PartialEq)]
pub enum V {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<V>),
}

impl V {
    fn truthy(&self) -> bool {
        matches!(self, V::Bool(true))
    }
    fn num(&self) -> Option<f64> {
        match self {
            V::Num(n) => Some(*n),
            _ => None,
        }
    }
}

fn from_json(j: &J) -> V {
    match j {
        J::Null => V::Null,
        J::Bool(b) => V::Bool(*b),
        J::Number(n) => V::Num(n.as_f64().unwrap_or(0.0)),
        J::String(s) => V::Str(s.clone()),
        J::Array(a) => V::Arr(a.iter().map(from_json).collect()),
        J::Object(_) => V::Null,
    }
}

pub struct Ctx<'a> {
    pub f: &'a Feature,
    pub zoom: f64,
}

fn get(ctx: &Ctx, key: &str) -> V {
    match ctx.f.props.get(key) {
        Some(Value::Str(s)) => V::Str(s.clone()),
        Some(Value::Num(n)) => V::Num(*n),
        Some(Value::Bool(b)) => V::Bool(*b),
        None => V::Null,
    }
}

fn cmp(a: &V, b: &V) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (V::Num(x), V::Num(y)) => x.partial_cmp(y),
        (V::Str(x), V::Str(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

pub fn eval(e: &J, ctx: &Ctx) -> V {
    let J::Array(a) = e else { return from_json(e) };
    let Some(J::String(op)) = a.first() else {
        return V::Arr(a.iter().map(|x| eval(x, ctx)).collect());
    };
    let arg = |i: usize| a.get(i).map(|x| eval(x, ctx)).unwrap_or(V::Null);
    match op.as_str() {
        "literal" => a.get(1).map(from_json).unwrap_or(V::Null),
        "get" => match arg(1) {
            V::Str(k) => get(ctx, &k),
            _ => V::Null,
        },
        "has" => match arg(1) {
            V::Str(k) => V::Bool(ctx.f.props.contains_key(&k)),
            _ => V::Bool(false),
        },
        "geometry-type" => V::Str(
            match ctx.f.geom_type {
                GeomType::Point => "Point",
                GeomType::Line => "LineString",
                GeomType::Polygon => "Polygon",
                GeomType::Unknown => "Unknown",
            }
            .into(),
        ),
        "zoom" => V::Num(ctx.zoom),
        // No map tilt, user config or "distance from centre" here.
        "pitch" | "distance-from-center" => V::Num(0.0),
        "config" => V::Null,
        "==" => V::Bool(arg(1) == arg(2)),
        "!=" => V::Bool(arg(1) != arg(2)),
        "<" => V::Bool(cmp(&arg(1), &arg(2)) == Some(std::cmp::Ordering::Less)),
        "<=" => V::Bool(matches!(cmp(&arg(1), &arg(2)), Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal))),
        ">" => V::Bool(cmp(&arg(1), &arg(2)) == Some(std::cmp::Ordering::Greater)),
        ">=" => V::Bool(matches!(cmp(&arg(1), &arg(2)), Some(std::cmp::Ordering::Greater | std::cmp::Ordering::Equal))),
        "!" => V::Bool(!arg(1).truthy()),
        "all" => V::Bool(a[1..].iter().all(|x| eval(x, ctx).truthy())),
        "any" => V::Bool(a[1..].iter().any(|x| eval(x, ctx).truthy())),
        "coalesce" => a[1..].iter().map(|x| eval(x, ctx)).find(|v| *v != V::Null).unwrap_or(V::Null),
        "case" => {
            let mut i = 1;
            while i + 1 < a.len() {
                if eval(&a[i], ctx).truthy() {
                    return eval(&a[i + 1], ctx);
                }
                i += 2;
            }
            a.last().map(|x| eval(x, ctx)).unwrap_or(V::Null)
        }
        "match" => {
            let input = arg(1);
            let mut i = 2;
            while i + 1 < a.len() {
                let hit = match &a[i] {
                    J::Array(labels) => labels.iter().any(|l| from_json(l) == input),
                    l => from_json(l) == input,
                };
                if hit {
                    return eval(&a[i + 1], ctx);
                }
                i += 2;
            }
            a.last().map(|x| eval(x, ctx)).unwrap_or(V::Null)
        }
        "step" => {
            let x = arg(1).num().unwrap_or(0.0);
            let mut out = &a[2];
            let mut i = 3;
            while i + 1 < a.len() {
                if eval(&a[i], ctx).num().is_some_and(|s| x >= s) {
                    out = &a[i + 1];
                } else {
                    break;
                }
                i += 2;
            }
            eval(out, ctx)
        }
        "interpolate" => {
            let base = match a.get(1) {
                Some(J::Array(t)) if t.first().and_then(|s| s.as_str()) == Some("exponential") => {
                    t.get(1).and_then(|b| b.as_f64()).unwrap_or(1.0)
                }
                _ => 1.0,
            };
            let x = arg(2).num().unwrap_or(0.0);
            let stops: Vec<(f64, V)> =
                a[3..].chunks(2).filter(|c| c.len() == 2).map(|c| (eval(&c[0], ctx).num().unwrap_or(0.0), eval(&c[1], ctx))).collect();
            let Some(first) = stops.first() else { return V::Null };
            if x <= first.0 {
                return first.1.clone();
            }
            for w in stops.windows(2) {
                let ((x0, v0), (x1, v1)) = (&w[0], &w[1]);
                if x <= *x1 {
                    let t = if base == 1.0 { (x - x0) / (x1 - x0) } else { (base.powf(x - x0) - 1.0) / (base.powf(x1 - x0) - 1.0) };
                    return match (v0.num(), v1.num()) {
                        (Some(p), Some(q)) => V::Num(p + (q - p) * t),
                        _ => v0.clone(),
                    };
                }
            }
            stops.last().unwrap().1.clone()
        }
        "*" => V::Num(a[1..].iter().map(|x| eval(x, ctx).num().unwrap_or(0.0)).product()),
        "+" => V::Num(a[1..].iter().map(|x| eval(x, ctx).num().unwrap_or(0.0)).sum()),
        "-" if a.len() == 2 => V::Num(-arg(1).num().unwrap_or(0.0)),
        "-" => V::Num(arg(1).num().unwrap_or(0.0) - arg(2).num().unwrap_or(0.0)),
        "/" => V::Num(arg(1).num().unwrap_or(0.0) / arg(2).num().unwrap_or(1.0)),
        "length" => match arg(1) {
            V::Str(s) => V::Num(s.chars().count() as f64),
            V::Arr(v) => V::Num(v.len() as f64),
            _ => V::Null,
        },
        "number" | "to-number" => a[1..]
            .iter()
            .map(|x| eval(x, ctx))
            .find_map(|v| match v {
                V::Num(n) => Some(V::Num(n)),
                V::Str(s) => s.trim().parse().ok().map(V::Num),
                _ => None,
            })
            .unwrap_or(V::Num(0.0)),
        "string" | "to-string" => match arg(1) {
            V::Str(s) => V::Str(s),
            V::Num(n) => V::Str(n.to_string()),
            V::Bool(b) => V::Str(b.to_string()),
            _ => V::Str(String::new()),
        },
        "concat" => V::Str(
            a[1..]
                .iter()
                .map(|x| match eval(x, ctx) {
                    V::Str(s) => s,
                    V::Num(n) => n.to_string(),
                    _ => String::new(),
                })
                .collect(),
        ),
        _ => V::Null,
    }
}

fn uses_zoom(e: &J) -> bool {
    match e {
        J::Array(a) => a.first().and_then(|s| s.as_str()) == Some("zoom") || a.iter().any(uses_zoom),
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Icon,
    LinePattern,
    FillPattern,
}

struct StyleLayer {
    /// Position in the style (later layers draw on top).
    order: u16,
    minzoom: f64,
    maxzoom: f64,
    filter: Option<J>,
    filter_zoom: bool,
    /// `icon-image`, `line-pattern` or `fill-pattern`.
    image: J,
    image_zoom: bool,
    /// `icon-size` or `line-width`.
    size: Option<J>,
    rotate: Option<J>,
    /// `icon-rotation-alignment: map`: the rotation is from north.
    map: bool,
}

/// One sprite to use for a feature.
pub struct Hit<'a> {
    pub name: &'a str,
    pub order: u16,
    pub zoom_range: [f32; 2],
    /// `icon-size` / `line-width` at zoom 12, 14, 15 and 17.
    pub size: [f32; 4],
    pub rotate: f32,
    pub map: bool,
}

/// Zooms at which sizes are sampled (the shader interpolates between them).
pub const SIZE_ZOOMS: [f64; 4] = [12.0, 14.0, 15.0, 17.0];

pub struct IconStyle {
    layers: Vec<StyleLayer>,
    by_source: HashMap<(Kind, String), Vec<usize>>,
    /// Hash of the style file (`scene::fingerprint`).
    pub fingerprint: u64,
}

impl IconStyle {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let style: J = serde_json::from_str(&text)?;
        Ok(Self { fingerprint: crate::scene::fingerprint(text.as_bytes()), ..Self::from_style(&style) })
    }

    /// The icon rules of a parsed Mapbox GL style document.
    fn from_style(style: &J) -> Self {
        let mut layers = Vec::new();
        let mut by_source: HashMap<(Kind, String), Vec<usize>> = HashMap::new();
        for (i, l) in style["layers"].as_array().into_iter().flatten().enumerate() {
            let Some(src) = l["source-layer"].as_str() else { continue };
            let (layout, paint) = (&l["layout"], &l["paint"]);
            if layout.get("visibility").and_then(|v| v.as_str()) == Some("none") {
                continue;
            }
            let (kind, image, size, rotate) = if let Some(img) = layout.get("icon-image") {
                (Kind::Icon, img, layout.get("icon-size"), layout.get("icon-rotate"))
            } else if let Some(img) = paint.get("line-pattern") {
                (Kind::LinePattern, img, paint.get("line-width"), None)
            } else if let Some(img) = paint.get("fill-pattern") {
                (Kind::FillPattern, img, None, None)
            } else {
                continue;
            };
            let filter = l.get("filter").filter(|f| !f.is_null()).cloned();
            by_source.entry((kind, src.to_string())).or_default().push(layers.len());
            layers.push(StyleLayer {
                order: i as u16,
                minzoom: l["minzoom"].as_f64().unwrap_or(0.0),
                maxzoom: l["maxzoom"].as_f64().unwrap_or(24.0),
                filter_zoom: filter.as_ref().is_some_and(uses_zoom),
                filter,
                image_zoom: uses_zoom(image),
                image: image.clone(),
                size: size.cloned(),
                rotate: rotate.cloned(),
                map: layout.get("icon-rotation-alignment").and_then(|v| v.as_str()) == Some("map"),
            });
        }
        Self { layers, by_source, fingerprint: 0 }
    }

    pub fn layer_count(&self, kind: Kind) -> usize {
        self.by_source.iter().filter(|(k, _)| k.0 == kind).map(|(_, v)| v.len()).sum()
    }

    pub fn has_source(&self, kind: Kind, source: &str) -> bool {
        self.by_source.contains_key(&(kind, source.to_string()))
    }

    /// Sprites the style uses for `f` in source layer `source`.
    pub fn hits(&self, kind: Kind, source: &str, f: &Feature, mut out: impl FnMut(Hit<'_>)) {
        let Some(idx) = self.by_source.get(&(kind, source.to_string())) else { return };
        for &li in idx {
            let l = &self.layers[li];
            let pass = |z: f64| match &l.filter {
                Some(flt) => eval(flt, &Ctx { f, zoom: z }).truthy(),
                None => true,
            };
            // Zoom range where the filter holds (scanned in half steps when
            // the filter depends on zoom).
            let (lo, hi) = if l.filter_zoom {
                let mut lo = None;
                let mut hi = l.minzoom;
                let mut z = l.minzoom;
                while z < l.maxzoom {
                    if pass(z) {
                        lo.get_or_insert(z);
                        hi = z + 0.5;
                    }
                    z += 0.5;
                }
                match lo {
                    Some(lo) => (lo, hi.min(l.maxzoom)),
                    None => continue,
                }
            } else if pass(l.minzoom) {
                (l.minzoom, l.maxzoom)
            } else {
                continue;
            };
            let size = SIZE_ZOOMS.map(|z| match &l.size {
                Some(s) => eval(s, &Ctx { f, zoom: z }).num().unwrap_or(1.0) as f32,
                None => 1.0,
            });
            // The image may switch with zoom (e.g. detailed restriction
            // patterns from 15): split the range at 15 when it does.
            let mut ranges = vec![(lo, hi, 15.0f64.clamp(lo, (hi - 0.01).max(lo)))];
            if l.image_zoom && lo < 15.0 && hi > 15.0 {
                ranges = vec![(lo, 15.0, lo), (15.0, hi, 15.0)];
            }
            for (a, b, ze) in ranges {
                let ctx = Ctx { f, zoom: ze };
                let V::Str(name) = eval(&l.image, &ctx) else { continue };
                if name.is_empty() || name == "NO_SYMBOL" || name == "NO_LINE_PATTERN" {
                    continue;
                }
                let rotate = l.rotate.as_ref().and_then(|r| eval(r, &ctx).num()).unwrap_or(0.0) as f32;
                out(Hit { name: &name, order: l.order, zoom_range: [a as f32, b as f32], size, rotate, map: l.map });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn feat(geom_type: GeomType, props: &[(&str, Value)]) -> Feature {
        Feature { id: 1, geom_type, parts: vec![], props: props.iter().map(|(k, v)| (k.to_string(), v.clone())).collect() }
    }

    fn buoy() -> Feature {
        feat(
            GeomType::Point,
            &[
                ("CATLAM", Value::Num(1.0)),
                ("OBJNAM", Value::Str("Gron".into())),
                ("COLOUR", Value::Str("[4]".into())),
                ("LIT", Value::Bool(true)),
                ("ORIENT", Value::Num(45.0)),
            ],
        )
    }

    fn ev(e: J, f: &Feature, zoom: f64) -> V {
        eval(&e, &Ctx { f, zoom })
    }

    fn ev0(e: J) -> V {
        ev(e, &buoy(), 14.0)
    }

    fn s(x: &str) -> V {
        V::Str(x.into())
    }

    #[test]
    fn plain_values_and_literal() {
        assert_eq!(ev0(json!(3)), V::Num(3.0));
        assert_eq!(ev0(json!("x")), s("x"));
        assert_eq!(ev0(json!(true)), V::Bool(true));
        assert_eq!(ev0(json!(null)), V::Null);
        assert_eq!(ev0(json!({"a": 1})), V::Null);
        // A literal array is not evaluated as an expression.
        assert_eq!(ev0(json!(["literal", ["get", "x"]])), V::Arr(vec![s("get"), s("x")]));
        // An array not starting with an operator is a list of values.
        assert_eq!(ev0(json!([1, ["get", "CATLAM"]])), V::Arr(vec![V::Num(1.0), V::Num(1.0)]));
    }

    #[test]
    fn get_and_has_read_feature_properties() {
        assert_eq!(ev0(json!(["get", "CATLAM"])), V::Num(1.0));
        assert_eq!(ev0(json!(["get", "OBJNAM"])), s("Gron"));
        assert_eq!(ev0(json!(["get", "LIT"])), V::Bool(true));
        assert_eq!(ev0(json!(["get", "MISSING"])), V::Null);
        assert_eq!(ev0(json!(["has", "OBJNAM"])), V::Bool(true));
        assert_eq!(ev0(json!(["has", "MISSING"])), V::Bool(false));
        // The key may itself be computed.
        assert_eq!(ev0(json!(["get", ["concat", "OBJ", "NAM"]])), s("Gron"));
    }

    #[test]
    fn geometry_type_uses_mapbox_names() {
        let e = json!(["geometry-type"]);
        assert_eq!(ev(e.clone(), &feat(GeomType::Point, &[]), 0.0), s("Point"));
        assert_eq!(ev(e.clone(), &feat(GeomType::Line, &[]), 0.0), s("LineString"));
        assert_eq!(ev(e, &feat(GeomType::Polygon, &[]), 0.0), s("Polygon"));
    }

    #[test]
    fn zoom_pitch_and_config() {
        assert_eq!(ev(json!(["zoom"]), &buoy(), 12.5), V::Num(12.5));
        assert_eq!(ev0(json!(["pitch"])), V::Num(0.0));
        assert_eq!(ev0(json!(["config", "theme"])), V::Null);
    }

    #[test]
    fn equality() {
        assert_eq!(ev0(json!(["==", ["get", "CATLAM"], 1])), V::Bool(true));
        assert_eq!(ev0(json!(["==", ["get", "CATLAM"], 2])), V::Bool(false));
        assert_eq!(ev0(json!(["!=", ["get", "CATLAM"], 2])), V::Bool(true));
        // Values of different types are never equal.
        assert_eq!(ev0(json!(["==", ["get", "CATLAM"], "1"])), V::Bool(false));
        assert_eq!(ev0(json!(["==", ["get", "MISSING"], null])), V::Bool(true));
    }

    #[test]
    fn ordering_comparisons() {
        assert_eq!(ev0(json!(["<", 1, 2])), V::Bool(true));
        assert_eq!(ev0(json!(["<", 2, 2])), V::Bool(false));
        assert_eq!(ev0(json!(["<=", 2, 2])), V::Bool(true));
        assert_eq!(ev0(json!([">", 3, 2])), V::Bool(true));
        assert_eq!(ev0(json!([">=", 2, 3])), V::Bool(false));
        assert_eq!(ev0(json!(["<", "a", "b"])), V::Bool(true));
        // Mismatched types compare as neither less nor greater.
        assert_eq!(ev0(json!(["<", 1, "2"])), V::Bool(false));
        assert_eq!(ev0(json!([">=", ["get", "MISSING"], 0])), V::Bool(false));
    }

    #[test]
    fn logic() {
        assert_eq!(ev0(json!(["!", false])), V::Bool(true));
        assert_eq!(ev0(json!(["!", ["has", "OBJNAM"]])), V::Bool(false));
        assert_eq!(ev0(json!(["all", true, ["==", 1, 1]])), V::Bool(true));
        assert_eq!(ev0(json!(["all", true, false])), V::Bool(false));
        assert_eq!(ev0(json!(["all"])), V::Bool(true));
        assert_eq!(ev0(json!(["any", false, ["==", 1, 1]])), V::Bool(true));
        assert_eq!(ev0(json!(["any"])), V::Bool(false));
        // Only boolean true is truthy.
        assert_eq!(ev0(json!(["all", 1])), V::Bool(false));
    }

    #[test]
    fn coalesce_takes_first_non_null() {
        assert_eq!(ev0(json!(["coalesce", ["get", "MISSING"], ["get", "OBJNAM"], "x"])), s("Gron"));
        assert_eq!(ev0(json!(["coalesce", ["get", "A"], ["get", "B"]])), V::Null);
    }

    #[test]
    fn case_first_true_branch_or_fallback() {
        let e = json!(["case", ["==", ["get", "CATLAM"], 2], "stbd", ["==", ["get", "CATLAM"], 1], "port", "other"]);
        assert_eq!(ev0(e.clone()), s("port"));
        let f = feat(GeomType::Point, &[("CATLAM", Value::Num(9.0))]);
        assert_eq!(ev(e, &f, 14.0), s("other"));
        // Earlier branches win.
        assert_eq!(ev0(json!(["case", true, "a", true, "b", "c"])), s("a"));
    }

    #[test]
    fn match_labels_and_fallback() {
        let e = json!(["match", ["get", "CATLAM"], 1, "port", [2, 4], "stbd", "none"]);
        assert_eq!(ev0(e.clone()), s("port"));
        for (c, want) in [(2.0, "stbd"), (4.0, "stbd"), (3.0, "none")] {
            let f = feat(GeomType::Point, &[("CATLAM", Value::Num(c))]);
            assert_eq!(ev(e.clone(), &f, 14.0), s(want), "CATLAM {c}");
        }
        let e = json!(["match", ["get", "OBJNAM"], ["Gron", "Rod"], 1, 0]);
        assert_eq!(ev0(e), V::Num(1.0));
        // A missing property falls through to the fallback.
        assert_eq!(ev0(json!(["match", ["get", "MISSING"], 1, "a", "b"])), s("b"));
    }

    #[test]
    fn step_picks_output_of_last_stop_passed() {
        let e = json!(["step", ["zoom"], "small", 12, "medium", 15, "large"]);
        let f = buoy();
        assert_eq!(ev(e.clone(), &f, 10.0), s("small"));
        assert_eq!(ev(e.clone(), &f, 12.0), s("medium"));
        assert_eq!(ev(e.clone(), &f, 14.9), s("medium"));
        assert_eq!(ev(e.clone(), &f, 15.0), s("large"));
        assert_eq!(ev(e, &f, 22.0), s("large"));
    }

    #[test]
    fn interpolate_linear() {
        let e = json!(["interpolate", ["linear"], ["zoom"], 10, 0.5, 14, 1.5, 18, 3]);
        let f = buoy();
        let at = |z: f64| ev(e.clone(), &f, z).num().unwrap();
        assert_eq!(at(5.0), 0.5); // clamped below
        assert_eq!(at(10.0), 0.5);
        assert!((at(12.0) - 1.0).abs() < 1e-9);
        assert_eq!(at(14.0), 1.5);
        assert!((at(16.0) - 2.25).abs() < 1e-9);
        assert_eq!(at(20.0), 3.0); // clamped above
    }

    #[test]
    fn interpolate_exponential() {
        // Base 2 between 10 and 12: t = (2^1 - 1) / (2^2 - 1) = 1/3.
        let e = json!(["interpolate", ["exponential", 2], ["zoom"], 10, 0, 12, 3]);
        let v = ev(e.clone(), &buoy(), 11.0).num().unwrap();
        assert!((v - 1.0).abs() < 1e-9, "{v}");
        // Base 1 is linear.
        let e = json!(["interpolate", ["exponential", 1], ["zoom"], 10, 0, 12, 3]);
        assert!((ev(e, &buoy(), 11.0).num().unwrap() - 1.5).abs() < 1e-9);
    }

    #[test]
    fn interpolate_of_non_numbers_holds_lower_stop() {
        let e = json!(["interpolate", ["linear"], ["zoom"], 10, "a", 14, "b"]);
        assert_eq!(ev(e.clone(), &buoy(), 12.0), s("a"));
        assert_eq!(ev(e, &buoy(), 15.0), s("b"));
        assert_eq!(ev0(json!(["interpolate", ["linear"], ["zoom"]])), V::Null);
    }

    #[test]
    fn arithmetic() {
        assert_eq!(ev0(json!(["*", 2, 3, 0.5])), V::Num(3.0));
        assert_eq!(ev0(json!(["+", 1, ["get", "ORIENT"]])), V::Num(46.0));
        assert_eq!(ev0(json!(["-", 10, 4])), V::Num(6.0));
        assert_eq!(ev0(json!(["/", 9, 3])), V::Num(3.0));
        assert_eq!(ev0(json!(["-", ["get", "ORIENT"], 90])), V::Num(-45.0));
    }

    #[test]
    fn unary_minus_negates() {
        assert_eq!(ev0(json!(["-", ["get", "ORIENT"]])), V::Num(-45.0));
    }

    #[test]
    fn length_and_conversions() {
        assert_eq!(ev0(json!(["length", ["get", "OBJNAM"]])), V::Num(4.0));
        assert_eq!(ev0(json!(["length", ["literal", [1, 2, 3]]])), V::Num(3.0));
        assert_eq!(ev0(json!(["length", 5])), V::Null);
        assert_eq!(ev0(json!(["to-number", " 7.5 "])), V::Num(7.5));
        // to-number tries each argument in turn, then 0.
        assert_eq!(ev0(json!(["to-number", ["get", "MISSING"], "x", 4])), V::Num(4.0));
        assert_eq!(ev0(json!(["to-number", "x"])), V::Num(0.0));
        assert_eq!(ev0(json!(["to-string", 3])), s("3"));
        assert_eq!(ev0(json!(["to-string", 1.5])), s("1.5"));
        assert_eq!(ev0(json!(["to-string", true])), s("true"));
        assert_eq!(ev0(json!(["to-string", ["get", "MISSING"]])), s(""));
    }

    #[test]
    fn concat_builds_sprite_names() {
        assert_eq!(ev0(json!(["concat", "BOYLAT", ["get", "CATLAM"], "_", ["get", "MISSING"], "x"])), s("BOYLAT1_x"));
    }

    #[test]
    fn unknown_operator_is_null() {
        assert_eq!(ev0(json!(["no-such-op", 1])), V::Null);
    }

    #[test]
    fn uses_zoom_finds_nested_zoom() {
        assert!(uses_zoom(&json!(["zoom"])));
        assert!(uses_zoom(&json!(["all", ["==", 1, 1], [">=", ["zoom"], 12]])));
        assert!(!uses_zoom(&json!(["get", "zoom"])));
        assert!(!uses_zoom(&json!("zoom")));
    }

    // ---- Style layers ----

    fn style() -> IconStyle {
        IconStyle::from_style(&json!({
            "layers": [
                { "id": "background", "type": "background" },
                { "id": "lateral", "type": "symbol", "source-layer": "BOYLAT_POINT", "minzoom": 10,
                  "filter": ["==", ["get", "CATLAM"], 1],
                  "layout": {
                      "icon-image": ["concat", "BOYLAT_", ["get", "CATLAM"]],
                      "icon-size": ["interpolate", ["linear"], ["zoom"], 12, 0.5, 17, 1.0],
                      "icon-rotate": ["get", "ORIENT"],
                      "icon-rotation-alignment": "map"
                  } },
                { "id": "hidden", "type": "symbol", "source-layer": "BOYLAT_POINT",
                  "layout": { "icon-image": "X", "visibility": "none" } },
                { "id": "lateral-late", "type": "symbol", "source-layer": "BOYLAT_POINT",
                  "filter": [">=", ["zoom"], 13], "minzoom": 10, "maxzoom": 18,
                  "layout": { "icon-image": ["step", ["zoom"], "small", 15, "large"] } },
                { "id": "nosym", "type": "symbol", "source-layer": "BOYLAT_POINT",
                  "layout": { "icon-image": "NO_SYMBOL" } },
                { "id": "restr", "type": "line", "source-layer": "RESARE_LINE",
                  "paint": { "line-pattern": "RESTRN", "line-width": 2 } },
                { "id": "fill", "type": "fill", "source-layer": "DEPARE_POLYGON",
                  "paint": { "fill-pattern": "DIAMOND", "fill-color": "#fff" } },
                { "id": "plain-line", "type": "line", "source-layer": "COALNE_LINE",
                  "paint": { "line-color": "#000" } }
            ]
        }))
    }

    type Got = (String, u16, [f32; 2], [f32; 4], f32, bool);

    fn hits(st: &IconStyle, kind: Kind, src: &str, f: &Feature) -> Vec<Got> {
        let mut out = Vec::new();
        st.hits(kind, src, f, |h| out.push((h.name.to_string(), h.order, h.zoom_range, h.size, h.rotate, h.map)));
        out
    }

    #[test]
    fn style_layers_by_kind_and_source() {
        let st = style();
        // Three icon layers: "hidden" (visibility none) is not loaded,
        // "nosym" is loaded but draws nothing.
        assert_eq!(st.layer_count(Kind::Icon), 3);
        assert_eq!(st.layer_count(Kind::LinePattern), 1);
        assert_eq!(st.layer_count(Kind::FillPattern), 1);
        assert!(st.has_source(Kind::Icon, "BOYLAT_POINT"));
        assert!(st.has_source(Kind::LinePattern, "RESARE_LINE"));
        assert!(!st.has_source(Kind::Icon, "RESARE_LINE"));
        assert!(!st.has_source(Kind::LinePattern, "COALNE_LINE"));
    }

    #[test]
    fn icon_hit_with_size_rotation_and_zoom_range() {
        let st = style();
        let got = hits(&st, Kind::Icon, "BOYLAT_POINT", &buoy());
        let lat = got.iter().find(|h| h.0 == "BOYLAT_1").expect("lateral hit");
        assert_eq!(lat.1, 1, "order is the layer's index in the style");
        assert_eq!(lat.2, [10.0, 24.0], "minzoom from the layer, default maxzoom 24");
        // icon-size sampled at SIZE_ZOOMS = 12, 14, 15, 17.
        let want = [0.5, 0.7, 0.8, 1.0];
        for (a, b) in lat.3.iter().zip(want) {
            assert!((a - b).abs() < 1e-6, "{:?}", lat.3);
        }
        assert_eq!(lat.4, 45.0);
        assert!(lat.5, "icon-rotation-alignment: map");
        // NO_SYMBOL draws nothing.
        assert!(got.iter().all(|h| h.0 != "NO_SYMBOL" && h.0 != "X"));
    }

    #[test]
    fn filter_rejects_feature() {
        let st = style();
        let f = feat(GeomType::Point, &[("CATLAM", Value::Num(2.0))]);
        let got = hits(&st, Kind::Icon, "BOYLAT_POINT", &f);
        assert!(got.iter().all(|h| !h.0.starts_with("BOYLAT_")));
    }

    #[test]
    fn zoom_filter_narrows_range_and_image_splits_at_15() {
        let st = style();
        let got = hits(&st, Kind::Icon, "BOYLAT_POINT", &buoy());
        let late: Vec<&Got> = got.iter().filter(|h| h.1 == 3).collect();
        assert_eq!(late.len(), 2, "{got:?}");
        assert_eq!((late[0].0.as_str(), late[0].2), ("small", [13.0, 15.0]));
        assert_eq!((late[1].0.as_str(), late[1].2), ("large", [15.0, 18.0]));
        // No icon-size: 1 at every sampled zoom; no rotation; viewport aligned.
        assert_eq!(late[0].3, [1.0; 4]);
        assert_eq!(late[0].4, 0.0);
        assert!(!late[0].5);
    }

    #[test]
    fn patterns() {
        let st = style();
        let f = feat(GeomType::Line, &[]);
        let got = hits(&st, Kind::LinePattern, "RESARE_LINE", &f);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "RESTRN");
        assert_eq!(got[0].3, [2.0; 4], "line-width is the size");
        let got = hits(&st, Kind::FillPattern, "DEPARE_POLYGON", &feat(GeomType::Polygon, &[]));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "DIAMOND");
        assert!(hits(&st, Kind::FillPattern, "NOPE", &f).is_empty());
    }

    #[test]
    fn empty_style() {
        let st = IconStyle::from_style(&json!({}));
        assert_eq!(st.layer_count(Kind::Icon), 0);
    }
}
