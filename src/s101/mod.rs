//! S-101 portrayal: draws S-57 tiles with the IHO S-101 Portrayal Catalogue
//! (Lua rules, SVG symbols, line styles, area fills, colour profiles), via
//! the S-101 Feature Catalogue's S-57 aliases.
//!
//! The catalogues are downloaded from the IHO's GitHub repositories on first
//! use and cached (see [`ensure_catalogues`]).

pub mod catalogue;
pub mod fc;
pub mod host;
pub mod instr;
pub mod model;
pub mod symbols;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::mvt::Layer;
use crate::sprites::Icon;
use crate::style::{self, Dash, PALETTE_LEN, TextRun};
use catalogue::Catalogue;
use fc::Fc;
use instr::{Item, LineRef, Prim as IPrim};
use model::{Mapper, Mode, Prim};
use symbols::{MM_PX, Sheets};

pub const PC_VERSION: &str = "2.1.0";
const PC_URL: &str = "https://codeload.github.com/iho-ohi/S-101_Portrayal-Catalogue/tar.gz/refs/tags/v2.1.0";
const FC_URL: &str = "https://raw.githubusercontent.com/iho-ohi/S-101-Documentation-and-FC/d0dcb87064bd3fefaaa13f93eb994bb5c93e8a8c/S-101FC/version%202.1.0/101_Feature_Catalogue_2.1.0.20260612_Unsigned.xml";

/// First palette index used for S-101 colours (below are the built-in ones).
const FIRST: u32 = 32;

/// A drawable piece of one feature, ready for the scene builder.
pub enum Out {
    Fill {
        prio: u16,
        color: u32,
    },
    Stroke {
        prio: u16,
        color: u32,
        width: f32,
        dash: Dash,
    },
    PatLine {
        order: u16,
        icon: Icon,
        width: f32,
        min_zoom: f32,
    },
    PatFill {
        order: u16,
        icon: Icon,
        min_zoom: f32,
    },
    /// `map`: `rotate` is from north, so the icon turns with the chart.
    Sprite {
        order: u16,
        icon: Icon,
        rotate: f32,
        map: bool,
        scale: f32,
        min_zoom: f32,
    },
    Label {
        runs: Vec<TextRun>,
        color: u32,
        prio: u16,
        min_zoom: f32,
        offset: [f32; 2],
        align: [f32; 2],
    },
}

/// The drawables of one source feature: (layer index, feature index, outs).
pub type FeatureOut = (usize, usize, Vec<Out>);

/// Context parameters the user can set.
#[derive(Clone, Debug)]
pub struct Settings {
    pub safety_contour: f64,
    pub shallow_contour: f64,
    pub deep_contour: f64,
    pub simplified_symbols: bool,
    pub plain_boundaries: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { safety_contour: 3.0, shallow_contour: 2.0, deep_contour: 10.0, simplified_symbols: false, plain_boundaries: true }
    }
}

pub struct S101 {
    id: usize,
    pub cat: Catalogue,
    pub fc: Arc<Fc>,
    mapper: Mapper,
    pub sheets: Sheets,
    tokens: HashMap<String, u32>,
    extra: Mutex<Vec<(String, f32)>>,
    params: Vec<(String, String, String)>,
    rules: PathBuf,
    /// Background colour token (no-data, or water of unknown depth).
    background: Mutex<String>,
    /// Whether the chart being loaded has depth areas.
    saw_depth: AtomicBool,
    pub errors: AtomicUsize,
}

static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

thread_local! {
    static ENGINE: RefCell<Option<(usize, host::Engine)>> = const { RefCell::new(None) };
}

/// Where downloaded catalogues are kept.
pub fn cache_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        return Some(base.join("RustCPN").join(format!("s101-{PC_VERSION}")));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let base = if cfg!(target_os = "macos") {
        home.join("Library/Caches")
    } else {
        std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or(home.join(".cache"))
    };
    Some(base.join("RustCPN").join(format!("s101-{PC_VERSION}")))
}

fn get(url: &str) -> anyhow::Result<Vec<u8>> {
    let resp = ureq::get(url).set("User-Agent", "RustCPN/0.1").timeout(std::time::Duration::from_secs(120)).call()?;
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut resp.into_reader(), &mut buf)?;
    Ok(buf)
}

