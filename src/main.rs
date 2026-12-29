//! RustCPN — a GPU nautical chart viewer that draws S-57 chart data packed as
//! Mapbox Vector Tiles directly, without converting them to S-57 cells first.
//!
//!   rustcpn [TILE_DIR | TILES.mbtiles] [--night] [--center LON,LAT] [--zoom Z]
//!             [--screenshot OUT.png] [--size WxH] [--dpr N] [--no-ui]
//!             [--portrayal s101|mapbox|basic] [--s101 DIR] [--style STYLE.json] [--sprites SPRITE_DIR]
//!             [--route LON,LAT:LON,LAT]
//!             [--min-depth M] [--lock-wait MIN]
//!             [--pref-depth M] [--fairway-pref PCT] [--smoothing PCT]
//!             [--shore M] [--shortest] [--narrow-width M] [--grid]
//!             [--bench FRAMES] [--msaa 1|2|4|8] [--switch-to CHART] [--switch-style STYLE]
//!             [--mobile] [--sim-gps LON,LAT,KNOTS,COURSE] [--orientation north|course] [--rotation DEG]
//!             [--ais] [--ais-file RECORDING.iq]
//!
//! Drag (mouse or one finger) to pan, scroll/pinch (trackpad or two fingers) to zoom, twist (trackpad or two fingers)
//! to turn; on a touch screen double tap or tap-drag (down in, up out) zooms in and a two-finger tap out (src/gesture.rs);
//! click to tap, right-click to drop a pin (a long press), Esc hides the side column,
//! N day/night, C next chart, R reset view, +/- zoom, arrows pan.
//!
//! Without a path it opens the chart used last, else the first one in the
//! Charts folder (Settings; by default `data/` in the current folder or next
//! to the program, and if there is none it asks for one). The chart and
//! style used last are remembered.

// A release build on Windows is a GUI program: no console window opens when
// it is started from Explorer. See `attach_console` for terminals.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ais;
mod debug;
mod draw;
mod geo;
mod gui;
mod gesture;
mod gps;
mod identify;
#[cfg(target_os = "ios")]
mod ios;
mod lod;
mod mbstyle;
mod mesh;
mod mobile;
mod mvt;
mod orient;
mod osm;
mod persist;
mod render;
mod route;
#[cfg(feature = "s101")]
mod s101;
mod scene;
mod search;
mod sprites;
mod start;
mod state;
mod stream;
mod style;
mod styles;
mod text;
mod tiles;
mod units;

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use lod::{FramePlan, Lod};
use render::{ChartFrame, Globals, GpuOptions, OVERSCAN, Renderer};
use scene::{Scene, TILE};

struct Args {
    /// Tile folder or MBTiles file given on the command line.
    dir: Option<PathBuf>,
    night: bool,
    center: Option<(f64, f64)>,
    zoom: Option<f64>,
    screenshot: Option<PathBuf>,
    size: (u32, u32),
    dpr: Option<f64>,
    style: Option<PathBuf>,
    sprites: Option<PathBuf>,
    /// "s101", "mapbox" or "basic".
    portrayal: Option<String>,
    /// Folder with the S-101 catalogues (default: download and cache).
    s101: Option<PathBuf>,
    no_ui: bool,
    grid: bool,
    bench: Option<usize>,
    msaa: Option<u32>,
    shortest: bool,
    /// Least width of a narrow passage (m).
    narrow_width: Option<f64>,
    shore: Option<f64>,
    route: Option<((f64, f64), (f64, f64))>,
    min_depth: Option<f64>,
    lock_wait: Option<f64>,
    fairway_pref: Option<f32>,
    smoothing: Option<f32>,
    pref_depth: Option<f64>,
    /// Headless test: switch to this chart (by name) before the screenshot.
    switch_to: Option<String>,
    /// Headless test: switch to this style (key or label) before the screenshot.
    switch_style: Option<String>,
    /// `--mobile`: preview the phone or tablet with its screen insets (on
    /// iOS always). The same layout is the desktop's too, without insets.
    mobile: bool,
    /// A simulated own position: start, speed (kn) and course.
    sim_gps: Option<[f64; 4]>,
    /// Ships from an AIS dongle, or from a recording of one.
    ais: Option<ais::Source>,
    /// North up or course up for this run (overrides the saved choice).
    orientation: Option<orient::Mode>,
    /// A fixed rotation (bearing at the top, °), for testing.
    rotation: Option<f64>,
}

fn parse_args() -> anyhow::Result<Args> {
    let mut a = Args {
        dir: None,
        night: false,
        center: None,
        zoom: None,
        screenshot: None,
        size: (1400, 900),
        dpr: None,
        style: None,
        sprites: None,
        portrayal: None,
        s101: None,
        no_ui: false,
        grid: false,
        bench: None,
        msaa: None,
        shortest: false,
        narrow_width: None,
        shore: None,
        route: None,
        min_depth: None,
        lock_wait: None,
        fairway_pref: None,
        smoothing: None,
        pref_depth: None,
        switch_to: None,
        switch_style: None,
        mobile: cfg!(target_os = "ios"),
        sim_gps: None,
        ais: None,
        orientation: None,
        rotation: None,
    };
    // RUSTCPN_ORIENTATION=course does what --orientation does.
    if let Ok(v) = std::env::var("RUSTCPN_ORIENTATION") {
        a.orientation = Some(orient::Mode::parse(&v).ok_or_else(|| anyhow::anyhow!("RUSTCPN_ORIENTATION: north or course"))?);
    }
    let mut dir = None;
    let mut it = std::env::args().skip(1);
    while let Some(s) = it.next() {
        let mut val = || it.next().ok_or_else(|| anyhow::anyhow!("{s} needs a value"));
        match s.as_str() {
            "--night" => a.night = true,
            "--no-ui" => a.no_ui = true,
            "--grid" => a.grid = true,
            "--mobile" => a.mobile = true,
            "--sim-gps" => {
                let v: Vec<f64> = val()?.split(',').map(|x| x.trim().parse()).collect::<Result<_, _>>()?;
                anyhow::ensure!(v.len() == 4, "--sim-gps LON,LAT,KNOTS,COURSE");
                a.sim_gps = Some([v[0], v[1], v[2], v[3]]);
            }
            "--ais" => a.ais = Some(ais::Source::Dongle),
            "--ais-file" => a.ais = Some(ais::Source::Recording(val()?.into())),
            "--orientation" => {
                let v = val()?;
                a.orientation = Some(orient::Mode::parse(&v).ok_or_else(|| anyhow::anyhow!("--orientation: north or course, not {v}"))?);
            }
            "--rotation" => a.rotation = Some(val()?.parse()?),
            "--bench" => a.bench = Some(val()?.parse()?),
            "--msaa" => a.msaa = Some(val()?.parse()?),
            "--shortest" => a.shortest = true,
            "--narrow-width" => a.narrow_width = Some(val()?.parse()?),
            "--shore" => a.shore = Some(val()?.parse()?),
            "--min-depth" => a.min_depth = Some(val()?.parse()?),
            "--lock-wait" => a.lock_wait = Some(val()?.parse()?),
            "--fairway-pref" => a.fairway_pref = Some(val()?.parse()?),
            "--smoothing" => a.smoothing = Some(val()?.parse()?),
            "--pref-depth" => a.pref_depth = Some(val()?.parse()?),
            "--route" => {
                let v = val()?;
                let ll = |s: &str| -> anyhow::Result<(f64, f64)> {
                    let (lo, la) = s.split_once(',').ok_or_else(|| anyhow::anyhow!("--route LON,LAT:LON,LAT"))?;
                    Ok((lo.trim().parse()?, la.trim().parse()?))
                };
                let (p, q) = v.split_once(':').ok_or_else(|| anyhow::anyhow!("--route LON,LAT:LON,LAT"))?;
                a.route = Some((ll(p)?, ll(q)?));
            }
            "--style" => a.style = Some(val()?.into()),
            "--switch-to" => a.switch_to = Some(val()?),
            "--switch-style" => a.switch_style = Some(val()?),
            "--sprites" => a.sprites = Some(val()?.into()),
            "--portrayal" => a.portrayal = Some(val()?.to_string()),
            "--s101" => a.s101 = Some(val()?.into()),
            "--center" => {
                let v = val()?;
                let (lo, la) = v.split_once(',').ok_or_else(|| anyhow::anyhow!("--center LON,LAT"))?;
                a.center = Some((lo.parse()?, la.parse()?));
            }
            "--zoom" => a.zoom = Some(val()?.parse()?),
            "--dpr" => a.dpr = Some(val()?.parse()?),
            "--screenshot" => a.screenshot = Some(val()?.into()),
            "--size" => {
                let v = val()?;
                let (w, h) = v.split_once('x').ok_or_else(|| anyhow::anyhow!("--size WxH"))?;
                a.size = (w.parse()?, h.parse()?);
            }
            "-h" | "--help" => {
                println!(
                    "{}",
                    include_str!("main.rs").lines().take(19).map(|l| l.trim_start_matches("//!")).collect::<Vec<_>>().join("\n")
                );
                std::process::exit(0);
            }
            _ => dir = Some(PathBuf::from(s)),
        }
    }
    a.dir = dir;
    Ok(a)
}

/// Charts to offer: every `.mbtiles` file and tile folder (`Z/X/Y.mvt`) in
/// `folder` (the Charts folder setting, or its `data/`; without one, the
/// first `data/` found in `search_roots`) and next to `extra`, plus `extra`
/// itself. Files come before folders (a folder may still be downloading),
/// each sorted by name; a folder is left out when an `.mbtiles` file of the
/// same name sits beside it.
fn find_charts(extra: Option<&Path>, folder: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = extra.and_then(|p| p.parent()).map(Path::to_path_buf).into_iter().collect();
    match folder {
        Some(f) => dirs.extend([f.to_path_buf(), f.join("data")]),
        None => dirs.extend(search_roots().iter().map(|r| r.join("data")).find(|d| d.is_dir())),
    }
    // iOS: charts copied into the app's Documents folder (Files app, AirDrop).
    #[cfg(target_os = "ios")]
    dirs.extend(std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Documents")));
    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| Some(e.ok()?.path())).collect();
        entries.sort_by_key(|p| (p.is_dir(), p.clone()));
        for p in &entries {
            let mbtiles = p.is_file() && p.extension().is_some_and(|e| e == "mbtiles");
            let folder = p.is_dir() && tiles::is_tile_dir(p) && !p.with_extension("mbtiles").is_file();
            if (mbtiles || folder) && seen.insert(canon(p)) {
                out.push(p.clone());
            }
        }
    }
    if let Some(p) = extra
        && seen.insert(canon(p))
    {
        out.insert(0, p.to_path_buf());
    }
    out
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// A chart's name for the picker and title: the file or folder name.
fn chart_name(p: &Path) -> String {
    let n = if tiles::is_mbtiles(p) { p.file_stem() } else { p.file_name() };
    n.map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

/// Where the last chart opened in the window is remembered.
fn last_chart_file() -> Option<PathBuf> {
    persist::config_file("RUSTCPN_LAST_CHART", "last_chart.txt")
}

fn remembered_chart() -> Option<PathBuf> {
    let p = PathBuf::from(std::fs::read_to_string(last_chart_file()?).ok()?.trim());
    p.exists().then_some(p)
}

fn remember_chart(p: &Path) {
    let Some(f) = last_chart_file() else { return };
    let r = f.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&f, canon(p).to_string_lossy().as_bytes()));
    if let Err(e) = r {
        eprintln!("could not save {}: {e}", f.display());
    }
}

fn last_style_file() -> Option<PathBuf> {
    persist::config_file("RUSTCPN_LAST_STYLE", "last_style.txt")
}

fn remembered_style() -> Option<String> {
    Some(std::fs::read_to_string(last_style_file()?).ok()?.trim().to_string()).filter(|s| !s.is_empty())
}

fn remember_style(key: &str) {
    let Some(f) = last_style_file() else { return };
    let r = f.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&f, key));
    if let Err(e) = r {
        eprintln!("could not save {}: {e}", f.display());
    }
}

/// A way to draw the chart, as offered in the Style menu.
#[derive(Clone)]
enum StyleOpt {
    /// IHO S-101 portrayal rules.
    #[cfg(feature = "s101")]
    S101,
    /// The Mapbox GL style made for the chart's dataset (or --style).
    Auto,
    /// One particular Mapbox GL style.
    Mapbox(styles::StyleInfo),
    /// Built-in shapes and colours only.
    Basic,
}

impl StyleOpt {
    fn label(&self) -> String {
        match self {
            #[cfg(feature = "s101")]
            StyleOpt::S101 => "S-101".into(),
            StyleOpt::Auto => "Style matching the chart".into(),
            StyleOpt::Mapbox(s) => format!("Style: {}", s.name),
            StyleOpt::Basic => "Basic".into(),
        }
    }
    fn is_s101(&self) -> bool {
        #[cfg(feature = "s101")]
        if matches!(self, StyleOpt::S101) {
            return true;
        }
        false
    }
    /// Name used on the command line and in `last_style.txt`.
    fn key(&self) -> String {
        match self {
            #[cfg(feature = "s101")]
            StyleOpt::S101 => "s101".into(),
            StyleOpt::Auto => "mapbox".into(),
            StyleOpt::Mapbox(s) => s.path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            StyleOpt::Basic => "basic".into(),
        }
    }
}

