//! The Lua side: one interpreter per worker thread runs the catalogue's
//! portrayal rules, asking the `Host*` functions defined here about the
//! features of the tile being portrayed.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use mlua::{Function, Lua, MultiValue, Table, Value as LV};

use super::fc::{Binding, Fc};
use super::model::{Feature101, Prim};

/// One tile's features, as the host functions see them.
pub struct TileCtx {
    pub feats: Vec<Feature101>,
    pub spatial_features: Vec<Vec<usize>>,
    /// Per feature: geometry parts in tile units.
    pub geoms: Vec<Vec<Vec<[i32; 2]>>>,
    /// Tile z, x, y and extent, for converting tile units to WGS 84.
    pub tile: (u32, u32, u32, f64),
    /// (feature index, drawing instructions).
    pub out: Vec<(usize, String)>,
}

impl TileCtx {
    fn lonlat(&self, p: [i32; 2]) -> (f64, f64) {
        let (z, x, y, ext) = self.tile;
        let n = (1u64 << z) as f64;
        let fx = x as f64 + p[0] as f64 / ext;
        let fy = y as f64 + p[1] as f64 / ext;
        let lon = fx / n * 360.0 - 180.0;
        let lat = (std::f64::consts::PI * (1.0 - 2.0 * fy / n)).sinh().atan().to_degrees();
        (lon, lat)
    }
}

type Shared = Rc<RefCell<Option<TileCtx>>>;

pub struct Engine {
    lua: Lua,
    ctx: Shared,
    /// Re-running PortrayalAPI.lua gives it fresh feature caches per tile.
    api: Function,
    main: Function,
    params: Table,
    pub errors: Rc<RefCell<usize>>,
}

fn fid(id: &str) -> usize {
    id.parse().unwrap_or(usize::MAX)
}

fn bindings_table(lua: &Lua, bs: &[Binding]) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    for (i, b) in bs.iter().enumerate() {
        let ab = lua.create_table()?;
        ab.set("Type", "AttributeBinding")?;
        ab.set("AttributeCode", b.attr.as_str())?;
        ab.set("LowerMultiplicity", b.lower)?;
        ab.set("UpperMultiplicity", b.upper)?;
        ab.set("Sequential", false)?;
        ab.set("PermittedValues", lua.create_table()?)?;
        t.set(i + 1, ab.clone())?;
        t.set(b.attr.as_str(), ab)?;
    }
    Ok(t)
}