/// The folder holding `PortrayalCatalog/` and `FeatureCatalogue.xml`:
/// `dir` if given, else the cache, downloading what is missing.
pub fn ensure_catalogues(dir: Option<&Path>) -> anyhow::Result<PathBuf> {
    if let Some(d) = dir {
        return Ok(d.to_path_buf());
    }
    let d = cache_dir().ok_or_else(|| anyhow::anyhow!("no home folder for the S-101 cache"))?;
    let pc = d.join("PortrayalCatalog");
    let fcp = d.join("FeatureCatalogue.xml");
    if pc.join("portrayal_catalogue.xml").exists() && fcp.exists() {
        return Ok(d);
    }
    std::fs::create_dir_all(&d)?;
    if !pc.join("portrayal_catalogue.xml").exists() {
        eprintln!("downloading the S-101 Portrayal Catalogue {PC_VERSION} from github.com/iho-ohi …");
        let gz = get(PC_URL)?;
        let tmp = d.join("PortrayalCatalog.partial");
        let _ = std::fs::remove_dir_all(&tmp);
        let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(&gz[..]));
        for e in ar.entries()? {
            let mut e = e?;
            let path = e.path()?.into_owned();
            let mut comps = path.components();
            comps.next(); // "S-101_Portrayal-Catalogue-2.1.0/"
            let rest = comps.as_path();
            let Ok(inner) = rest.strip_prefix("PortrayalCatalog") else { continue };
            if inner.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                continue;
            }
            let out = tmp.join(inner);
            if e.header().entry_type().is_dir() {
                std::fs::create_dir_all(&out)?;
            } else if e.header().entry_type().is_file() {
                if let Some(p) = out.parent() {
                    std::fs::create_dir_all(p)?;
                }
                e.unpack(&out)?;
            }
        }
        anyhow::ensure!(tmp.join("portrayal_catalogue.xml").exists(), "unexpected portrayal catalogue archive layout");
        let _ = std::fs::remove_dir_all(&pc);
        std::fs::rename(&tmp, &pc)?;
    }
    if !fcp.exists() {
        eprintln!("downloading the S-101 Feature Catalogue {PC_VERSION} from github.com/iho-ohi …");
        let xml = get(FC_URL)?;
        std::fs::write(d.join("FeatureCatalogue.xml.partial"), &xml)?;
        std::fs::rename(d.join("FeatureCatalogue.xml.partial"), &fcp)?;
    }
    Ok(d)
}

fn fmt_param(v: f64) -> String {
    format!("{v:.1}")
}

impl S101 {
    pub fn load(dir: &Path, s: &Settings) -> anyhow::Result<Self> {
        let t0 = std::time::Instant::now();
        let cat = Catalogue::load(&dir.join("PortrayalCatalog"))?;
        let fc = Arc::new(Fc::parse(&std::fs::read_to_string(dir.join("FeatureCatalogue.xml"))?)?);
        let mapper = Mapper::new(&fc);
        let sheets = Sheets::build(&cat);
        let mut tokens = HashMap::new();
        for (i, t) in cat.tokens.iter().enumerate() {
            let idx = FIRST + i as u32;
            if (idx as usize) < PALETTE_LEN {
                tokens.insert(t.clone(), idx);
            }
        }
        let overrides: HashMap<&str, String> = [
            ("SafetyContour", fmt_param(s.safety_contour)),
            ("SafetyDepth", fmt_param(s.safety_contour)),
            ("ShallowContour", fmt_param(s.shallow_contour)),
            ("DeepContour", fmt_param(s.deep_contour)),
            ("FourShades", "true".into()),
            ("ShallowWaterDangers", "false".into()),
            ("SimplifiedSymbols", s.simplified_symbols.to_string()),
            ("PlainBoundaries", s.plain_boundaries.to_string()),
        ]
        .into_iter()
        .collect();
        let params = cat
            .params
            .iter()
            .map(|p| (p.id.clone(), p.kind.clone(), overrides.get(p.id.as_str()).cloned().unwrap_or_else(|| p.default.clone())))
            .collect();
        let rules = cat.root.join("Rules");
        eprintln!(
            "S-101: {} feature types, {} symbols, {} line styles, {} area fills; sprite sheets in {:.0} ms",
            fc.features.len(),
            cat.symbols.len(),
            cat.line_styles.len(),
            cat.area_fills.len(),
            t0.elapsed().as_secs_f64() * 1e3
        );
        Ok(S101 {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            cat,
            fc,
            mapper,
            sheets,
            tokens,
            extra: Mutex::new(Vec::new()),
            params,
            rules,
            background: Mutex::new("NODTA".into()),
            saw_depth: AtomicBool::new(false),
            errors: AtomicUsize::new(0),
        })
    }