/// Folders searched for `data/` when no Charts folder is set: the current
/// folder and its parent, then the program's folder and its parent (so a
/// program started from Explorer or Finder finds the data beside it).
fn search_roots() -> Vec<PathBuf> {
    let mut v = vec![PathBuf::from("."), PathBuf::from("..")];
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        v.push(d.join(".."));
        v.insert(2, d);
    }
    v
}

/// Folders searched for `style/` and `symbols/sprites`: next to the chart's
/// data folder, then `search_roots`.
fn data_roots(chart: &Path) -> Vec<PathBuf> {
    let mut v = vec![tiles::project_root(chart)];
    v.extend(search_roots());
    v
}

/// The styles folder: the Styles folder setting (or its `style/`, if the
/// project folder was picked), else a `style/` in `data_roots`.
fn style_dir(styles_dir: Option<&Path>, chart: &Path) -> Option<PathBuf> {
    if let Some(d) = styles_dir {
        let sub = d.join("style");
        return Some(if styles::find(d).is_empty() && sub.is_dir() { sub } else { d.to_path_buf() });
    }
    data_roots(chart).iter().map(|r| r.join("style")).find(|d| d.is_dir())
}

/// The Style menu: S-101, the chart's own style, every day style, Basic.
fn style_opts(cfg: &PortrayalCfg, chart: &Path) -> Vec<StyleOpt> {
    let mut v = vec![StyleOpt::Auto];
    #[cfg(feature = "s101")]
    v.insert(0, StyleOpt::S101);
    v.extend(style_dir(cfg.styles_dir.as_deref(), chart).map(|d| styles::find(&d)).unwrap_or_default().into_iter().map(StyleOpt::Mapbox));
    v.push(StyleOpt::Basic);
    v
}

/// What building a portrayal needs, shareable with loader threads. The S-101
/// rules are loaded once, on first use, and kept.
#[derive(Clone)]
struct PortrayalCfg {
    #[cfg(feature = "s101")]
    s101_dir: Option<PathBuf>,
    #[cfg(feature = "s101")]
    safety_contour: f64,
    style: Option<PathBuf>,
    sprites: Option<PathBuf>,
    /// The Styles folder setting.
    styles_dir: Option<PathBuf>,
    #[cfg(feature = "s101")]
    s101: Arc<std::sync::Mutex<Option<Arc<s101::S101>>>>,
}

/// Build the portrayal `opt` for `chart`.
fn portrayal_for(cfg: &PortrayalCfg, opt: &StyleOpt, chart: &Path) -> anyhow::Result<(scene::Portrayal, render::SpriteSource)> {
    match opt {
        #[cfg(feature = "s101")]
        StyleOpt::S101 => {
            let mut cache = cfg.s101.lock().expect("S-101 cache lock poisoned");
            let s = match &*cache {
                Some(s) => s.clone(),
                None => {
                    let settings = s101::Settings { safety_contour: cfg.safety_contour, ..Default::default() };
                    let s = Arc::new(s101::S101::load(&s101::ensure_catalogues(cfg.s101_dir.as_deref())?, &settings)?);
                    *cache = Some(s.clone());
                    s
                }
            };
            Ok((scene::Portrayal::S101(s.clone()), render::SpriteSource::S101(s)))
        }
        StyleOpt::Basic => Ok((scene::Portrayal::Basic, render::SpriteSource::None)),
        StyleOpt::Auto | StyleOpt::Mapbox(_) => {
            let style = match opt {
                StyleOpt::Mapbox(s) => s.path.clone(),
                _ => match cfg.style.clone() {
                    Some(p) => p,
                    None => {
                        let all = style_dir(cfg.styles_dir.as_deref(), chart).map(|d| styles::find(&d)).unwrap_or_default();
                        let st = styles::for_chart(&all, &chart_name(chart));
                        st.map(|s| s.path.clone()).ok_or_else(|| anyhow::anyhow!("no style/*.json found"))?
                    }
                },
            };
            let (ic, dir) = load_icons(&style, cfg.sprites.as_deref(), chart)?;
            Ok((scene::Portrayal::Mapbox(ic), render::SpriteSource::Dir(dir)))
        }
    }
}

/// A chart loaded and indexed, ready to show.
struct Loaded {
    scene: Scene,
    index: search::Index,
    depth: route::DepthGrid,
}

/// Load a chart's tiles and build its search index and route grid.
fn load_chart(path: &Path, portrayal: &scene::Portrayal) -> anyhow::Result<Loaded> {
    let t0 = Instant::now();
    let mut scene = scene::load_with(path, portrayal.view())?;
    #[cfg(feature = "s101")]
    if let scene::Portrayal::S101(s) = portrayal {
        s.chart_loaded();
    }
    eprintln!(
        "loaded {} from {}: {} tiles (levels {}), {} features in {:.0} ms: {} symbols, {} icons, {} labels",
        chart_name(path),
        path.display(),
        scene.tile_count,
        scene
            .levels
            .iter()
            .map(|l| format!("z{}: {} tiles / {} blocks", l.zoom, l.tiles.len(), l.blocks.len()))
            .collect::<Vec<_>>()
            .join(", "),
        scene.feature_count,
        t0.elapsed().as_secs_f64() * 1000.0,
        scene.symbols.len(),
        scene.sprites.len(),
        scene.labels.len(),
    );
    let t1 = Instant::now();
    let index = search::Index::build(std::mem::take(&mut scene.places), (TILE * 3.0) as f32);
    let depth = std::mem::replace(&mut scene.depth, route::DepthGrid::new(0, 0, Vec::new()));
    eprintln!(
        "search: {} named places; route grid {}x{} tiles ({:.0} MB) in {:.0} ms",
        index.len(),
        depth.tw,
        depth.th,
        depth.bytes() as f64 / 1e6,
        t1.elapsed().as_secs_f64() * 1000.0
    );
    Ok(Loaded { scene, index, depth })
}

/// Pan/zoom/rotation state. `center` is in world units (f64 so deep zoom
/// stays exact) and sits at the middle of the screen; `rot` is the bearing
/// at the top of the screen (°, 0 = north up), the chart turning about the
/// middle.
#[derive(Clone, Copy)]
struct Camera {
    center: [f64; 2],
    scale: f64, // logical px per world unit
    rot: f64,
    data_zoom: u32,
}

impl Camera {
    /// Equivalent web-map zoom (512 px tiles), used for style thresholds.
    fn zoom(&self) -> f64 {
        self.data_zoom as f64 + (self.scale * TILE / 512.0).log2()
    }
    fn set_zoom(&mut self, z: f64) {
        self.scale = 512.0 / TILE * 2f64.powf(z - self.data_zoom as f64);
    }
    /// Screen offset (logical px) of a world offset: turned by -rot.
    fn to_screen_vec(&self, d: [f64; 2]) -> [f64; 2] {
        let (s, c) = self.rot.to_radians().sin_cos();
        [(d[0] * c + d[1] * s) * self.scale, (d[1] * c - d[0] * s) * self.scale]
    }
    /// World offset of a screen offset (logical px).
    fn to_world_vec(&self, d: [f64; 2]) -> [f64; 2] {
        let (s, c) = self.rot.to_radians().sin_cos();
        [(d[0] * c - d[1] * s) / self.scale, (d[0] * s + d[1] * c) / self.scale]
    }
    fn world_to_screen(&self, w: [f64; 2], vp: [f64; 2]) -> [f64; 2] {
        let d = self.to_screen_vec([w[0] - self.center[0], w[1] - self.center[1]]);
        [d[0] + vp[0] / 2.0, d[1] + vp[1] / 2.0]
    }
    fn screen_to_world(&self, p: [f64; 2], vp: [f64; 2]) -> [f64; 2] {
        let d = self.to_world_vec([p[0] - vp[0] / 2.0, p[1] - vp[1] / 2.0]);
        [self.center[0] + d[0], self.center[1] + d[1]]
    }
    /// Moves the chart along with a finger that moved `d` logical px.
    fn pan(&mut self, d: [f64; 2]) {
        let w = self.to_world_vec(d);
        self.center = [self.center[0] - w[0], self.center[1] - w[1]];
    }
    /// The world rect around the screen `vp` grown by `pad` px on every
    /// side (with the chart turned, the turned rect's bounding box).
    fn view_rect(&self, vp: [f64; 2], pad: f64) -> [f64; 4] {
        let corners =
            [[-pad, -pad], [vp[0] + pad, -pad], [-pad, vp[1] + pad], [vp[0] + pad, vp[1] + pad]].map(|p| self.screen_to_world(p, vp));
        let (mut r, mut q) = ([f64::MAX; 2], [f64::MIN; 2]);
        for c in corners {
            r = [r[0].min(c[0]), r[1].min(c[1])];
            q = [q[0].max(c[0]), q[1].max(c[1])];
        }
        [r[0], r[1], q[0], q[1]]
    }
    /// Zoom by `factor` keeping the world point under `anchor` fixed.
    fn zoom_at(&mut self, factor: f64, anchor: [f64; 2], vp: [f64; 2]) {
        let before = self.screen_to_world(anchor, vp);
        let z = (self.zoom() + factor.log2()).clamp(MIN_ZOOM, MAX_ZOOM);
        self.set_zoom(z);
        let after = self.screen_to_world(anchor, vp);
        self.center[0] += before[0] - after[0];
        self.center[1] += before[1] - after[1];
    }
}

/// What the overscan cache was last drawn for. Same scale and night mode
/// means only the centre may differ, and a pan within the margin is a copy.
#[derive(Clone, Copy, PartialEq)]
struct CacheKey {
    center: [f64; 2],
    /// Physical px per world unit.
    scale: f64,
    /// Rotation (°).
    rot: f64,
    night: bool,
}

/// Speed kept per millisecond by a chart gliding after a pan. UIKit's
/// `UIScrollView.DecelerationRate` is 0.998 (`.normal`, lists) or 0.99
/// (`.fast`, paging); a chart wants something in between. A flick at v px/s
/// glides v / 1000 × r / (1 − r) px: 0.9955 makes that about v / 4.5.
const DECELERATION: f64 = 0.9955;

/// The zoom range (web-map zoom).
const MIN_ZOOM: f64 = 7.0;
const MAX_ZOOM: f64 = 22.0;

/// Zoom speed kept per millisecond by a tap-drag zoom carrying on after
/// the finger lifts (a little quicker to settle than the pan glide).
const ZOOM_DECELERATION: f64 = 0.993;

/// How long a double tap's or two-finger tap's zoom takes (s).
const ZOOM_ANIM: f64 = 0.25;

/// A zoom easing from one level to another about a screen point.
#[derive(Clone, Copy)]
struct ZoomAnim {
    from: f64,
    to: f64,
    start: Instant,
    anchor: [f64; 2],
}

fn lonlat_to_world(scene: &Scene, lon: f64, lat: f64) -> [f64; 2] {
    let n = (1u64 << scene.zoom) as f64;
    let x = (lon + 180.0) / 360.0 * n;
    let lr = lat.to_radians();
    let y = (1.0 - (lr.tan() + 1.0 / lr.cos()).ln() / std::f64::consts::PI) / 2.0 * n;
    [(x - scene.origin.0 as f64) * TILE, (y - scene.origin.1 as f64) * TILE]
}

/// Why `App::renderer` can't fail (see there).
const NO_RENDERER: &str = "renderer used before resumed/screenshot created it";