impl Engine {
    pub fn new(rules: &Path, fc: Arc<Fc>, params: &[(String, String, String)]) -> anyhow::Result<Self> {
        let lua = Lua::new();
        let ctx: Shared = Rc::new(RefCell::new(None));
        let errors = Rc::new(RefCell::new(0usize));
        let g = lua.globals();
        let package: Table = g.get("package")?;
        package.set("path", format!("{}/?.lua", rules.display()))?;

        macro_rules! host {
            ($name:literal, $args:ty, $f:expr) => {{
                let f = lua.create_function($f)?;
                g.set($name, f)?;
            }};
        }

        let c = ctx.clone();
        host!("HostGetFeatureIDs", (), move |lua, ()| {
            let n = c.borrow().as_ref().map_or(0, |t| t.feats.len());
            lua.create_sequence_from((0..n).map(|i| i.to_string()))
        });
        let c = ctx.clone();
        host!("HostFeatureGetCode", String, move |_, id: String| {
            Ok(c.borrow().as_ref().and_then(|t| t.feats.get(fid(&id)).map(|f| f.code.clone())))
        });
        let c = ctx.clone();
        host!("HostFeatureGetSimpleAttribute", (String, String, String), move |lua, (id, path, code): (String, String, String)| {
            let b = c.borrow();
            let vals = b
                .as_ref()
                .and_then(|t| t.feats.get(fid(&id)))
                .and_then(|f| f.attrs.get(&(path, code)))
                .cloned()
                .unwrap_or_default();
            lua.create_sequence_from(vals)
        });
        let c = ctx.clone();
        host!("HostFeatureGetComplexAttributeCount", (String, String, String), move |_, (id, path, code): (String, String, String)| {
            let b = c.borrow();
            Ok(b.as_ref().and_then(|t| t.feats.get(fid(&id))).and_then(|f| f.complex.get(&(path, code)).copied()).unwrap_or(0))
        });
        let c = ctx.clone();
        host!("HostFeatureGetSpatialAssociations", String, move |lua, id: String| {
            let b = c.borrow();
            let Some(t) = b.as_ref() else { return Ok(LV::Nil) };
            let Some(f) = t.feats.get(fid(&id)) else { return Ok(LV::Nil) };
            let parts = t.geoms[fid(&id)].len();
            let create: Function = lua.globals().get("CreateSpatialAssociation")?;
            let sa: LV = create.call((f.prim.spatial_type(parts), f.spatial.to_string(), "Forward"))?;
            Ok(LV::Table(lua.create_sequence_from([sa])?))
        });
        let c = ctx.clone();
        host!("HostGetSpatial", String, move |lua, sid: String| spatial(lua, &c, &sid));
        let c = ctx.clone();
        host!("HostSpatialGetAssociatedFeatureIDs", String, move |lua, sid: String| {
            let b = c.borrow();
            let ids: Vec<String> = sid
                .parse::<usize>()
                .ok()
                .and_then(|s| b.as_ref()?.spatial_features.get(s).cloned())
                .unwrap_or_default()
                .iter()
                .map(|i| i.to_string())
                .collect();
            lua.create_sequence_from(ids)
        });
        let c = ctx.clone();
        host!("HostFeatureGetAssociatedFeatureIDs", (String, String, LV), move |lua, (id, assoc, role): (String, String, LV)| {
            let b = c.borrow();
            let mut ids = Vec::new();
            if let Some(f) = b.as_ref().and_then(|t| t.feats.get(fid(&id))) {
                let role = role.as_str().map(|s| s.to_string());
                if assoc == "StructureEquipment" {
                    if role.as_deref() != Some("theStructure") {
                        ids.extend(f.equipment.iter().map(|i| i.to_string()));
                    }
                    if role.as_deref() != Some("theEquipment") {
                        ids.extend(f.structure.map(|i| i.to_string()));
                    }
                }
            }
            lua.create_sequence_from(ids)
        });
        for name in [
            "HostFeatureGetAssociatedInformationIDs",
            "HostSpatialGetAssociatedInformationIDs",
            "HostInformationTypeGetSimpleAttribute",
        ] {
            g.set(name, lua.create_function(|lua, _: MultiValue| lua.create_table())?)?;
        }
        g.set("HostInformationTypeGetCode", lua.create_function(|_, _: MultiValue| Ok(LV::Nil))?)?;
        g.set("HostInformationTypeGetComplexAttributeCount", lua.create_function(|_, _: MultiValue| Ok(0))?)?;

        let list = |v: Vec<String>| move |lua: &Lua, _: MultiValue| lua.create_sequence_from(v.clone());
        g.set("HostGetFeatureTypeCodes", lua.create_function(list(fc.features.keys().cloned().collect()))?)?;
        g.set("HostGetInformationTypeCodes", lua.create_function(list(fc.information.clone()))?)?;
        g.set("HostGetSimpleAttributeTypeCodes", lua.create_function(list(fc.simple.keys().cloned().collect()))?)?;
        g.set("HostGetComplexAttributeTypeCodes", lua.create_function(list(fc.complex.keys().cloned().collect()))?)?;
        g.set("HostGetRoleTypeCodes", lua.create_function(list(fc.roles.clone()))?)?;
        g.set("HostGetInformationAssociationTypeCodes", lua.create_function(list(fc.info_assocs.clone()))?)?;
        g.set("HostGetFeatureAssociationTypeCodes", lua.create_function(list(fc.feature_assocs.clone()))?)?;

        let f2 = fc.clone();
        host!("HostGetFeatureTypeInfo", String, move |lua, code: String| {
            let Some(ft) = f2.features.get(&code) else { return Ok(LV::Nil) };
            let t = lua.create_table()?;
            t.set("Type", "FeatureType")?;
            t.set("Code", code.as_str())?;
            t.set("AttributeBindings", bindings_table(lua, &ft.bindings)?)?;
            t.set("PermittedPrimitives", lua.create_sequence_from(ft.primitives.clone())?)?;
            t.set("FeatureBindings", lua.create_table()?)?;
            t.set("InformationBindings", lua.create_table()?)?;
            Ok(LV::Table(t))
        });
        host!("HostGetInformationTypeInfo", String, move |lua, code: String| {
            let t = lua.create_table()?;
            t.set("Type", "InformationType")?;
            t.set("Code", code)?;
            t.set("AttributeBindings", lua.create_table()?)?;
            Ok(t)
        });
        let f2 = fc.clone();
        host!("HostGetSimpleAttributeTypeInfo", String, move |lua, code: String| {
            let t = lua.create_table()?;
            t.set("Type", "SimpleAttribute")?;
            t.set("ValueType", f2.simple.get(&code).map_or("text", |s| s.value_type.as_str()))?;
            t.set("Code", code)?;
            Ok(t)
        });
        let f2 = fc.clone();
        host!("HostGetComplexAttributeTypeInfo", String, move |lua, code: String| {
            let t = lua.create_table()?;
            t.set("Type", "ComplexAttribute")?;
            let bs = f2.complex.get(&code).map(|c| c.bindings.clone()).unwrap_or_default();
            t.set("AttributeBindings", bindings_table(lua, &bs)?)?;
            t.set("Code", code)?;
            Ok(t)
        });
        let c = ctx.clone();
        host!("HostPortrayalEmit", (String, String, LV), move |_, (id, instr, _obs): (String, String, LV)| {
            if let Some(t) = c.borrow_mut().as_mut() {
                let i = fid(&id);
                if i < t.feats.len() {
                    t.out.push((i, instr));
                }
            }
            Ok(true)
        });
        let trace = std::env::var_os("RUSTCPN_S101_TRACE").is_some();
        let e = errors.clone();
        host!("HostDebuggerEntry", MultiValue, move |_, args: MultiValue| {
            let mut it = args.iter();
            let kind = it.next().and_then(|v| v.as_str().map(|s| s.to_string())).unwrap_or_default();
            if kind == "first_chance_error" {
                *e.borrow_mut() += 1;
            }
            if trace && (kind == "trace" || kind == "first_chance_error") {
                let msg = it.next().map(|v| v.to_string().unwrap_or_default()).unwrap_or_default();
                eprintln!("s101 {kind}: {msg}");
            }
            Ok(())
        });

        lua.load("require 'main'").exec()?;
        let api_src = std::fs::read_to_string(rules.join("PortrayalAPI.lua"))?;
        let api = lua.load(api_src).set_name("PortrayalAPI").into_function()?;
        let create: Function = g.get("PortrayalCreateContextParameter")?;
        let cps = lua.create_table()?;
        for (i, (name, kind, value)) in params.iter().enumerate() {
            let cp: LV = create.call((name.as_str(), kind.as_str(), value.as_str()))?;
            cps.set(i + 1, cp)?;
        }
        let main: Function = g.get("PortrayalMain")?;
        drop(g);
        Ok(Engine { lua, ctx, api, main, params: cps, errors })
    }