    /// Call after loading a chart: water outside depth areas is no-data,
    /// unless the chart has no depth areas at all (OpenStreetMap data),
    /// where it is shown as water of unknown depth.
    pub fn chart_loaded(&self) {
        let token = if self.saw_depth.swap(false, Ordering::Relaxed) { "NODTA" } else { "DEPMS" };
        *self.background.lock().unwrap() = token.into();
    }

    /// Palette index of a colour token with transparency (0 = opaque).
    fn color(&self, token: &str, transparency: f32) -> u32 {
        let base = self.tokens.get(token).copied().unwrap_or(FIRST);
        if transparency <= 0.01 {
            return base;
        }
        let mut extra = self.extra.lock().unwrap();
        let next = FIRST as usize + self.tokens.len();
        if let Some(i) = extra.iter().position(|(t, a)| t == token && (a - transparency).abs() < 0.01) {
            return (next + i) as u32;
        }
        if next + extra.len() >= PALETTE_LEN {
            return base;
        }
        extra.push((token.to_string(), transparency));
        (next + extra.len() - 1) as u32
    }

    /// The full palette for day or night: built-in colours below
    /// [`FIRST`], then the S-101 tokens and their transparent variants.
    pub fn palette(&self, night: bool) -> [[f32; 4]; PALETTE_LEN] {
        let mut out = style::palette(night);
        let name = if night { "Night" } else { "Day" };
        let Some(p) = self.cat.palettes.get(name) else { return out };
        let rgba = |t: &str, alpha: f32| {
            let c = p.get(t).copied().unwrap_or([255, 0, 255]);
            [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, alpha]
        };
        for (t, &i) in &self.tokens {
            out[i as usize] = rgba(t, 1.0);
        }
        let next = FIRST as usize + self.tokens.len();
        for (k, (t, a)) in self.extra.lock().unwrap().iter().enumerate() {
            if next + k < PALETTE_LEN {
                out[next + k] = rgba(t, 1.0 - a);
            }
        }
        out[style::BG as usize] = rgba(&self.background.lock().unwrap(), 1.0);
        out
    }

    /// Runs the portrayal rules over one tile and converts their output.
    pub fn portray(&self, layers: &[Layer], tile: (u32, u32, u32)) -> Vec<FeatureOut> {
        let named: Vec<(&str, &[crate::mvt::Feature])> = layers.iter().map(|l| (l.name.as_str(), &l.features[..])).collect();
        let (feats, spatial_features) = self.mapper.tile(&self.fc, &named);
        if feats.is_empty() {
            return Vec::new();
        }
        if feats.iter().any(|f| f.code == "DepthArea") {
            self.saw_depth.store(true, Ordering::Relaxed);
        }
        let ext = layers.first().map_or(4096.0, |l| l.extent as f64);
        let geoms = feats.iter().map(|f| layers[f.src.0].features[f.src.1].parts.clone()).collect();
        let ctx = host::TileCtx { feats, spatial_features, geoms, tile: (tile.0, tile.1, tile.2, ext), out: Vec::new() };
        let result = ENGINE.with(|cell| {
            let mut cell = cell.borrow_mut();
            if cell.as_ref().is_none_or(|(id, _)| *id != self.id) {
                let e = host::Engine::new(&self.rules, self.fc.clone(), &self.params)?;
                *cell = Some((self.id, e));
            }
            let (_, e) = cell.as_ref().unwrap();
            let before = *e.errors.borrow();
            let r = e.portray(ctx);
            self.errors.fetch_add(*e.errors.borrow() - before, Ordering::Relaxed);
            r
        });
        let ctx = match result {
            Ok(c) => c,
            Err(e) => {
                if self.errors.fetch_add(1, Ordering::Relaxed) == 0 {
                    eprintln!("S-101 portrayal failed for tile {tile:?}: {e:#}");
                }
                return Vec::new();
            }
        };
        // Scale denominators shrink with latitude on a Mercator map.
        let n = (1u64 << tile.0) as f64;
        let lat = (std::f64::consts::PI * (1.0 - 2.0 * (tile.2 as f64 + 0.5) / n)).sinh().atan();
        let zoom_of = |s: Option<f64>| s.map_or(0.0, |s| (279_541_132.0 * lat.cos() / s).log2() as f32);

        let dump = crate::debug::debug().s101_dump.as_deref().is_some_and(|v| v == format!("{}/{}/{}", tile.0, tile.1, tile.2));
        let mut out = Vec::with_capacity(ctx.out.len());
        for (fi, instr) in &ctx.out {
            let f = &ctx.feats[*fi];
            if dump {
                let mut attrs: Vec<_> = f.attrs.iter().map(|((p, c), v)| format!("{p}/{c}={}", v.join(","))).collect();
                attrs.sort();
                eprintln!("{} [{}] {:?} {:?} {}\n    {instr}", f.code, layers[f.src.0].name, f.prim, f.mode, attrs.join(" "));
            }
            let mut outs = Vec::new();
            for item in instr::parse(instr) {
                let min_zoom = match item.scale_min.or(f.scamin) {
                    Some(s) => zoom_of(Some(s)),
                    None => default_min_zoom(&item),
                };
                self.convert(&item, f.mode, f.prim, min_zoom, &mut outs);
            }
            if !outs.is_empty() {
                out.push((f.src.0, f.src.1, outs));
            }
        }
        out
    }