struct App {
    args: Args,
    scene: Scene,
    cam: Camera,
    night: bool,
    renderer: Option<Renderer>,
    cursor: [f64; 2],
    drag: Option<[f64; 2]>,
    /// Where the left button went down on the chart: let go there, it is a
    /// tap for the shared layout.
    click_at: Option<[f64; 2]>,
    /// Cmd or Ctrl is held: a trackpad scroll zooms instead of panning.
    zoom_key: bool,
    /// The pointer was in the see-through title bar (its glass shows).
    in_title: bool,
    /// Where a press in the title bar went down (points): the window moves
    /// once the pointer does, so a plain click starts no move.
    title_press: Option<[f64; 2]>,
    /// Fingers on the chart (touch screens): id and last logical position.
    /// One finger pans, two pinch-zoom; a third is ignored.
    touches: Vec<(u64, [f64; 2])>,
    /// Recent one-finger positions (time, logical px), to measure the
    /// speed of a pan when the finger lifts; cleared by a pinch.
    pan_samples: std::collections::VecDeque<(Instant, [f64; 2])>,
    /// The chart still gliding after a pan: velocity (logical px/s) and the
    /// time it was last moved.
    fling: Option<([f64; 2], Instant)>,
    /// Taps, double taps, tap-drag zoom, two-finger taps and long presses
    /// on the chart (a long press drops a pin on the phone layout).
    gesture: gesture::Recognizer,
    /// A double tap's or two-finger tap's zoom under way.
    zoom_anim: Option<ZoomAnim>,
    /// Recent tap-drag zoom levels (time, zoom) and its anchor, to carry the
    /// zoom on when the finger lifts.
    zoom_samples: std::collections::VecDeque<(Instant, f64)>,
    zoom_anchor_at: [f64; 2],
    /// A tap-drag zoom carrying on: speed (levels/s) and when last moved.
    zoom_fling: Option<(f64, Instant)>,
    /// A trackpad twist's recent total turn (°), and the turn still gliding
    /// after it: speed (°/s), last step and the point it turns about.
    twist_samples: std::collections::VecDeque<(Instant, f64)>,
    twist_fling: Option<(f64, Instant, [f64; 2])>,
    /// The last touch or click, to keep egui's follow-up frames coming
    /// for a moment after it.
    input_at: Option<Instant>,
    /// Draw the chart into the cache next frame even if the view still fits.
    chart_dirty: bool,
    /// What the cache holds; None until first drawn.
    cache: Option<CacheKey>,
    /// Times the chart was drawn into the cache (for --bench).
    chart_draws: usize,
    /// Settings' MSAA value last passed to the renderer.
    applied_msaa: u32,
    /// Time spent building the egui panel last frame (for --bench).
    ui_ms: f64,
    /// Pointer was over the panel at the last cursor move.
    pointer_over_ui: bool,
    /// egui frames run so far.
    ui_frames: u64,
    /// --bench: per-frame [ui, prep, acquire, encode, overlay, submit] ms.
    bench: Vec<[f64; 6]>,
    /// Time spent in the overlay (egui paint) last frame, and in chart prep.
    overlay_ms: f64,
    prep_ms: f64,
    lod: Lod,
    sprite_src: render::SpriteSource,
    /// Level drawn first (for the title) and blocks drawn last frame.
    stats: (u32, usize),
    tools: state::Tools,
    gui: Option<gui::Gui>,
    /// When egui next wants a frame (cursor blink, animations).
    next_repaint: Option<Instant>,
    /// --route, applied once the UI exists.
    pending_route: Option<(state::Marker, state::Marker)>,
    /// Charts to pick from and the one shown.
    charts: Vec<PathBuf>,
    chart: usize,
    portrayal: Arc<scene::Portrayal>,
    /// The portrayal's symbols for the panel (identify, chart key).
    symbols: identify::Symbols,
    /// A chart or style loading in the background: (chart, style) and the result.
    loading: Option<((usize, usize), mpsc::Receiver<anyhow::Result<Reloaded>>)>,
    /// The Style menu and the entry shown.
    styles: Vec<StyleOpt>,
    style: usize,
    pcfg: PortrayalCfg,
    /// Chart and style lists found after a folder change, while the chart
    /// or style shown is not among them (it stays listed until another loads).
    scanned: Option<(Vec<PathBuf>, Vec<StyleOpt>)>,
    /// The phone layout, when used instead of the panel.
    mobile: Option<mobile::Mobile>,
    /// Own position source and its latest fix.
    gps: Option<gps::Gps>,
    fix: Option<gps::Fix>,
    /// Turns the chart for course up / leg up.
    rotator: orient::Rotator,
    /// The two-finger twist under way (or trackpad rotation).
    twist: orient::Twist,
    /// On a computer (no follow button): the chart was turned by hand, so
    /// the mode waits until the compass is clicked.
    turned: bool,
    /// The chart follows the ship this frame (the mode acts only then).
    following: bool,
    /// When the app started (the rotator's clock).
    started: Instant,
    /// Streams the chart's fills and lines in (None until the event loop or
    /// the headless renderer exists).
    streamer: Option<stream::Streamer>,
    /// iOS: the window is in the app's scene (see `ios::attach_to_scene`).
    #[cfg(target_os = "ios")]
    in_scene: bool,
}

/// A chart loaded with a portrayal in the background.
struct Reloaded {
    chart: Loaded,
    portrayal: scene::Portrayal,
    sprite_src: render::SpriteSource,
}

impl App {
    fn fit(&mut self, vp: [f64; 2]) {
        let (lo, hi) = self.scene.bounds;
        self.cam.center = [(lo[0] + hi[0]) as f64 / 2.0, (lo[1] + hi[1]) as f64 / 2.0];
        self.cam.scale = (vp[0] / (hi[0] - lo[0]) as f64).min(vp[1] / (hi[1] - lo[1]) as f64) * 0.95;
        if let Some((lon, lat)) = self.args.center {
            self.cam.center = lonlat_to_world(&self.scene, lon, lat);
        }
        if let Some(z) = self.args.zoom {
            self.cam.set_zoom(z);
        }
        self.chart_dirty = true;
    }

    fn logical_viewport(&self) -> [f64; 2] {
        let r = self.renderer();
        let dpr = self.dpr();
        let s = r.size();
        [s[0] as f64 / dpr, s[1] as f64 / dpr]
    }

    /// Finger `i` moved from `old` to its current position: with one finger,
    /// drag the chart along; with two, also zoom by how much the distance
    /// between them changed, about their midpoint, so the chart stays under
    /// both fingers.
    fn touch_moved(&mut self, i: usize, old: [f64; 2], vp: [f64; 2]) {
        let new = self.touches[i].1;
        let Some(&(_, other)) = self.touches.iter().enumerate().find(|&(j, _)| j != i).map(|(_, t)| t) else {
            self.cam.pan([new[0] - old[0], new[1] - old[1]]);
            return;
        };
        let mid = |a: [f64; 2]| [(a[0] + other[0]) / 2.0, (a[1] + other[1]) / 2.0];
        let dist = |a: [f64; 2]| ((a[0] - other[0]).powi(2) + (a[1] - other[1]).powi(2)).sqrt();
        let (m0, m1) = (mid(old), mid(new));
        self.cam.pan([m1[0] - m0[0], m1[1] - m0[1]]);
        let (d0, d1) = (dist(old), dist(new));
        if d0 > 1.0 && d1 > 1.0 {
            self.cam.zoom_at(d1 / d0, m1, vp);
            // Fingers turning clockwise on screen turn the chart with them
            // (the bearing at the top goes down).
            let ang = |a: [f64; 2]| (a[1] - other[1]).atan2(a[0] - other[0]).to_degrees();
            self.twist(-orient::diff(ang(old), ang(new)), m1, vp);
        }
        self.cursor = m1;
    }

    /// The fingers (or trackpad) turned the chart by `d`° about `at`: once
    /// the twist counts, the chart turns with it and stops following.
    fn twist(&mut self, d: f64, at: [f64; 2], vp: [f64; 2]) {
        let Some(d) = self.twist.step(d).filter(|_| self.args.rotation.is_none() && !self.locked()) else { return };
        if let Some(m) = self.mobile.as_mut() {
            m.unfollow();
        }
        self.turned = true;
        let before = self.cam.screen_to_world(at, vp);
        self.rotator.turn_by(d);
        self.cam.rot = self.rotator.shown;
        let after = self.cam.screen_to_world(at, vp);
        self.cam.center = [self.cam.center[0] + before[0] - after[0], self.cam.center[1] + before[1] - after[1]];
    }

    /// The phone layout's chart is locked against touches.
    fn locked(&self) -> bool {
        self.mobile.as_ref().is_some_and(|m| m.locked())
    }

    /// The twist is over: onto north if let go near it.
    fn end_twist(&mut self) {
        if std::mem::take(&mut self.twist).on {
            self.rotator.release(self.started.elapsed().as_secs_f64());
        }
    }

    /// Where a touch gesture zooms: about `at`, or about the ship while
    /// following it, so following keeps it where it was.
    fn zoom_anchor(&self, at: [f64; 2], vp: [f64; 2]) -> [f64; 2] {
        match (self.following, self.fix) {
            (true, Some(f)) => self.cam.world_to_screen(lonlat_to_world(&self.scene, f.lon, f.lat), vp),
            _ => at,
        }
    }

    /// Zooms `levels` in (out if negative) about `at`, eased over
    /// `ZOOM_ANIM`; on top of a zoom still under way.
    fn zoom_by(&mut self, levels: f64, at: [f64; 2]) {
        let from = self.cam.zoom();
        let to = (self.zoom_anim.map_or(from, |a| a.to) + levels).clamp(MIN_ZOOM, MAX_ZOOM);
        self.zoom_anim = Some(ZoomAnim { from, to, start: Instant::now(), anchor: at });
        self.redraw();
    }

    /// Moves an eased zoom on (frames are asked for in `about_to_wait`).
    fn animate_zoom(&mut self) {
        let Some(a) = self.zoom_anim else { return };
        let vp = self.logical_viewport();
        let k = (a.start.elapsed().as_secs_f64() / ZOOM_ANIM).min(1.0);
        let z = a.from + (a.to - a.from) * (1.0 - (1.0 - k).powi(3));
        let anchor = self.zoom_anchor(a.anchor, vp);
        self.cam.zoom_at(2f64.powf(z - self.cam.zoom()), anchor, vp);
        if k >= 1.0 {
            self.zoom_anim = None;
        }
    }

    /// Does what a touch gesture on the chart asks for.
    fn gesture(&mut self, a: Option<gesture::Action>, vp: [f64; 2]) {
        use gesture::Action;
        let Some(a) = a else { return };
        match a {
            Action::Pass | Action::Hold => return,
            Action::SingleTap(at) => {
                if let Some(m) = self.mobile.as_mut() {
                    m.tap(at);
                }
            }
            Action::LongPress(at) => {
                let w = self.cam.screen_to_world(at, vp);
                if let Some(m) = self.mobile.as_mut() {
                    m.long_press(w);
                    gps::haptic();
                    // The finger no longer pans the chart.
                    self.touches.clear();
                    self.pan_samples.clear();
                }
            }
            Action::DoubleTap(at) => self.zoom_by(1.0, at),
            Action::TwoFingerTap(at) => self.zoom_by(-1.0, at),
            Action::DragZoom { factor, anchor } => {
                self.zoom_anim = None;
                let at = self.zoom_anchor(anchor, vp);
                self.cam.zoom_at(factor, at, vp);
                let now = Instant::now();
                self.zoom_anchor_at = anchor;
                self.zoom_samples.push_back((now, self.cam.zoom()));
                while self.zoom_samples.front().is_some_and(|s| now - s.0 > Duration::from_millis(100)) {
                    self.zoom_samples.pop_front();
                }
            }
        }
        self.redraw();
    }

    fn dpr(&self) -> f64 {
        if let Some(d) = self.args.dpr {
            return d;
        }
        self.renderer.as_ref().and_then(|r| r.window.as_ref()).map(|w| w.scale_factor()).unwrap_or(1.0)
    }

    fn globals(&self) -> (Globals, [f32; 4]) {
        let r = self.renderer();
        let dpr = self.dpr();
        let palette = match &*self.portrayal {
            #[cfg(feature = "s101")]
            scene::Portrayal::S101(s) => s.palette(self.night),
            _ => style::palette(self.night),
        };
        let clear = palette[style::BG as usize];
        (
            Globals {
                center: [self.cam.center[0] as f32, self.cam.center[1] as f32],
                viewport: r.cache_size(),
                scale: (self.cam.scale * dpr) as f32,
                zoom: self.cam.zoom() as f32,
                dpr: dpr as f32,
                night: if self.night { 1.0 } else { 0.0 },
                rot: {
                    let (s, c) = self.cam.rot.to_radians().sin_cos();
                    [c as f32, s as f32]
                },
                _pad: [0.0; 2],
                palette,
            },
            clear,
        )
    }

    /// Re-rank zoom levels for the current camera; rebuild the LOD state
    /// only when the ranking changes.
    fn update_lod(&mut self) {
        let order = lod::level_order(&self.scene, self.cam.zoom());
        if order != self.lod.order {
            self.lod = Lod::new(&self.scene, order);
        }
    }

    /// Logical size of the overscan cache: the window plus the margin.
    fn cache_viewport(&self) -> [f64; 2] {
        let s = self.renderer().cache_size();
        let dpr = self.dpr();
        [s[0] as f64 / dpr, s[1] as f64 / dpr]
    }

    /// Offset in physical px at which the cache can show the current view,
    /// or None if it has to be drawn again.
    fn cache_offset(&self) -> Option<[i32; 2]> {
        let k = self.cache?;
        let scale = self.cam.scale * self.dpr();
        if self.chart_dirty || k.scale != scale || k.rot != self.cam.rot || k.night != self.night {
            return None;
        }
        // The shift on screen (turned like the chart), in physical px.
        let d = self.cam.to_screen_vec([self.cam.center[0] - k.center[0], self.cam.center[1] - k.center[1]]);
        let d = [(d[0] * self.dpr()).round(), (d[1] * self.dpr()).round()];
        let m = OVERSCAN as f64;
        (d[0].abs() <= m && d[1].abs() <= m).then_some([d[0] as i32, d[1] as i32])
    }

    fn plan(&mut self) -> FramePlan {
        let vp = self.cache_viewport();
        // Pad by a margin so wide lines/symbols at block edges aren't cut.
        // With the chart turned, the turned rect's bounding box.
        let r = self.cam.view_rect(vp, 40.0);
        let (a, b) = ([r[0], r[1]], [r[2], r[3]]);
        // Fetch the blocks one view-width around too, for panning.
        let (w, h) = (b[0] - a[0], b[1] - a[1]);
        let view = [a[0] as f32, a[1] as f32, b[0] as f32, b[1] as f32];
        let ahead = [(a[0] - w) as f32, (a[1] - h) as f32, (b[0] + w) as f32, (b[1] + h) as f32];
        let plan = self.lod.plan(&self.scene, view, ahead);
        self.stats = (self.scene.levels[self.lod.order[0]].zoom, plan.blocks_drawn);
        if let Some(st) = self.streamer.as_mut() {
            st.want(&plan.wanted);
            st.touch(&plan.drawn);
        }
        plan
    }