    /// Runs the rules over one tile's features and returns their drawing
    /// instructions.
    pub fn portray(&self, ctx: TileCtx) -> anyhow::Result<TileCtx> {
        *self.ctx.borrow_mut() = Some(ctx);
        let run = || -> mlua::Result<()> {
            self.api.call::<()>(())?;
            self.lua.globals().set("spatialCache", self.lua.create_table()?)?;
            // Re-running PortrayalAPI.lua dropped the old feature caches and
            // redefined this function.
            let init: Function = self.lua.globals().get("PortrayalInitializeContextParameters")?;
            init.call::<()>(self.params.clone())?;
            self.main.call::<LV>(LV::Nil)?;
            Ok(())
        };
        let r = run();
        let ctx = self.ctx.borrow_mut().take().expect("tile context");
        r?;
        Ok(ctx)
    }
}

fn point(lua: &Lua, (lon, lat): (f64, f64), z: Option<f64>) -> mlua::Result<LV> {
    let create: Function = lua.globals().get("CreatePoint")?;
    create.call((format!("{lon:.7}"), format!("{lat:.7}"), z.map(|z| format!("{z}"))))
}

fn assoc(lua: &Lua, kind: &str, sid: String) -> mlua::Result<LV> {
    let create: Function = lua.globals().get("CreateSpatialAssociation")?;
    create.call((kind, sid, "Forward"))
}