    fn convert(&self, it: &Item, mode: Mode, prim: Prim, min_zoom: f32, outs: &mut Vec<Out>) {
        let order = (it.priority.clamp(0, 99) as u16) * 4 + 2 * it.over_radar as u16;
        let lines_only = mode == Mode::Edges;
        let points_only = mode == Mode::Anchor;
        // ECDIS show these "more information here" markers on hover only.
        if it.info_marker {
            return;
        }
        match &it.prim {
            IPrim::Fill { token, transparency } if !lines_only && !points_only && prim == Prim::Surface => {
                outs.push(Out::Fill { prio: order, color: self.color(token, *transparency) });
            }
            IPrim::Pattern(name) if !lines_only && !points_only && prim == Prim::Surface => {
                if let Some(icon) = self.sheets.icons.get(&format!("af:{name}")) {
                    outs.push(Out::PatFill { order, icon: *icon, min_zoom });
                }
            }
            IPrim::Line(r) if !points_only && matches!(prim, Prim::Curve | Prim::Surface) => match r {
                LineRef::Simple { dashes, interval, width, color } => {
                    outs.push(Out::Stroke {
                        prio: order,
                        color: self.color(color, 0.0),
                        width: (width * MM_PX).max(1.0),
                        dash: dash_kind(dashes, *interval),
                    });
                }
                LineRef::Named(name) => {
                    if let Some(icon) = self.sheets.icons.get(&format!("ls:{name}")) {
                        outs.push(Out::PatLine { order, icon: *icon, width: icon.size_day[1], min_zoom });
                    } else if let Some(parts) = self.cat.line_styles.get(name) {
                        for p in parts {
                            if let Some(pen) = &p.pen {
                                outs.push(Out::Stroke {
                                    prio: order,
                                    color: self.color(&pen.color, 0.0),
                                    width: (pen.width * MM_PX).max(1.0),
                                    dash: dash_kind(&p.dashes, p.interval),
                                });
                            }
                        }
                    }
                }
            },
            IPrim::Point { symbol, rotation, geo, scale, .. } if !lines_only => {
                if let Some(icon) = self.sheets.icons.get(&format!("sym:{symbol}")) {
                    outs.push(Out::Sprite { order, icon: *icon, rotate: *rotation, map: *geo, scale: *scale, min_zoom });
                }
            }
            IPrim::Text { text, offset, color, size, align } if !lines_only => {
                outs.push(Out::Label {
                    runs: vec![TextRun { text: text.clone(), size: (size * 1.15).round(), dy: 0.0 }],
                    color: self.color(color, 0.0),
                    prio: 1000u16.saturating_sub(it.priority.clamp(0, 99) as u16 * 10),
                    min_zoom,
                    offset: [offset[0] * MM_PX, -offset[1] * MM_PX],
                    align: *align,
                });
            }
            _ => {}
        }
    }
}

/// When symbols and text appear if the data gives no scale minimum: the
/// tiles hold harbour-scale detail, which would bury the chart further out.
fn default_min_zoom(it: &Item) -> f32 {
    match (&it.prim, it.viewing_group) {
        (IPrim::Text { .. }, _) => 12.5,
        (IPrim::Point { .. }, 33010..=33099) => 12.5,
        (IPrim::Point { .. }, 27000..=27999) => 11.0,
        (IPrim::Point { .. }, 14000..=14999) => 11.5,
        (IPrim::Point { .. }, _) => 12.0,
        (IPrim::Pattern(_), _) => 11.0,
        _ => 0.0,
    }
}

/// The closest of the GPU's dash patterns to an S-100 dash definition.
fn dash_kind(dashes: &[(f32, f32)], interval: f32) -> Dash {
    let on: f32 = dashes.iter().map(|d| d.1).sum();
    if dashes.is_empty() || interval <= 0.0 || on >= interval * 0.95 {
        Dash::Solid
    } else if on < 1.0 {
        Dash::Dotted
    } else if interval > 8.0 {
        Dash::Long
    } else {
        Dash::Dashed
    }
}