    /// Place labels over the whole cache, not just the window, so they stay
    /// put while the view pans within it.
    fn update_labels(&mut self) {
        let vp = self.cache_viewport();
        let cam = self.cam;
        let zoom = self.cam.zoom() as f32;
        let project = move |p: [f32; 2]| {
            let s = cam.world_to_screen([p[0] as f64, p[1] as f64], vp);
            [s[0] as f32, s[1] as f32]
        };
        let (lod, scene) = (&self.lod, &self.scene);
        self.renderer.as_mut().expect(NO_RENDERER).update_labels(
            project,
            [vp[0] as f32, vp[1] as f32],
            zoom,
            self.cam.rot.to_radians() as f32,
            |level, pos| lod.label_shown(scene, level, pos),
        );
    }

    /// Hide icons that would overlap more important ones, over the whole
    /// cache like the labels.
    fn update_icons(&mut self, plan: &FramePlan) {
        // RUSTCPN_NO_DECLUTTER shows every icon (comparisons).
        if debug::debug().no_declutter {
            return;
        }
        let vp = self.cache_viewport();
        let cam = self.cam;
        let project = move |p: [f32; 2]| {
            let s = cam.world_to_screen([p[0] as f64, p[1] as f64], vp);
            [s[0] as f32, s[1] as f32]
        };
        let ranges: Vec<std::ops::Range<u32>> = plan.passes.iter().flat_map(|p| p.sprites.iter().cloned()).collect();
        let zoom = self.cam.zoom() as f32;
        self.renderer.as_mut().expect(NO_RENDERER).update_icons(&self.scene, &ranges, project, [vp[0] as f32, vp[1] as f32], zoom);
    }

    /// Runs one egui frame (building the panel and overlay) and keeps its
    /// output for painting. Headless runs pass the raw input themselves.
    fn run_ui(&mut self, raw: Option<egui::RawInput>) {
        self.turn_chart();
        let Some(gui) = self.gui.as_mut() else { return };
        let window = self.renderer.as_ref().and_then(|r| r.window.clone());
        let raw = match (raw, gui.winit.as_mut(), window.as_ref()) {
            (Some(r), _, _) => r,
            (None, Some(st), Some(w)) => st.take_egui_input(w),
            _ => return,
        };
        let r = self.renderer.as_ref().expect(NO_RENDERER);
        let dpr = self.args.dpr.unwrap_or_else(|| window.as_ref().map(|w| w.scale_factor()).unwrap_or(1.0));
        let s = r.size();
        let vp = [s[0] as f64 / dpr, s[1] as f64 / dpr];
        let insets = Self::insets(window.as_deref(), dpr);
        if debug::debug().sizes
            && self.ui_frames == 5
            && let Some(w) = window.as_deref()
        {
            eprintln!(
                "sizes: renderer {:?} dpr {dpr} vp {vp:?} inner {:?} outer {:?} pos {:?} insets {insets:?} egui screen {:?} ppp {}",
                s,
                w.inner_size(),
                w.outer_size(),
                w.inner_position(),
                raw.screen_rect,
                gui.ctx.pixels_per_point()
            );
        }
        let mut view = state::View {
            cam: &mut self.cam,
            scene: &self.scene,
            vp,
            night: &mut self.night,
            symbols: &mut self.symbols,
        };
        let tools = &mut self.tools;
        let orient = tools.orient;
        let (mobile, fix) = (&mut self.mobile, self.fix);
        // A camera move from the panel (search jump) is picked up by
        // cache_offset like any other.
        let out = gui.ctx.run(raw, |ctx| {
            if let Some(m) = mobile.as_mut() {
                m.show(ctx, &mut view, tools, fix, insets);
            }
        });
        let delay = gui.finish(out, window.as_deref());
        self.ui_frames += 1;
        // The compass: a quick turn to north; either way a click on it also
        // gives a chart turned by hand on a computer back to the mode.
        if std::mem::take(&mut self.tools.north_now) {
            self.rotator.to_north(self.started.elapsed().as_secs_f64());
            self.turned = false;
        }
        if std::mem::take(&mut self.tools.follow_now) {
            self.turned = false;
        }
        self.turned &= self.tools.orient == orient;
        // egui asks for follow-up frames after any input, e.g. six for one
        // scroll tick to animate its smooth scrolling. Each one would redraw
        // the whole chart, so only honour them when the panel can actually
        // be changing: pointer over it, typing, a route being planned, or
        // the first frames (layout and fade-in).
        let ctx = &gui.ctx;
        // On a touch screen the pointer is gone as soon as the finger
        // lifts, so also honour them shortly after any input.
        let live = self.ui_frames < 10
            || self.input_at.is_some_and(|t| t.elapsed() < Duration::from_secs(1))
            || ctx.is_pointer_over_area()
            || ctx.is_using_pointer()
            || ctx.wants_keyboard_input()
            || self.tools.busy()
            || self.tools.compass_hint.is_some();
        if !live {
            return;
        }
        // Asked for from about_to_wait: a redraw requested while drawing is
        // lost on iOS.
        if delay < Duration::from_secs(60) {
            self.next_repaint = Some(Instant::now() + delay);
        }
    }

    /// Turns the chart for this frame (before the UI lays out over it):
    /// the compass choice, the course over ground, and on the phone while
    /// navigating the leg being sailed. Held while a finger moves the chart.
    fn turn_chart(&mut self) {
        self.cam.rot = match self.args.rotation {
            Some(r) => r.rem_euclid(360.0),
            None => {
                let f = self.fix;
                // On the phone: the follow button. On a computer, which has
                // none: a fix in the middle of the view, not turned by hand.
                self.following = match &self.mobile {
                    Some(m) => m.following(),
                    None => {
                        !self.turned
                            && self.renderer.is_some()
                            && f.is_some_and(|f| {
                                let vp = self.logical_viewport();
                                let p = self.cam.world_to_screen(lonlat_to_world(&self.scene, f.lon, f.lat), vp);
                                (p[0] - vp[0] / 2.0).hypot(p[1] - vp[1] / 2.0) < vp[0].min(vp[1]) / 4.0
                            })
                    }
                };
                let input = orient::Input {
                    mode: self.tools.orient,
                    course: f.and_then(|f| f.course),
                    speed: f.and_then(|f| f.speed),
                    fix_time: f.map_or(0.0, |f| f.time),
                    leg: self.mobile.as_ref().and_then(|m| m.leg),
                    busy: !self.touches.is_empty() || self.drag.is_some() || self.fling.is_some(),
                    follow: self.following,
                };
                self.rotator.update(self.started.elapsed().as_secs_f64(), &input)
            }
        };
    }

    /// The system's margins in logical px: the safe area on iOS, a phone's
    /// on other systems when trying the phone layout.
    fn insets(window: Option<&Window>, dpr: f64) -> mobile::Insets {
        if cfg!(target_os = "ios") {
            if let Some((w, Ok(p))) = window.map(|w| (w, w.inner_position())) {
                let (inner, outer) = (w.inner_size(), w.outer_size());
                let l = |v: f64| (v / dpr) as f32;
                return mobile::Insets {
                    top: l(p.y as f64),
                    left: l(p.x as f64),
                    bottom: l(outer.height as f64 - p.y as f64 - inner.height as f64),
                    right: l(outer.width as f64 - p.x as f64 - inner.width as f64),
                };
            }
            return mobile::Insets::default();
        }
        mobile::Insets { top: 54.0, bottom: 34.0, left: 0.0, right: 0.0 }
    }

    /// The finger lifted: keep the chart moving at the speed it was being
    /// dragged, unless it had come to rest.
    fn start_fling(&mut self) {
        let samples = std::mem::take(&mut self.pan_samples);
        let (Some(a), Some(b)) = (samples.front(), samples.back()) else { return };
        let dt = (b.0 - a.0).as_secs_f64();
        let idle = b.0.elapsed().as_secs_f64();
        if dt < 0.01 || idle > 0.08 {
            return;
        }
        let v = [(b.1[0] - a.1[0]) / dt, (b.1[1] - a.1[1]) / dt];
        if v[0].hypot(v[1]) > 150.0 {
            self.fling = Some((v, Instant::now()));
        }
    }

    /// The tap-drag zoom's speed when the finger lifts carries it on.
    fn start_zoom_fling(&mut self) {
        let samples = std::mem::take(&mut self.zoom_samples);
        let (Some(a), Some(b)) = (samples.front(), samples.back()) else { return };
        let dt = (b.0 - a.0).as_secs_f64();
        // Lifted after holding still: no momentum.
        if dt < 0.01 || b.0.elapsed() > Duration::from_millis(60) {
            return;
        }
        let v = (b.1 - a.1) / dt;
        if v.abs() > 0.5 {
            self.zoom_fling = Some((v, Instant::now()));
        }
    }

    /// The trackpad twist ended: keep turning at the speed it was turning,
    /// unless it had come to rest; else settle now.
    fn start_twist_fling(&mut self) {
        let samples = std::mem::take(&mut self.twist_samples);
        let v = match (samples.front(), samples.back()) {
            (Some(a), Some(b)) if (b.0 - a.0).as_secs_f64() >= 0.01 && b.0.elapsed() < Duration::from_millis(60) => {
                (b.1 - a.1) / (b.0 - a.0).as_secs_f64()
            }
            _ => 0.0,
        };
        if v.abs() > 20.0 {
            self.twist_fling = Some((v, Instant::now(), self.cursor));
        } else {
            self.end_twist();
        }
    }

    /// Turns a gliding twist on, slowing like the zoom glide; settles
    /// (onto north if near it) when it stops.
    fn twist_glide(&mut self) {
        let Some((v, last, at)) = self.twist_fling else { return };
        if self.locked() {
            self.twist_fling = None;
            self.end_twist();
            return;
        }
        let now = Instant::now();
        let dt = (now - last).as_secs_f64().min(0.1);
        let decay = ZOOM_DECELERATION.powf(dt * 1000.0);
        let k = if decay < 1.0 { (decay - 1.0) / (1000.0 * ZOOM_DECELERATION.ln()) } else { dt };
        let vp = self.logical_viewport();
        self.twist(v * k, at, vp);
        let v = v * decay;
        if v.abs() < 5.0 {
            self.twist_fling = None;
            self.end_twist();
        } else {
            self.twist_fling = Some((v, now, at));
        }
        self.redraw();
    }

    /// Carries a tap-drag zoom on, slowing like the pan glide, until it
    /// stops or reaches the zoom limits.
    fn zoom_glide(&mut self) {
        if self.locked() {
            self.zoom_fling = None;
        }
        let Some((v, last)) = self.zoom_fling else { return };
        let now = Instant::now();
        let dt = (now - last).as_secs_f64().min(0.1);
        let decay = ZOOM_DECELERATION.powf(dt * 1000.0);
        let k = if decay < 1.0 { (decay - 1.0) / (1000.0 * ZOOM_DECELERATION.ln()) } else { dt };
        let vp = self.logical_viewport();
        let from = self.cam.zoom();
        let to = (from + v * k).clamp(MIN_ZOOM, MAX_ZOOM);
        let at = self.zoom_anchor(self.zoom_anchor_at, vp);
        self.cam.zoom_at(2f64.powf(to - from), at, vp);
        let v = v * decay;
        self.zoom_fling = (v.abs() > 0.05 && to > MIN_ZOOM && to < MAX_ZOOM).then_some((v, now));
        self.redraw();
    }

    /// Moves a gliding chart on and slows it down the way UIKit scroll views
    /// do, by a fixed factor per millisecond (`DECELERATION`); asks for the
    /// next frame until it stops.
    fn glide(&mut self) {
        if self.locked() {
            self.fling = None;
        }
        let Some((mut v, last)) = self.fling else { return };
        let now = Instant::now();
        let dt = (now - last).as_secs_f64().min(0.1);
        let decay = DECELERATION.powf(dt * 1000.0);
        // Distance covered while the speed decays over dt.
        let k = if decay < 1.0 { (decay - 1.0) / (1000.0 * DECELERATION.ln()) } else { dt };
        self.cam.pan([v[0] * k, v[1] * k]);
        v = [v[0] * decay, v[1] * decay];
        if v[0].hypot(v[1]) < 15.0 {
            self.fling = None;
        } else {
            self.fling = Some((v, now));
            self.redraw();
        }
    }

    /// Starts streaming the current scene's fills and lines.
    fn start_streaming(&mut self) {
        let waker = self.tools.waker.clone();
        self.streamer = Some(stream::Streamer::new(self.scene.source.clone(), self.portrayal.clone(), waker, stream::default_budget()));
    }

    /// Uploads blocks that finished building; true if any did.
    fn receive_blocks(&mut self) -> bool {
        let (Some(st), Some(r)) = (self.streamer.as_mut(), self.renderer.as_mut()) else { return false };
        let got = st.receive(&mut self.scene, r);
        if got {
            self.chart_dirty = true;
        }
        got
    }

    /// Headless: builds every block the current view needs, so the
    /// screenshot shows the whole chart.
    fn load_view_now(&mut self) {
        self.update_lod();
        for _ in 0..4 {
            let plan = self.plan();
            let now: Vec<_> = plan.wanted[..plan.now].to_vec();
            if now.is_empty() {
                break;
            }
            let (Some(st), Some(r)) = (self.streamer.as_mut(), self.renderer.as_mut()) else { return };
            st.load_now(&mut self.scene, r, &self.portrayal, &now);
        }
        if let Some((n, bytes)) = self.streamer.as_ref().map(stream::Streamer::stats) {
            eprintln!("streamed {n} blocks, {:.1} MB", bytes as f64 / (1 << 20) as f64);
        }
        self.chart_dirty = true;
    }