fn curve(lua: &Lua, t: &TileCtx, sid: &str, pts: &[[i32; 2]], closed: bool) -> mlua::Result<LV> {
    let mut ll: Vec<LV> = Vec::with_capacity(pts.len() + 1);
    for p in pts {
        ll.push(point(lua, t.lonlat(*p), None)?);
    }
    if closed && !pts.is_empty() {
        ll.push(point(lua, t.lonlat(pts[0]), None)?);
    }
    let seg: Function = lua.globals().get("CreateCurveSegment")?;
    let segs = lua.create_sequence_from([seg.call::<LV>((lua.create_sequence_from(ll)?, "Linear"))?])?;
    let create: Function = lua.globals().get("CreateCurve")?;
    create.call((assoc(lua, "Point", format!("{sid}/s"))?, assoc(lua, "Point", format!("{sid}/e"))?, segs))
}

/// Spatial ids: "<n>" is feature spatial n; "<n>/s" and "<n>/e" the start
/// and end point of its (first) curve, "<n>/c<k>" its k-th curve part and
/// "<n>/r<k>" its k-th ring.
fn spatial(lua: &Lua, c: &Shared, sid: &str) -> mlua::Result<LV> {
    let b = c.borrow();
    let Some(t) = b.as_ref() else { return Ok(LV::Nil) };
    let (base, sub) = match sid.split_once('/') {
        Some((a, s)) => (a, Some(s)),
        None => (sid, None),
    };
    let Some(&fi) = base.parse::<usize>().ok().and_then(|s| t.spatial_features.get(s)).and_then(|v| v.first()) else {
        return Ok(LV::Nil);
    };
    let f = &t.feats[fi];
    let parts = &t.geoms[fi];
    let closed = f.prim == Prim::Surface;
    match (f.prim, sub) {
        (Prim::Point, None) => match parts.first().and_then(|p| p.first()) {
            Some(p) => point(lua, t.lonlat(*p), None),
            None => Ok(LV::Nil),
        },
        (Prim::MultiPoint, None) => {
            let mut pts = Vec::new();
            for p in parts.iter().filter_map(|p| p.first()) {
                pts.push(point(lua, t.lonlat(*p), f.z)?);
            }
            let create: Function = lua.globals().get("CreateMultiPoint")?;
            create.call(lua.create_sequence_from(pts)?)
        }
        (Prim::Curve, None) if parts.len() > 1 => {
            let mut cs = Vec::new();
            for k in 0..parts.len() {
                cs.push(assoc(lua, "Curve", format!("{base}/c{k}"))?);
            }
            let create: Function = lua.globals().get("CreateCompositeCurve")?;
            create.call(lua.create_sequence_from(cs)?)
        }
        (Prim::Curve, None) => curve(lua, t, base, parts.first().map_or(&[][..], |p| p), false),
        (Prim::Surface, None) => {
            let ext = assoc(lua, "Curve", format!("{base}/r0"))?;
            let mut holes = Vec::new();
            for k in 1..parts.len() {
                holes.push(assoc(lua, "Curve", format!("{base}/r{k}"))?);
            }
            let create: Function = lua.globals().get("CreateSurface")?;
            create.call((ext, lua.create_sequence_from(holes)?))
        }
        (_, Some(s)) => {
            let idx = |p: &str| s.strip_prefix(p).and_then(|k| k.parse::<usize>().ok());
            if let Some(k) = idx("c").or_else(|| idx("r")) {
                let Some(p) = parts.get(k) else { return Ok(LV::Nil) };
                curve(lua, t, &format!("{base}/{s}"), p, closed)
            } else {
                let first = parts.first().map_or(&[][..], |p| p);
                let p = if s == "s" { first.first() } else { first.last() };
                match p {
                    Some(p) => point(lua, t.lonlat(*p), None),
                    None => Ok(LV::Nil),
                }
            }
        }
    }
}
