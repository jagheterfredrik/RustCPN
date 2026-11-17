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
            let stops: Vec<(f64, V)> = a[3..]
                .chunks(2)
                .filter(|c| c.len() == 2)
                .map(|c| (eval(&c[0], ctx).num().unwrap_or(0.0), eval(&c[1], ctx)))
                .collect();
            let Some(first) = stops.first() else { return V::Null };
            if x <= first.0 {
                return first.1.clone();
            }
            for w in stops.windows(2) {
                let ((x0, v0), (x1, v1)) = (&w[0], &w[1]);
                if x <= *x1 {
                    let t = if base == 1.0 {
                        (x - x0) / (x1 - x0)
                    } else {
                        (base.powf(x - x0) - 1.0) / (base.powf(x1 - x0) - 1.0)
                    };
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
}

/// One sprite to use for a feature.
pub struct Hit<'a> {
    pub name: &'a str,
    pub order: u16,
    pub zoom_range: [f32; 2],
    /// `icon-size` / `line-width` at zoom 12, 14, 15 and 17.
    pub size: [f32; 4],
    pub rotate: f32,
}

/// Zooms at which sizes are sampled (the shader interpolates between them).
pub const SIZE_ZOOMS: [f64; 4] = [12.0, 14.0, 15.0, 17.0];

pub struct IconStyle {
    layers: Vec<StyleLayer>,
    by_source: HashMap<(Kind, String), Vec<usize>>,
}

impl IconStyle {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let style: J = serde_json::from_str(&std::fs::read_to_string(path)?)?;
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
            });
        }
        Ok(Self { layers, by_source })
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
                out(Hit { name: &name, order: l.order, zoom_range: [a as f32, b as f32], size, rotate });
            }
        }
    }
}