    /// Reads the position source; true if there is a new fix.
    fn poll_gps(&mut self) -> bool {
        let f = self.gps.as_ref().and_then(gps::Gps::latest);
        let new = f.is_some() && f.map(|f| f.time) != self.fix.map(|f| f.time);
        if new {
            self.fix = f;
        }
        new
    }

    /// GPU options to start the renderer with: the saved settings, with
    /// --msaa overriding them for this run only.
    fn gpu_opts(&self) -> GpuOptions {
        let o = self.tools.gpu_opts;
        GpuOptions { msaa: self.args.msaa.unwrap_or(o.msaa), ..o }
    }

    /// The renderer. It exists from `resumed` (or the start of a
    /// screenshot) on, and nothing that needs it runs before. (Where the
    /// borrow must stay on the field, `self.renderer` is used with the same
    /// `expect`.)
    fn renderer(&self) -> &Renderer {
        self.renderer.as_ref().expect(NO_RENDERER)
    }

    fn set_renderer(&mut self, r: Renderer) {
        self.tools.gpu = state::GpuStatus {
            active_msaa: r.msaa(),
        };
        self.applied_msaa = self.tools.gpu_opts.msaa;
        self.renderer = Some(r);
    }

    fn draw(&mut self, shot: Option<&std::path::Path>) -> anyhow::Result<()> {
        // Anti-aliasing changed in the Settings window.
        if self.tools.gpu_opts.msaa != self.applied_msaa {
            self.applied_msaa = self.tools.gpu_opts.msaa;
            self.tools.gpu.active_msaa = self.renderer.as_mut().expect(NO_RENDERER).set_msaa(self.applied_msaa);
            self.chart_dirty = true;
        }
        let tp = Instant::now();
        // Pan within the margin: copy the cache. Otherwise draw it again,
        // centred on the current view.
        let offset = self.cache_offset();
        let chart = if offset.is_none() {
            self.update_lod();
            let plan = self.plan();
            self.update_labels();
            self.update_icons(&plan);
            let (g, clear) = self.globals();
            Some((g, clear, plan))
        } else {
            None
        };
        let key = CacheKey { center: self.cam.center, scale: self.cam.scale * self.dpr(), rot: self.cam.rot, night: self.night };
        self.prep_ms = tp.elapsed().as_secs_f64() * 1000.0;
        let mut ov_ms = 0.0;
        let dpr = self.dpr();
        let r = self.renderer.as_mut().expect(NO_RENDERER);
        r.glass = self.mobile.as_ref().map_or((0, 0.0), |m| ((m.title_bar as f64 * dpr).round() as u32, m.glass()));
        let size = r.size();
        let size = [size[0] as u32, size[1] as u32];
        let mut gui = self.gui.as_mut();
        let mut overlay = |d: &wgpu::Device, q: &wgpu::Queue, e: &mut wgpu::CommandEncoder, v: &wgpu::TextureView| {
            if let Some(gui) = gui.as_mut() {
                let t = Instant::now();
                gui.paint(d, q, e, v, size);
                ov_ms = t.elapsed().as_secs_f64() * 1000.0;
            }
        };
        let frame = chart.as_ref().map(|(g, clear, plan)| ChartFrame { globals: g, clear: *clear, plan });
        let offset = offset.unwrap_or([0, 0]);
        let drawn = match shot {
            Some(p) => r.screenshot(frame, offset, p, &mut overlay).map(|_| true),
            None => r.render(frame, offset, &mut overlay),
        };
        self.overlay_ms = ov_ms;
        if chart.is_some() && matches!(drawn, Ok(true)) {
            self.cache = Some(key);
            self.chart_dirty = false;
            self.chart_draws += 1;
        }
        // The window system gave no frame to draw in: try again shortly.
        if shot.is_none() && !matches!(drawn, Ok(true)) {
            let wait = Duration::from_millis(if drawn.is_ok() { 16 } else { 250 });
            self.next_repaint = Some(Instant::now() + wait);
        }
        drawn.map(|_| ())
    }

    /// Start loading chart `i` in the background, in the current style.
    fn switch_chart(&mut self, i: usize) {
        self.reload(i, self.style);
    }

    /// Start loading `chart` drawn with `style` in the background, unless
    /// that is what is shown.
    fn reload(&mut self, chart: usize, style: usize) {
        if (chart, style) != (self.chart, self.style) {
            self.start_load(chart, style);
        }
    }

    /// The Charts or Styles folder changed: look for charts and styles again,
    /// and load another if the chart shown is no longer offered, or the
    /// styles changed (then in the style matching the chart, unless S-101).
    fn rescan(&mut self) {
        self.tools.folder_note = None;
        let styles_changed = self.pcfg.styles_dir != self.tools.styles_dir;
        self.pcfg.styles_dir = self.tools.styles_dir.clone();
        let mut charts = find_charts(self.args.dir.as_deref(), self.tools.charts_dir.as_deref());
        if charts.is_empty() {
            self.tools.folder_note = Some("No charts there: pick a folder with .mbtiles files or tile folders.".into());
            charts = self.scanned.take().map_or_else(|| self.charts.clone(), |(c, _)| c);
        }
        let cur = canon(&self.charts[self.chart]);
        let chart = charts.iter().position(|c| canon(c) == cur).unwrap_or(0);
        let styles = style_opts(&self.pcfg, &charts[chart]);
        if self.pcfg.styles_dir.is_some() && !styles.iter().any(|s| matches!(s, StyleOpt::Mapbox(_))) {
            self.tools.folder_note = Some("No Mapbox GL styles (.json) there.".into());
        }
        let restyle = styles_changed && !self.styles[self.style].is_s101();
        let key = if restyle { StyleOpt::Auto.key() } else { self.styles[self.style].key() };
        self.set_lists(charts, styles);
        let style = self.styles.iter().position(|s| s.key() == key).unwrap_or(self.style);
        if (chart, style) != (self.chart, self.style) || restyle {
            self.start_load(chart, style);
        }
        self.redraw();
    }

    /// Offer `charts` and `styles` in the panel. The chart and style shown
    /// stay listed (at the end) if they are not among them, until another
    /// loads, so that `chart` and `style` keep pointing at them.
    fn set_lists(&mut self, mut charts: Vec<PathBuf>, mut styles: Vec<StyleOpt>) {
        let full = (charts.clone(), styles.clone());
        let cur = self.charts[self.chart].clone();
        self.chart = charts.iter().position(|c| canon(c) == canon(&cur)).unwrap_or_else(|| {
            charts.push(cur);
            charts.len() - 1
        });
        let cur = self.styles[self.style].clone();
        self.style = styles.iter().position(|s| s.key() == cur.key()).unwrap_or_else(|| {
            styles.push(cur);
            styles.len() - 1
        });
        self.scanned = (charts.len() != full.0.len() || styles.len() != full.1.len()).then_some(full);
        self.tools.charts = charts.iter().map(|p| chart_name(p)).collect();
        self.tools.styles = styles.iter().map(StyleOpt::label).collect();
        self.tools.chart_sel = self.chart;
        self.tools.style_sel = self.style;
        self.charts = charts;
        self.styles = styles;
    }

    /// Start loading `chart` drawn with `style` in the background.
    fn start_load(&mut self, chart: usize, style: usize) {
        if chart >= self.charts.len() || style >= self.styles.len() || self.loading.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let (path, opt, cfg, waker) = (self.charts[chart].clone(), self.styles[style].clone(), self.pcfg.clone(), self.tools.waker.clone());
        std::thread::spawn(move || {
            let r = portrayal_for(&cfg, &opt, &path)
                .and_then(|(portrayal, sprite_src)| Ok(Reloaded { chart: load_chart(&path, &portrayal)?, portrayal, sprite_src }));
            let _ = tx.send(r);
            if let Some(w) = waker {
                w();
            }
        });
        self.loading = Some(((chart, style), rx));
        if chart != self.chart {
            self.tools.chart_loading = Some(chart);
        }
        if style != self.style {
            self.tools.style_loading = Some(style);
        }
        self.tools.chart_error = None;
        self.redraw();
    }

    /// Swap in a chart or style that finished loading. The view stays on
    /// the same spot and zoom if the new chart covers it.
    fn poll_chart(&mut self) {
        let Some(((i, st), rx)) = &self.loading else { return };
        let (i, st) = (*i, *st);
        let res = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("loader stopped")),
        };
        self.loading = None;
        self.tools.chart_loading = None;
        self.tools.style_loading = None;
        let what = format!("{} ({})", chart_name(&self.charts[i]), self.styles[st].label());
        let r = match res {
            Ok(r) => r,
            Err(e) => {
                eprintln!("could not load {what}: {e:#}");
                self.tools.chart_error = Some(format!("Could not load {what}: {e:#}"));
                self.redraw();
                return;
            }
        };
        if let Some(rd) = self.renderer.as_mut()
            && let Err(e) = rd.set_sprites(&r.sprite_src).and_then(|_| rd.set_scene(&r.chart.scene))
        {
            eprintln!("could not show {what}: {e:#}");
            self.tools.chart_error = Some(format!("Could not show {what}: {e:#}"));
            self.redraw();
            return;
        }
        let l = r.chart;
        self.portrayal = Arc::new(r.portrayal);
        self.sprite_src = r.sprite_src;
        self.symbols = identify::Symbols::new(self.portrayal.clone(), self.sprite_src.dir());
        let (lon, lat) = self.scene.to_lonlat(self.cam.center);
        let zoom = self.cam.zoom();
        self.tools.set_data(l.index, l.depth, l.scene.proj());
        self.scene = l.scene;
        self.lod = Lod::new(&self.scene, lod::level_order(&self.scene, zoom));
        self.start_streaming();
        self.cam.data_zoom = self.scene.zoom;
        let c = lonlat_to_world(&self.scene, lon, lat);
        let (lo, hi) = self.scene.bounds;
        if (lo[0] as f64..=hi[0] as f64).contains(&c[0]) && (lo[1] as f64..=hi[1] as f64).contains(&c[1]) {
            self.cam.center = c;
            self.cam.set_zoom(zoom);
            self.chart_dirty = true;
        } else {
            self.args.center = None;
            self.args.zoom = None;
            let vp = self.logical_viewport();
            self.fit(vp);
        }
        self.cache = None;
        self.chart = i;
        self.style = st;
        // Drop what a folder change left listed only because it was shown.
        if let Some((c, s)) = self.scanned.take() {
            self.set_lists(c, s);
        }
        self.tools.chart_sel = self.chart;
        self.tools.style_sel = self.style;
        if self.args.screenshot.is_none() {
            remember_chart(&self.charts[self.chart]);
            remember_style(&self.styles[self.style].key());
        }
        self.set_title();
        self.redraw();
    }

    fn set_title(&self) {
        if let Some(w) = self.renderer.as_ref().and_then(|r| r.window.as_ref()) {
            w.set_title(&format!("RustCPN — {} · {}", chart_name(&self.charts[self.chart]), self.styles[self.style].label()));
        }
    }

    fn redraw(&self) {
        if let Some(w) = self.renderer.as_ref().and_then(|r| r.window.as_ref()) {
            w.request_redraw();
        }
    }
}

/// Height of a Mac window's title bar (points): the strip the window
/// buttons sit in, kept clear by the UI and dragging the window. A little
/// taller than the system's own 28; `mac_buttons` centres the buttons in it.
#[cfg(target_os = "macos")]
const MAC_TITLE_BAR: f32 = 32.0;

/// Centres a Mac window's close, minimise and zoom buttons in the
/// `MAC_TITLE_BAR` strip. AppKit puts them back when it lays the title bar
/// out again, so this runs after every resize too.
#[cfg(target_os = "macos")]
fn mac_buttons(window: &Window) {
    use objc2::encode::{Encode, Encoding};
    use objc2::runtime::{AnyObject, Bool};
    use objc2::msg_send;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect { x: f64, y: f64, w: f64, h: f64 }
    unsafe impl Encode for Rect {
        const ENCODING: Encoding = Encoding::Struct(
            "CGRect",
            &[Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]), Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING])],
        );
    }
    let Ok(h) = window.window_handle() else { return };
    let RawWindowHandle::AppKit(h) = h.as_raw() else { return };
    unsafe {
        let view = h.ns_view.as_ptr() as *mut AnyObject;
        let win: *mut AnyObject = msg_send![view, window];
        if win.is_null() {
            return;
        }
        // NSWindowCloseButton, NSWindowMiniaturizeButton, NSWindowZoomButton.
        for kind in 0usize..3 {
            let b: *mut AnyObject = msg_send![win, standardWindowButton: kind];
            if b.is_null() {
                continue;
            }
            let sup: *mut AnyObject = msg_send![b, superview];
            if sup.is_null() {
                continue;
            }
            let sf: Rect = msg_send![sup, frame];
            let flipped: Bool = msg_send![sup, isFlipped];
            let mut f: Rect = msg_send![b, frame];
            let top = (MAC_TITLE_BAR as f64 - f.h) / 2.0;
            f.y = if flipped.as_bool() { top } else { sf.h - top - f.h };
            let _: () = msg_send![b, setFrame: f];
        }
    }
}

impl ApplicationHandler<()> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.renderer.is_some() {
            return;
        }
        let mut attrs = Window::default_attributes().with_title("RustCPN");
        // On iOS the window fills the screen; a size would be taken literally.
        if !cfg!(target_os = "ios") {
            attrs = attrs.with_inner_size(LogicalSize::new(self.args.size.0, self.args.size.1));
        }
        // On a Mac the chart runs up under a see-through title bar, the
        // window buttons floating over it.
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::WindowAttributesExtMacOS;
            attrs = attrs.with_titlebar_transparent(true).with_fullsize_content_view(true).with_title_hidden(true);
            if let Some(m) = self.mobile.as_mut().filter(|_| !self.args.mobile) {
                m.title_bar = MAC_TITLE_BAR;
            }
        }
        let window = Arc::new(el.create_window(attrs).expect("window"));
        #[cfg(target_os = "macos")]
        if !self.args.mobile {
            mac_buttons(&window);
        }
        // On iOS the inner size is the safe area; the surface covers the
        // whole screen and the UI keeps clear of the notch itself.
        let size = if cfg!(target_os = "ios") { window.outer_size() } else { window.inner_size() };
        let r = pollster::block_on(Renderer::new(
            Some(window.clone()),
            (size.width, size.height),
            window.scale_factor() as f32,
            &self.scene,
            self.sprite_src.clone(),
            self.gpu_opts(),
        ))
        .expect("renderer");
        if !self.args.no_ui {
            self.gui = Some(gui::Gui::new(r.device(), r.format(), Some(&window)));
        }
        if self.gps.is_none() && self.mobile.is_some() {
            // Needs the running app (it may ask for permission).
            self.gps = gps::Gps::device();
        }
        self.set_renderer(r);
        let vp = self.logical_viewport();
        self.fit(vp);
        self.set_title();
        self.redraw();
    }

    /// iOS is low on memory: give back the route planner's depth tiles.
    fn memory_warning(&mut self, _el: &ActiveEventLoop) {
        self.tools.release_grid();
    }

    fn user_event(&mut self, _el: &ActiveEventLoop, _: ()) {
        // A block streamed in, or a background route or chart load finished.
        self.receive_blocks();
        self.poll_chart();
        self.redraw();
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        #[cfg(target_os = "ios")]
        if !self.in_scene {
            if let Some(w) = self.renderer.as_ref().and_then(|r| r.window.clone()) {
                self.in_scene = ios::attach_to_scene(&w);
                if self.in_scene {
                    self.chart_dirty = true;
                    self.redraw();
                }
            }
        }
        let now = Instant::now();
        if self.gps.is_some() && self.poll_gps() {
            self.redraw();
        }
        if self.next_repaint.is_some_and(|t| t <= now) {
            self.next_repaint = None;
            self.redraw();
        }
        // A tap that saw no second one, or a finger held still.
        self.gesture.set_locked(self.locked());
        if self.renderer.is_some() {
            let a = self.gesture.poll(self.started.elapsed().as_secs_f64());
            self.gesture(a, self.logical_viewport());
        }
        // A gliding chart gets its next frame from here: on iOS a redraw
        // asked for while drawing is lost.
        let settling = self.mobile.as_ref().is_some_and(|m| m.animating());
        // A GPS warning's "… ago": once a second.
        if self.mobile.as_ref().is_some_and(|m| m.gps_alert()) && self.next_repaint.is_none() {
            self.next_repaint = Some(now + Duration::from_secs(1));
        }
        // A pulsing warning: about 20 frames a second is plenty.
        if self.mobile.as_ref().is_some_and(|m| m.pulsing()) && self.next_repaint.is_none() {
            self.next_repaint = Some(now + Duration::from_millis(50));
        }
        // The chart turning (course up, leg up) or zooming wants frames too.
        let settling = settling || self.rotator.turning() || self.zoom_anim.is_some() || self.zoom_fling.is_some() || self.twist_fling.is_some();
        if self.fling.is_some() || settling {
            self.redraw();
        }
        let soonest = |a: Option<Instant>, b: Instant| Some(a.map_or(b, |a| a.min(b)));
        let mut wake = self.next_repaint;
        if self.fling.is_some() || settling {
            wake = soonest(wake, now + Duration::from_millis(8));
        }
        if let Some(t) = self.gesture.deadline() {
            wake = soonest(wake, self.started + Duration::from_secs_f64(t.max(0.0)));
        }
        if self.gps.is_some() {
            // Look for a new fix twice a second.
            wake = soonest(wake, now + Duration::from_millis(500));
        }
        el.set_control_flow(match wake {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        });
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
        let vp = if self.renderer.is_some() { self.logical_viewport() } else { [1.0, 1.0] };
        let mut changed = false;
        // egui sees every event first; `taken` means it is for the panel.
        let mut taken = false;
        if let (Some(gui), Some(w)) = (self.gui.as_mut(), self.renderer.as_ref().and_then(|r| r.window.clone())) {
            // Scroll and pinch over the chart are not for egui (feeding them
            // starts its smooth-scroll animation and extra frames).
            let chart_only =
                matches!(ev, WindowEvent::MouseWheel { .. } | WindowEvent::PinchGesture { .. } | WindowEvent::RotationGesture { .. })
                    && !self.pointer_over_ui
                    && !gui.ctx.is_using_pointer();
            if let (Some(st), false) = (gui.winit.as_mut(), chart_only) {
                let r = st.on_window_event(&w, &ev);
                taken = r.consumed;
                // egui asks for a repaint on every cursor move (for hover
                // effects). Over the chart that would redraw the whole chart
                // on each mouse move, so only do it over the panel, or once
                // more when the pointer leaves it to clear hover highlights.
                // It also asks for one on every redraw, which would never end.
                let mut repaint = r.repaint && !matches!(ev, WindowEvent::RedrawRequested);
                if let WindowEvent::CursorMoved { position, .. } = &ev {
                    let ppp = gui.ctx.pixels_per_point() as f64;
                    let p = egui::pos2((position.x / ppp) as f32, (position.y / ppp) as f32);
                    let over = gui.ctx.layer_id_at(p).is_some_and(|l| l.order != egui::Order::Background) || gui.ctx.is_using_pointer();
                    repaint &= over || self.pointer_over_ui;
                    self.pointer_over_ui = over;
                }
                if repaint {
                    w.request_redraw();
                }
                if matches!(ev, WindowEvent::Touch(_) | WindowEvent::MouseInput { .. }) {
                    self.input_at = Some(Instant::now());
                }
            }
            if matches!(ev, WindowEvent::PinchGesture { .. } | WindowEvent::RotationGesture { .. }) {
                taken = gui.ctx.is_pointer_over_area();
            }
        }
        // The iPhone keyboard's Return comes as a newline character, which
        // egui drops: tell the phone layout, to stop editing.
        if let (WindowEvent::KeyboardInput { event, .. }, Some(m)) = (&ev, self.mobile.as_mut())
            && event.state == ElementState::Pressed
            && matches!(event.logical_key.as_ref(), Key::Character("\n" | "\r"))
        {
            m.typed_return();
            self.next_repaint = Some(Instant::now());
        }
        match ev {
            WindowEvent::CloseRequested => el.exit(),
            // On iOS: the app went to the background.
            WindowEvent::Occluded(true) if cfg!(target_os = "ios") => self.tools.release_grid(),
            WindowEvent::Resized(s) => {
                if let Some(r) = self.renderer.as_mut() {
                    r.resize(s.width, s.height);
                    #[cfg(target_os = "macos")]
                    if let Some(w) = r.window.as_ref().filter(|_| !self.args.mobile) {
                        mac_buttons(w);
                    }
                }
                self.chart_dirty = true;
                changed = true;
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(r) = self.renderer.as_mut()
                    && let Err(e) = r.set_dpr(&self.scene.labels, scale_factor as f32)
                {
                    eprintln!("text: {e}");
                }
                self.chart_dirty = true;
                changed = true;
            }
            WindowEvent::CursorLeft { .. } if self.in_title => {
                self.in_title = false;
                self.redraw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let dpr = self.dpr();
                let p = [position.x / dpr, position.y / dpr];
                // Into or out of the title bar: its glass fades in or out.
                let in_title = self.mobile.as_ref().is_some_and(|m| m.in_title_bar(p[1]));
                if let Some(d) = self.title_press
                    && (p[0] - d[0]).hypot(p[1] - d[1]) > 3.0
                {
                    self.title_press = None;
                    if let Some(w) = self.renderer.as_ref().and_then(|r| r.window.as_ref()) {
                        let _ = w.drag_window();
                    }
                }
                if in_title != self.in_title {
                    self.in_title = in_title;
                    self.redraw();
                }
                if let Some(d) = self.drag.filter(|_| !self.locked()) {
                    if let Some(m) = self.mobile.as_mut() {
                        m.unfollow();
                    }
                    self.cam.pan([p[0] - d[0], p[1] - d[1]]);
                    self.drag = Some(p);
                    let now = Instant::now();
                    self.pan_samples.push_back((now, p));
                    while self.pan_samples.front().is_some_and(|s| now - s.0 > Duration::from_millis(100)) {
                        self.pan_samples.pop_front();
                    }
                    changed = true;
                }
                self.cursor = p;
            }
            // The strip under the window buttons (see-through title bar on
            // a Mac) moves the window, as a title bar does, once dragged.
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. }
                if !taken && self.touches.is_empty() && self.cursor[1] < self.mobile.as_ref().map_or(0.0, |m| m.title_bar as f64) =>
            {
                self.title_press = Some(self.cursor);
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } if self.title_press.is_some() => {
                self.title_press = None;
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                // Windows may also send mouse events for the first finger;
                // while touching, those are left to the touch code.
                let was_dragging = self.drag.is_some();
                self.drag = (state == ElementState::Pressed && !taken && self.touches.is_empty() && !self.locked()).then_some(self.cursor);
                if self.drag.is_some() {
                    // A press catches a gliding chart, as a finger does.
                    (self.fling, self.zoom_fling) = (None, None);
                    self.pan_samples.clear();
                    self.pan_samples.push_back((Instant::now(), self.cursor));
                    self.redraw();
                } else if was_dragging && state == ElementState::Released {
                    // Let go while moving: the chart glides on.
                    self.start_fling();
                    if self.fling.is_some() {
                        self.redraw();
                    }
                }
                // A click that did not pan opens a saved place or charted
                // object, or closes a sheet, as a tap does.
                match state {
                    ElementState::Pressed => self.click_at = (!taken && self.touches.is_empty()).then_some(self.cursor),
                    ElementState::Released => {
                        if let (Some(c), Some(m)) = (self.click_at.take(), self.mobile.as_mut())
                            && !taken
                            && (c[0] - self.cursor[0]).hypot(c[1] - self.cursor[1]) < 5.0
                        {
                            m.tap(self.cursor);
                            self.redraw();
                        }
                    }
                }
            }
            // A right click stands in for a long press on the phone layout.
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. } if !taken && self.mobile.is_some() => {
                let w = self.cam.screen_to_world(self.cursor, vp);
                self.mobile.as_mut().expect("guarded by the match arm").long_press(w);
                self.redraw();
            }
            // Locked: the chart ignores every touch (the buttons and panels
            // are egui's).
            WindowEvent::Touch(_) if self.locked() => {
                self.touches.clear();
                self.gesture.set_locked(true);
                self.pan_samples.clear();
                self.end_twist();
            }
            WindowEvent::Touch(t) => {
                self.gesture.set_locked(false);
                let now = self.started.elapsed().as_secs_f64();
                let dpr = self.dpr();
                let p = [t.location.x / dpr, t.location.y / dpr];
                let i = self.touches.iter().position(|&(id, _)| id == t.id);
                match (t.phase, i) {
                    (TouchPhase::Started, None) if self.mobile.as_ref().is_some_and(|m| m.hit(p)) => {}
                    (TouchPhase::Started, None) if !taken && self.touches.len() < 2 => {
                        // A touch catches the gliding chart.
                        self.fling = None;
                        self.zoom_fling = None;
                        if self.twist_fling.take().is_some() {
                            self.end_twist();
                        }
                        self.zoom_samples.clear();
                        self.pan_samples.clear();
                        if self.touches.is_empty() {
                            self.pan_samples.push_back((Instant::now(), p));
                        } else {
                            self.twist = orient::Twist::default();
                        }
                        // A touch far from (or late after) a waiting tap
                        // lets that tap through.
                        let a = self.gesture.down(t.id, p, now);
                        self.gesture(a, vp);
                        self.touches.push((t.id, p));
                        self.drag = None;
                        self.cursor = p;
                        changed = true;
                    }
                    (TouchPhase::Moved, Some(i)) => {
                        let old = self.touches[i].1;
                        self.touches[i].1 = p;
                        let a = self.gesture.moved(t.id, p, now);
                        if a != gesture::Action::Pass {
                            // Tap-drag zoom, or a finger that may yet tap.
                            self.pan_samples.clear();
                            self.gesture(Some(a), vp);
                        } else {
                            if old != p {
                                self.zoom_anim = None;
                                // Dragging the chart stops following the ship.
                                if let (Some(m), 1) = (self.mobile.as_mut(), self.touches.len()) {
                                    m.unfollow();
                                }
                            }
                            self.touch_moved(i, old, vp);
                            if self.touches.len() == 1 {
                                let now = Instant::now();
                                self.pan_samples.push_back((now, p));
                                while self.pan_samples.front().is_some_and(|s| now - s.0 > Duration::from_millis(100)) {
                                    self.pan_samples.pop_front();
                                }
                            } else {
                                // No glide after a pinch.
                                self.pan_samples.clear();
                            }
                        }
                        changed = true;
                    }
                    (TouchPhase::Ended | TouchPhase::Cancelled, i) => {
                        // Also for a finger a long press took off the chart.
                        let a = self.gesture.up(t.id, now, t.phase == TouchPhase::Cancelled);
                        if let Some(i) = i {
                            self.touches.remove(i);
                            self.end_twist();
                            if self.touches.is_empty() && t.phase == TouchPhase::Ended {
                                self.start_fling();
                                self.start_zoom_fling();
                                changed |= self.fling.is_some() || self.zoom_fling.is_some();
                            }
                        }
                        changed |= a.is_some();
                        self.gesture(a, vp);
                    }
                    _ => {}
                }
            }
            _ if taken => {}
            WindowEvent::MouseWheel { .. } | WindowEvent::PinchGesture { .. } | WindowEvent::RotationGesture { .. } if self.locked() => {}
            WindowEvent::ModifiersChanged(m) => self.zoom_key = m.state().super_key() || m.state().control_key(),
            // A trackpad's two-finger scroll (or a Magic Mouse's) pans, with
            // the system's own momentum after the fingers lift; a wheel's
            // clicks, or a scroll with Cmd or Ctrl held, zoom.
            WindowEvent::MouseWheel { delta: MouseScrollDelta::PixelDelta(PhysicalPosition { x, y }), .. } if !self.zoom_key => {
                if let Some(m) = self.mobile.as_mut() {
                    m.unfollow();
                }
                let dpr = self.dpr();
                self.cam.pan([x / dpr, y / dpr]);
                changed = true;
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let f = match delta {
                    MouseScrollDelta::LineDelta(_, y) => 1.25f64.powf(y as f64),
                    MouseScrollDelta::PixelDelta(PhysicalPosition { y, .. }) => (y * 0.004).exp(),
                };
                self.cam.zoom_at(f, self.cursor, vp);
                changed = true;
            }
            // A trackpad pinch zooms about the pointer, and glides on after
            // the fingers lift as a tap-drag zoom does.
            WindowEvent::PinchGesture { delta, phase, .. } => {
                if phase == TouchPhase::Started {
                    (self.zoom_fling, self.zoom_anim, self.fling) = (None, None, None);
                    self.zoom_samples.clear();
                }
                self.cam.zoom_at(1.0 + delta, self.cursor, vp);
                let now = Instant::now();
                self.zoom_anchor_at = self.cursor;
                self.zoom_samples.push_back((now, self.cam.zoom()));
                while self.zoom_samples.front().is_some_and(|s| now - s.0 > Duration::from_millis(100)) {
                    self.zoom_samples.pop_front();
                }
                if phase == TouchPhase::Ended {
                    self.start_zoom_fling();
                }
                changed = true;
            }
            // Trackpad rotation (macOS; positive is anticlockwise, which
            // raises the bearing at the top).
            // It glides on after the fingers lift, then settles (onto north
            // if let go near it).
            WindowEvent::RotationGesture { delta, phase, .. } => {
                if phase == TouchPhase::Started {
                    self.twist = orient::Twist::default();
                    self.twist_fling = None;
                    self.twist_samples.clear();
                }
                self.twist(delta as f64, self.cursor, vp);
                let now = Instant::now();
                let total = self.twist_samples.back().map_or(0.0, |s| s.1) + delta as f64;
                self.twist_samples.push_back((now, total));
                while self.twist_samples.front().is_some_and(|s| now - s.0 > Duration::from_millis(100)) {
                    self.twist_samples.pop_front();
                }
                match phase {
                    TouchPhase::Ended if self.twist.on => self.start_twist_fling(),
                    TouchPhase::Ended | TouchPhase::Cancelled => self.end_twist(),
                    _ => {}
                }
                changed = true;
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let step = 100.0;
                let mid = [vp[0] / 2.0, vp[1] / 2.0];
                match event.logical_key.as_ref() {
                    // Along the screen, also with the chart turned.
                    Key::Named(NamedKey::ArrowLeft) => self.cam.pan([step, 0.0]),
                    Key::Named(NamedKey::ArrowRight) => self.cam.pan([-step, 0.0]),
                    Key::Named(NamedKey::ArrowUp) => self.cam.pan([0.0, step]),
                    Key::Named(NamedKey::ArrowDown) => self.cam.pan([0.0, -step]),
                    Key::Character("+") | Key::Character("=") => self.zoom_by(1.0, mid),
                    Key::Character("-") => self.zoom_by(-1.0, mid),
                    Key::Character("n") | Key::Character("N") => self.night = !self.night,
                    Key::Character("c") | Key::Character("C") => {
                        self.tools.next_chart();
                        if let Some(i) = self.tools.chart_request.take() {
                            self.switch_chart(i);
                        }
                    }
                    Key::Character("r") | Key::Character("R") => {
                        self.args.center = None;
                        self.args.zoom = None;
                        self.fit(vp);
                    }
                    _ => {}
                }
                changed = true;
            }
            WindowEvent::RedrawRequested => {
                self.glide();
                self.zoom_glide();
                self.twist_glide();
                // The + / − buttons: the same eased zoom as a double tap.
                let levels = std::mem::take(&mut self.tools.zoom_now);
                if levels != 0.0 {
                    let vp = self.logical_viewport();
                    self.zoom_by(levels, [vp[0] / 2.0, vp[1] / 2.0]);
                }
                self.animate_zoom();
                let t = Instant::now();
                self.run_ui(None);
                self.ui_ms = t.elapsed().as_secs_f64() * 1000.0;
                // Another folder, chart or style picked in the panel.
                if std::mem::take(&mut self.tools.folders_changed) {
                    self.rescan();
                }
                if let Some(i) = self.tools.chart_request.take() {
                    self.switch_chart(i);
                }
                if let Some(st) = self.tools.style_request.take() {
                    self.reload(self.chart, st);
                }
                if let Err(e) = self.draw(None) {
                    eprintln!("render: {e}");
                }
                if let Some(n) = self.args.bench {
                    let rt = self.renderer().timings;
                    // The encode time includes the overlay; split it out.
                    self.bench.push([self.ui_ms, self.prep_ms, rt[0], rt[1] - self.overlay_ms, self.overlay_ms, rt[2]]);
                    if self.bench.len() >= n + 30 {
                        print_bench(&self.bench[30..], self.gui.is_some());
                        let r = self.renderer();
                        println!(
                            "  chart drawn into cache {} times in {} frames, MSAA {}x on {}",
                            self.chart_draws,
                            self.bench.len(),
                            r.msaa(),
                            r.adapter_name()
                        );
                        el.exit();
                    } else {
                        // Pan a few pixels per frame, as when dragging.
                        self.cam.pan([-3.0, 0.0]);
                        self.redraw();
                    }
                }
            }
            _ => {}
        }
        if changed {
            self.redraw();
        }
    }
}

fn print_bench(s: &[[f64; 6]], ui: bool) {
    let names = ["ui", "chart prep", "acquire (wait)", "chart encode", "ui paint", "submit+present"];
    println!("{} frames, UI {}:", s.len(), if ui { "on" } else { "off" });
    let stat = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        (v[v.len() / 2], v[v.len() * 9 / 10], v.iter().sum::<f64>() / v.len() as f64)
    };
    for (i, n) in names.iter().enumerate() {
        let (med, p90, mean) = stat(&mut s.iter().map(|r| r[i]).collect());
        println!("  {n:<16} median {med:6.3}  p90 {p90:6.3}  mean {mean:6.3} ms");
    }
    let (med, p90, mean) = stat(&mut s.iter().map(|r| r.iter().sum()).collect());
    println!("  {:<16} median {med:6.3}  p90 {p90:6.3}  mean {mean:6.3} ms", "total");
    let (med, p90, mean) = stat(&mut s.iter().map(|r| r.iter().sum::<f64>() - r[2]).collect());
    println!("  {:<16} median {med:6.3}  p90 {p90:6.3}  mean {mean:6.3} ms", "total excl. wait");
}

/// Load a Mapbox GL style's icon rules and the sprite index they use.
fn load_icons(style: &Path, sprites: Option<&Path>, chart: &Path) -> anyhow::Result<(scene::Icons, PathBuf)> {
    let dir = match sprites {
        Some(d) => d.to_path_buf(),
        // Beside the style first (its folder, or the project it is in),
        // then the usual places.
        None => style
            .parent()
            .into_iter()
            .flat_map(|d| [d.join("sprites"), d.join("symbols/sprites"), d.join("../symbols/sprites")])
            .chain(data_roots(chart).iter().map(|r| r.join("symbols/sprites")))
            .find(|p| p.exists())
            .ok_or_else(|| anyhow::anyhow!("no symbols/sprites folder found"))?,
    };
    let ic = scene::Icons { style: mbstyle::IconStyle::load(style)?, sprites: sprites::SpriteIndex::load(&dir)? };
    eprintln!(
        "icons: {} style layers from {}, {} sprites from {}",
        ic.style.layer_count(mbstyle::Kind::Icon)
            + ic.style.layer_count(mbstyle::Kind::LinePattern)
            + ic.style.layer_count(mbstyle::Kind::FillPattern),
        style.display(),
        ic.sprites.icons.len(),
        dir.display()
    );
    Ok((ic, dir))
}

fn main() {
    #[cfg(windows)]
    attach_console();
    if let Err(e) = run() {
        eprintln!("Error: {e:#}");
        // Started from Explorer, there is no console to read that in.
        #[cfg(all(windows, not(debug_assertions)))]
        rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("RustCPN").set_description(format!("{e:#}")).show();
        std::process::exit(1);
    }
}

/// A Windows release build has no console of its own. Started from a
/// terminal, print to that one (`fetch`, `--screenshot`, `--help`, errors).
#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // Fails harmlessly when started from Explorer, or when there already is
    // a console (debug builds).
    // SAFETY: AttachConsole takes a process id by value and touches no
    // memory of ours; failure is reported by its return value, ignored here.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// No charts were found: say so and ask for the folder they are in.
/// `tried` is a folder just picked that had none. None if the user gave up.
fn ask_charts_folder(tried: Option<&Path>) -> Option<PathBuf> {
    #[cfg(target_os = "ios")]
    {
        let _ = tried;
        return None;
    }
    #[cfg(not(target_os = "ios"))]
    {
        let what = "Choose the folder with your charts: .mbtiles files or tile folders. You can change it later under Settings.";
        let msg = match tried {
            Some(d) => format!("There are no charts in {}.\n\n{what}", d.display()),
            None => format!("No charts found.\n\n{what}"),
        };
        let r = rfd::MessageDialog::new().set_title("RustCPN").set_description(msg).set_buttons(rfd::MessageButtons::OkCancel).show();
        if r != rfd::MessageDialogResult::Ok {
            return None;
        }
        rfd::FileDialog::new().set_title("Charts folder").pick_folder()
    }
}

/// The charts found and the one to open (with the folders from the
/// settings), from the command line, the settings, or a folder asked for.
struct Charts {
    charts: Vec<PathBuf>,
    chart: usize,
    path: PathBuf,
    charts_dir: Option<PathBuf>,
    styles_dir: Option<PathBuf>,
}

/// Finds the charts and picks the one to open. None: no folder chosen.
fn choose_chart(args: &Args) -> anyhow::Result<Option<Charts>> {
    // Folders from the settings (not for headless runs, whose output should
    // not depend on what was saved). With no charts, ask in the window.
    let (mut charts_dir, styles_dir) = if args.screenshot.is_none() { persist::saved_folders() } else { (None, None) };
    let mut charts = find_charts(args.dir.as_deref(), charts_dir.as_deref());
    let mut tried = None;
    while charts.is_empty() && args.screenshot.is_none() {
        let Some(d) = ask_charts_folder(tried.as_deref()) else { return Ok(None) };
        charts = find_charts(args.dir.as_deref(), Some(&d));
        charts_dir = Some(d.clone());
        tried = Some(d);
    }
    // The path given, else the chart used last, else the first one found.
    let first = args.dir.clone().or_else(|| if args.screenshot.is_none() { remembered_chart() } else { None });
    let chart = match first {
        Some(p) => charts.iter().position(|c| canon(c) == canon(&p)).unwrap_or(0),
        None => 0,
    };
    let Some(path) = charts.get(chart).cloned() else {
        anyhow::bail!("no charts in data/: pass a tile directory ({{z}}/{{x}}/{{y}}.mvt) or an .mbtiles file");
    };
    Ok(Some(Charts { charts, chart, path, charts_dir, styles_dir }))
}

/// The style to start with and its portrayal: --portrayal, else the one
/// used last, else the chart's own, falling back when one fails to load.
fn choose_style(
    args: &Args,
    pcfg: &PortrayalCfg,
    style_list: &[StyleOpt],
    path: &Path,
) -> anyhow::Result<(usize, scene::Portrayal, render::SpriteSource)> {
    // --portrayal, else the style used last (in the window), else the
    // chart's own Mapbox GL style. S-101 is opt-in: its rules take a while to load.
    // --style alone means that Mapbox GL style.
    let asked = args.portrayal.clone().or_else(|| args.style.as_ref().map(|_| "mapbox".into()));
    let want = asked.clone().or_else(|| if args.screenshot.is_none() { remembered_style() } else { None });
    let want = want.unwrap_or_else(|| "mapbox".into());
    let auto = style_list.iter().position(|o| matches!(o, StyleOpt::Auto)).unwrap_or(0);
    let find_style = |k: &str| style_list.iter().position(|o| o.key() == k || o.label() == k);
    let mut style = match find_style(&want) {
        Some(i) => i,
        None if asked.is_some() => anyhow::bail!("--portrayal: no style named {want}"),
        None => auto,
    };
    // Fall back S-101 → the chart's Mapbox GL style → Basic.
    let (portrayal, sprite_src) = loop {
        match portrayal_for(pcfg, &style_list[style], path) {
            Ok(p) => break p,
            Err(e) => {
                let next = match style_list[style] {
                    #[cfg(feature = "s101")]
                    StyleOpt::S101 => auto,
                    StyleOpt::Basic => anyhow::bail!("{e:#}"),
                    _ => style_list.len() - 1,
                };
                eprintln!("{} unavailable ({e:#}); using {}", style_list[style].label(), style_list[next].label());
                style = next;
            }
        }
    };
    Ok((style, portrayal, sprite_src))
}

/// The routing and panel options from the command line.
fn apply_tool_args(tools: &mut state::Tools, args: &Args) -> anyhow::Result<()> {
    if args.shortest {
        tools.set_shore(0.0);
        tools.set_fairway_pref(0.0);
        tools.set_pref_depth(0.0);
    }
    if let Some(m) = args.shore {
        tools.set_shore(m);
    }
    if let Some(m) = args.min_depth {
        tools.set_min_depth(m);
    }
    if let Some(m) = args.narrow_width {
        tools.set_narrow_width(m);
    }
    if let Some(m) = args.lock_wait {
        tools.set_lock_wait(m);
    }
    if let Some(p) = args.fairway_pref {
        tools.set_fairway_pref(p);
    }
    if let Some(p) = args.smoothing {
        tools.set_smoothing(p);
    }
    if let Some(m) = args.pref_depth {
        tools.set_pref_depth(m);
    }
    Ok(())
}

/// RUSTCPN_DEBUG_IDENTIFY=LON,LAT: prints the chart objects at a point.
fn print_identify(scene: &Scene) -> anyhow::Result<()> {
    if let Some((lo, la)) = debug::debug().identify.as_deref().and_then(|v| v.split_once(',')) {
        let w = lonlat_to_world(scene, lo.parse()?, la.parse()?);
        for i in identify::describe_hits(&scene.source.features_at(w, 120.0), None) {
            eprintln!("{}{} | {}", i.title, i.name.map(|n| format!(" \"{n}\"")).unwrap_or_default(), i.lines.join(" | "));
        }
    }
    Ok(())
}

impl App {
    /// A headless run: draws one frame (after any chart switch asked for)
    /// into a PNG.
    fn screenshot(&mut self, out: &Path) -> anyhow::Result<()> {
        let d = self.args.dpr.unwrap_or(1.0);
        let phys = ((self.args.size.0 as f64 * d) as u32, (self.args.size.1 as f64 * d) as u32);
        let r = pollster::block_on(Renderer::new(None, phys, d as f32, &self.scene, self.sprite_src.clone(), self.gpu_opts()))?;
        if !self.args.no_ui {
            self.gui = Some(gui::Gui::new(r.device(), r.format(), None));
            self.tools.no_persist();
        }
        self.set_renderer(r);
        self.start_streaming();
        let vp = self.logical_viewport();
        self.fit(vp);
        if let Some((a, b)) = self.pending_route.take() {
            self.tools.set_route(a, b);
            if let Some(t) = self.tools.route_summary() {
                eprintln!("{t}");
            }
        }
        if self.args.switch_to.is_some() || self.args.switch_style.is_some() {
            let chart = match &self.args.switch_to {
                Some(n) => self
                    .charts
                    .iter()
                    .position(|p| chart_name(p) == *n)
                    .ok_or_else(|| anyhow::anyhow!("--switch-to: no chart named {n}"))?,
                None => self.chart,
            };
            let style = match &self.args.switch_style {
                Some(n) => self
                    .styles
                    .iter()
                    .position(|o| o.key() == *n || o.label() == *n)
                    .ok_or_else(|| anyhow::anyhow!("--switch-style: no style named {n}"))?,
                None => self.style,
            };
            self.reload(chart, style);
            while self.loading.is_some() {
                std::thread::sleep(Duration::from_millis(20));
                self.poll_chart();
            }
            if let Some(e) = &self.tools.chart_error {
                anyhow::bail!("{e}");
            }
            eprintln!("switched to {} · {}", chart_name(&self.charts[self.chart]), self.styles[self.style].label());
            if let Some(t) = self.tools.route_summary() {
                eprintln!("after switch: {t}");
            }
        }
        let t = Instant::now();
        // egui lays windows out over a couple of frames and fades them in;
        // run enough simulated frames for both to settle.
        for i in 0..30 {
            let mut raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(vp[0] as f32, vp[1] as f32))),
                time: Some(i as f64 / 30.0),
                predicted_dt: 1.0 / 30.0,
                ..Default::default()
            };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(d as f32);
            self.run_ui(Some(raw));
        }
        self.load_view_now();
        self.draw(Some(out))?;
        eprintln!(
            "wrote {} ({:.1} ms) at z{:.1}: tiles z{}, {} blocks drawn",
            out.display(),
            t.elapsed().as_secs_f64() * 1000.0,
            self.cam.zoom(),
            self.stats.0,
            self.stats.1
        );
        Ok(())
    }
}

fn run() -> anyhow::Result<()> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().is_some_and(|a| a == "fetch") {
        return osm::run_cli(&argv[1..]);
    }
    let args = parse_args()?;
    let Some(Charts { charts, chart, path, charts_dir, styles_dir }) = choose_chart(&args)? else { return Ok(()) };
    let pcfg = PortrayalCfg {
        #[cfg(feature = "s101")]
        s101_dir: args.s101.clone(),
        #[cfg(feature = "s101")]
        safety_contour: args.min_depth.unwrap_or(3.0),
        style: args.style.clone(),
        sprites: args.sprites.clone(),
        styles_dir: styles_dir.clone(),
        #[cfg(feature = "s101")]
        s101: Default::default(),
    };
    let style_list = style_opts(&pcfg, &path);
    let (style, portrayal, sprite_src) = choose_style(&args, &pcfg, &style_list, &path)?;
    let Loaded { scene, index, depth } = load_chart(&path, &portrayal)?;
    // Saved settings apply in the window, not to headless screenshots.
    let mut tools = state::Tools::new(index, depth, scene.proj(), args.screenshot.is_none());
    tools.debug_grid = args.grid;
    tools.charts_dir = charts_dir;
    tools.styles_dir = styles_dir;
    tools.charts = charts.iter().map(|p| chart_name(p)).collect();
    tools.chart_sel = chart;
    tools.styles = style_list.iter().map(StyleOpt::label).collect();
    tools.style_sel = style;
    apply_tool_args(&mut tools, &args)?;
    print_identify(&scene)?;
    let data_zoom = scene.zoom;
    let lod = Lod::new(&scene, lod::level_order(&scene, data_zoom as f64));
    let portrayal = Arc::new(portrayal);
    let symbols = identify::Symbols::new(portrayal.clone(), sprite_src.dir());
    let mut app = App {
        night: args.night || tools.saved_night().unwrap_or(false),
        args,
        scene,
        cam: Camera { center: [0.0, 0.0], scale: 1.0, rot: 0.0, data_zoom },
        renderer: None,
        cursor: [0.0, 0.0],
        drag: None,
        click_at: None,
        zoom_key: false,
        in_title: false,
        title_press: None,
        touches: Vec::new(),
        pan_samples: Default::default(),
        fling: None,
        gesture: gesture::Recognizer::default(),
        zoom_anim: None,
        zoom_samples: Default::default(),
        zoom_anchor_at: [0.0; 2],
        zoom_fling: None,
        twist_samples: Default::default(),
        twist_fling: None,
        input_at: None,
        chart_dirty: true,
        cache: None,
        chart_draws: 0,
        applied_msaa: 0,
        ui_ms: 0.0,
        pointer_over_ui: false,
        ui_frames: 0,
        bench: Vec::new(),
        overlay_ms: 0.0,
        prep_ms: 0.0,
        lod,
        sprite_src,
        stats: (0, 0),
        tools,
        gui: None,
        next_repaint: None,
        pending_route: None,
        charts,
        chart,
        symbols,
        portrayal,
        loading: None,
        styles: style_list,
        style,
        pcfg,
        scanned: None,
        mobile: None,
        gps: None,
        fix: None,
        rotator: orient::Rotator::default(),
        twist: orient::Twist::default(),
        turned: false,
        following: false,
        started: Instant::now(),
        streamer: None,
        #[cfg(target_os = "ios")]
        in_scene: false,
    };
    // One layout for phone, tablet and desktop (mobile.rs).
    let mut m = mobile::Mobile::new();
    m.preview = app.args.mobile && !cfg!(target_os = "ios");
    app.mobile = Some(m);
    if let Some(m) = app.args.orientation {
        app.tools.orient = m;
    }
    // Screenshots show the rotation it settles on, without the turn.
    app.rotator.snap = app.args.screenshot.is_some();
    if let Some([lon, lat, kn, deg]) = app.args.sim_gps {
        app.gps = Some(gps::Gps::sim(lon, lat, kn, deg));
        app.fix = app.gps.as_ref().and_then(gps::Gps::latest);
    }
    if let Some((a, b)) = app.args.route {
        let m = |(lon, lat): (f64, f64)| state::Marker { name: geo::fmt_pos(lat, lon), world: lonlat_to_world(&app.scene, lon, lat) };
        let (ma, mb) = (m(a), m(b));
        if app.args.screenshot.is_some() {
            app.tools.sync = true;
        }
        app.pending_route = Some((ma, mb));
    }

    if let (Some(ais::Source::Recording(f)), true) = (&app.args.ais, app.args.screenshot.is_some()) {
        app.tools.ais.load(f)?;
    }
    if let Some(out) = app.args.screenshot.clone() {
        return app.screenshot(&out);
    }

    #[cfg(target_os = "ios")]
    ios::register_scene_delegate();
    let el = EventLoop::<()>::with_user_event().build()?;
    el.set_control_flow(ControlFlow::Wait);
    let proxy = el.create_proxy();
    app.tools.waker = Some(Arc::new(move || {
        let _ = proxy.send_event(());
    }));
    if let Some(source) = app.args.ais.clone() {
        app.tools.start_ais(source);
    }
    if let Some((a, b)) = app.pending_route.take() {
        app.tools.set_route(a, b);
    }
    app.start_streaming();
    remember_chart(&app.charts[app.chart]);
    remember_style(&app.styles[app.style].key());
    el.run_app(&mut app)?;
    Ok(())
}

#[cfg(test)]
mod camera_tests {
    use super::*;

    fn cam(rot: f64) -> Camera {
        Camera { center: [1000.0, -2000.0], scale: 0.37, rot, data_zoom: 14 }
    }

    #[test]
    fn screen_world_round_trip_when_turned() {
        let vp = [402.0, 874.0];
        for rot in [0.0, 17.0, 90.0, 233.5, 359.0] {
            let c = cam(rot);
            for p in [[0.0, 0.0], [201.0, 437.0], [400.0, 13.0], [-50.0, 900.0]] {
                let q = c.world_to_screen(c.screen_to_world(p, vp), vp);
                assert!((q[0] - p[0]).abs() < 1e-9 && (q[1] - p[1]).abs() < 1e-9, "{rot}: {p:?} -> {q:?}");
            }
        }
    }

    #[test]
    fn course_points_up_when_turned_to_it() {
        let vp = [400.0, 800.0];
        // Course 60°: a point ahead of the centre (world y grows southwards)
        // is straight above it on screen.
        let c = cam(60.0);
        let a = 60f64.to_radians();
        let ahead = [c.center[0] + a.sin() * 100.0, c.center[1] - a.cos() * 100.0];
        let s = c.world_to_screen(ahead, vp);
        assert!((s[0] - 200.0).abs() < 1e-9 && s[1] < 400.0, "{s:?}");
        // North is up and to the left.
        let n = c.world_to_screen([c.center[0], c.center[1] - 100.0], vp);
        assert!(n[0] < 200.0 && n[1] < 400.0);
    }

    #[test]
    fn pan_follows_the_finger_and_the_view_rect_covers_the_screen() {
        let vp = [402.0, 874.0];
        let mut c = cam(130.0);
        let w = c.screen_to_world([100.0, 100.0], vp);
        c.pan([30.0, -45.0]);
        let s = c.world_to_screen(w, vp);
        assert!((s[0] - 130.0).abs() < 1e-9 && (s[1] - 55.0).abs() < 1e-9, "{s:?}");
        let r = c.view_rect(vp, 0.0);
        for p in [[0.0, 0.0], [vp[0], 0.0], [0.0, vp[1]], vp] {
            let q = c.screen_to_world(p, vp);
            assert!(q[0] >= r[0] - 1e-9 && q[0] <= r[2] + 1e-9 && q[1] >= r[1] - 1e-9 && q[1] <= r[3] + 1e-9);
        }
        // Zooming keeps the anchor in place when turned.
        let w = c.screen_to_world([50.0, 700.0], vp);
        c.zoom_at(2.0, [50.0, 700.0], vp);
        let s = c.world_to_screen(w, vp);
        assert!((s[0] - 50.0).abs() < 1e-6 && (s[1] - 700.0).abs() < 1e-6);
    }
}
