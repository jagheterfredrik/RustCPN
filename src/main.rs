//! RustCPN — a GPU nautical chart viewer that draws S-57 chart data packed as
//! Mapbox Vector Tiles directly, without converting them to S-57 cells first.
//!
//!   rustcpn [TILE_DIR | TILES.mbtiles] [--night] [--center LON,LAT] [--zoom Z]
//!             [--screenshot OUT.png] [--size WxH] [--dpr N] [--no-ui]
//!             [--portrayal s101|mapbox|basic] [--s101 DIR] [--style STYLE.json] [--sprites SPRITE_DIR]
//!             [--search TEXT] [--tab route|saved] [--panel-width PX] [--settings chart|routing|display] [--route LON,LAT:LON,LAT]
//!             [--min-depth M] [--lock-wait MIN]
//!             [--pref-depth M] [--fairway-pref PCT] [--smoothing PCT]
//!             [--shore M] [--shortest] [--narrow-width M] [--grid]
//!             [--bench FRAMES] [--msaa 1|2|4|8] [--switch-to CHART] [--switch-style STYLE]
//!             [--mobile] [--sim-gps LON,LAT,KNOTS,COURSE]
//!
//! Drag (mouse or one finger) to pan, scroll/pinch (trackpad or two fingers) to zoom, right-click for route/save menu,
//! / to search, N day/night, C next chart, R reset view, +/- zoom, arrows pan, Esc closes the menu.
//!
//! Without a path it opens the chart used last, else the first one in the
//! Charts folder (Settings; by default `data/` in the current folder or next
//! to the program, and if there is none it asks for one). The chart, style
//! and folders can be changed in the panel; the choices are remembered.

// A release build on Windows is a GUI program: no console window opens when
// it is started from Explorer. See `attach_console` for terminals.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod geo;
mod gps;
#[cfg(target_os = "ios")]
mod ios;
mod mobile;
mod lod;
mod mesh;
mod mbstyle;
mod mvt;
mod osm;
mod render;
mod route;
mod scene;
mod styles;
mod search;
mod stream;
mod tiles;
#[cfg(feature = "s101")]
mod s101;
mod sprites;
mod style;
mod text;
mod ui;

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use lod::{FramePlan, Lod};
use render::{ChartFrame, Globals, GpuOptions, Renderer, OVERSCAN};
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
    search: Option<String>,
    tab: Option<String>,
    panel_width: Option<f32>,
    settings: Option<String>,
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
    /// The phone layout (always on iOS).
    mobile: bool,
    /// A simulated own position: start, speed (kn) and course.
    sim_gps: Option<[f64; 4]>,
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
        search: None,
        tab: None,
        panel_width: None,
        settings: None,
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
    };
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
            "--bench" => a.bench = Some(val()?.parse()?),
            "--msaa" => a.msaa = Some(val()?.parse()?),
            "--shortest" => a.shortest = true,
            "--narrow-width" => a.narrow_width = Some(val()?.parse()?),
            "--shore" => a.shore = Some(val()?.parse()?),
            "--search" => a.search = Some(val()?),
            "--tab" => a.tab = Some(val()?),
            "--panel-width" => a.panel_width = Some(val()?.parse()?),
            "--settings" => a.settings = Some(val()?),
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
                println!("{}", include_str!("main.rs").lines().take(18).map(|l| l.trim_start_matches("//!")).collect::<Vec<_>>().join("\n"));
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
    if let Some(p) = extra {
        if seen.insert(canon(p)) {
            out.insert(0, p.to_path_buf());
        }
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
    ui::config_file("RUSTCPN_LAST_CHART", "last_chart.txt")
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
    ui::config_file("RUSTCPN_LAST_STYLE", "last_style.txt")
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
            let mut cache = cfg.s101.lock().unwrap();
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

/// Pan/zoom state. `center` is in world units (f64 so deep zoom stays exact).
struct Camera {
    center: [f64; 2],
    scale: f64, // logical px per world unit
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
    fn screen_to_world(&self, p: [f64; 2], vp: [f64; 2]) -> [f64; 2] {
        [
            self.center[0] + (p[0] - vp[0] / 2.0) / self.scale,
            self.center[1] + (p[1] - vp[1] / 2.0) / self.scale,
        ]
    }
    /// Zoom by `factor` keeping the world point under `anchor` fixed.
    fn zoom_at(&mut self, factor: f64, anchor: [f64; 2], vp: [f64; 2]) {
        let before = self.screen_to_world(anchor, vp);
        let z = (self.zoom() + factor.log2()).clamp(7.0, 22.0);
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
    night: bool,
}

/// Speed kept per millisecond by a chart gliding after a pan. UIKit's
/// `UIScrollView.DecelerationRate` is 0.998 (`.normal`, lists) or 0.99
/// (`.fast`, paging); a chart wants something in between. A flick at v px/s
/// glides v / 1000 × r / (1 − r) px: 0.995 makes that about v / 5.
const DECELERATION: f64 = 0.995;

/// How long a finger must rest to count as a long press (UIKit uses 0.5 s).
const LONG_PRESS: Duration = Duration::from_millis(450);

fn lonlat_to_world(scene: &Scene, lon: f64, lat: f64) -> [f64; 2] {
    let n = (1u64 << scene.zoom) as f64;
    let x = (lon + 180.0) / 360.0 * n;
    let lr = lat.to_radians();
    let y = (1.0 - (lr.tan() + 1.0 / lr.cos()).ln() / std::f64::consts::PI) / 2.0 * n;
    [(x - scene.origin.0 as f64) * TILE, (y - scene.origin.1 as f64) * TILE]
}

struct App {
    args: Args,
    scene: Scene,
    cam: Camera,
    night: bool,
    renderer: Option<Renderer>,
    cursor: [f64; 2],
    drag: Option<[f64; 2]>,
    /// Fingers on the chart (touch screens): id and last logical position.
    /// One finger pans, two pinch-zoom; a third is ignored.
    touches: Vec<(u64, [f64; 2])>,
    /// Recent one-finger positions (time, logical px), to measure the
    /// speed of a pan when the finger lifts; cleared by a pinch.
    pan_samples: std::collections::VecDeque<(Instant, [f64; 2])>,
    /// The chart still gliding after a pan: velocity (logical px/s) and the
    /// time it was last moved.
    fling: Option<([f64; 2], Instant)>,
    /// A finger held still on the chart: since when and where (a long press
    /// drops a pin on the phone layout).
    press: Option<(Instant, [f64; 2])>,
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
    tools: ui::Tools,
    gui: Option<ui::Gui>,
    /// When egui next wants a frame (cursor blink, animations).
    next_repaint: Option<Instant>,
    /// --route, applied once the UI exists.
    pending_route: Option<(ui::Marker, ui::Marker)>,
    /// Charts to pick from and the one shown.
    charts: Vec<PathBuf>,
    chart: usize,
    portrayal: Arc<scene::Portrayal>,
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
        let r = self.renderer.as_ref().unwrap();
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
            self.cam.center[0] -= (new[0] - old[0]) / self.cam.scale;
            self.cam.center[1] -= (new[1] - old[1]) / self.cam.scale;
            return;
        };
        let mid = |a: [f64; 2]| [(a[0] + other[0]) / 2.0, (a[1] + other[1]) / 2.0];
        let dist = |a: [f64; 2]| ((a[0] - other[0]).powi(2) + (a[1] - other[1]).powi(2)).sqrt();
        let (m0, m1) = (mid(old), mid(new));
        self.cam.center[0] -= (m1[0] - m0[0]) / self.cam.scale;
        self.cam.center[1] -= (m1[1] - m0[1]) / self.cam.scale;
        let (d0, d1) = (dist(old), dist(new));
        if d0 > 1.0 && d1 > 1.0 {
            self.cam.zoom_at(d1 / d0, m1, vp);
        }
        self.cursor = m1;
    }

    fn dpr(&self) -> f64 {
        if let Some(d) = self.args.dpr {
            return d;
        }
        self.renderer
            .as_ref()
            .and_then(|r| r.window.as_ref())
            .map(|w| w.scale_factor())
            .unwrap_or(1.0)
    }

    fn globals(&self) -> (Globals, [f32; 4]) {
        let r = self.renderer.as_ref().unwrap();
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
        let s = self.renderer.as_ref().unwrap().cache_size();
        let dpr = self.dpr();
        [s[0] as f64 / dpr, s[1] as f64 / dpr]
    }

    /// Offset in physical px at which the cache can show the current view,
    /// or None if it has to be drawn again.
    fn cache_offset(&self) -> Option<[i32; 2]> {
        let k = self.cache?;
        let scale = self.cam.scale * self.dpr();
        if self.chart_dirty || k.scale != scale || k.night != self.night {
            return None;
        }
        let d = [
            ((self.cam.center[0] - k.center[0]) * scale).round(),
            ((self.cam.center[1] - k.center[1]) * scale).round(),
        ];
        let m = OVERSCAN as f64;
        (d[0].abs() <= m && d[1].abs() <= m).then_some([d[0] as i32, d[1] as i32])
    }

    fn plan(&mut self) -> FramePlan {
        let vp = self.cache_viewport();
        // Pad by a margin so wide lines/symbols at block edges aren't cut.
        let pad = 40.0;
        let a = self.cam.screen_to_world([-pad, -pad], vp);
        let b = self.cam.screen_to_world([vp[0] + pad, vp[1] + pad], vp);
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
        let (c, s) = (self.cam.center, self.cam.scale);
        let zoom = self.cam.zoom() as f32;
        let project = move |p: [f32; 2]| {
            [
                ((p[0] as f64 - c[0]) * s + vp[0] / 2.0) as f32,
                ((p[1] as f64 - c[1]) * s + vp[1] / 2.0) as f32,
            ]
        };
        let (lod, scene) = (&self.lod, &self.scene);
        self.renderer.as_mut().unwrap().update_labels(
            project,
            [vp[0] as f32, vp[1] as f32],
            zoom,
            |level, pos| lod.label_shown(scene, level, pos),
        );
    }

    /// Runs one egui frame (building the panel and overlay) and keeps its
    /// output for painting. Headless runs pass the raw input themselves.
    fn run_ui(&mut self, raw: Option<egui::RawInput>) {
        let Some(gui) = self.gui.as_mut() else { return };
        let window = self.renderer.as_ref().and_then(|r| r.window.clone());
        let raw = match (raw, gui.winit.as_mut(), window.as_ref()) {
            (Some(r), _, _) => r,
            (None, Some(st), Some(w)) => st.take_egui_input(w),
            _ => return,
        };
        let r = self.renderer.as_ref().unwrap();
        let dpr = self.args.dpr.unwrap_or_else(|| window.as_ref().map(|w| w.scale_factor()).unwrap_or(1.0));
        let s = r.size();
        let vp = [s[0] as f64 / dpr, s[1] as f64 / dpr];
        let insets = Self::insets(window.as_deref(), dpr);
        if std::env::var_os("RUSTCPN_DEBUG_SIZES").is_some() && self.ui_frames == 5 {
            if let Some(w) = window.as_deref() {
                eprintln!(
                    "sizes: renderer {:?} dpr {dpr} vp {vp:?} inner {:?} outer {:?} pos {:?} insets {insets:?} egui screen {:?} ppp {}",
                    s, w.inner_size(), w.outer_size(), w.inner_position(), raw.screen_rect, gui.ctx.pixels_per_point()
                );
            }
        }
        let mut view = ui::View { cam: &mut self.cam, scene: &self.scene, vp, night: &mut self.night };
        let tools = &mut self.tools;
        let (mobile, fix) = (&mut self.mobile, self.fix);
        // A camera move from the panel (search jump) is picked up by
        // cache_offset like any other.
        let out = gui.ctx.run(raw, |ctx| match mobile.as_mut() {
            Some(m) => m.show(ctx, &mut view, tools, fix, insets),
            None => {
                tools.show(ctx, &mut view);
            }
        });
        let delay = gui.finish(out, window.as_deref());
        self.ui_frames += 1;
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
            || self.tools.busy();
        if !live {
            return;
        }
        // Asked for from about_to_wait: a redraw requested while drawing is
        // lost on iOS.
        if delay < Duration::from_secs(60) {
            self.next_repaint = Some(Instant::now() + delay);
        }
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

    /// Moves a gliding chart on and slows it down the way UIKit scroll views
    /// do, by a fixed factor per millisecond (`DECELERATION`); asks for the
    /// next frame until it stops.
    fn glide(&mut self) {
        let Some((mut v, last)) = self.fling else { return };
        let now = Instant::now();
        let dt = (now - last).as_secs_f64().min(0.1);
        let decay = DECELERATION.powf(dt * 1000.0);
        // Distance covered while the speed decays over dt.
        let k = if decay < 1.0 { (decay - 1.0) / (1000.0 * DECELERATION.ln()) } else { dt };
        self.cam.center[0] -= v[0] * k / self.cam.scale;
        self.cam.center[1] -= v[1] * k / self.cam.scale;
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

    fn set_renderer(&mut self, r: Renderer) {
        self.tools.gpu = ui::GpuStatus {
            name: r.adapter_name().to_string(),
            msaa_counts: r.msaa_counts().to_vec(),
            started_high_performance: self.tools.gpu_opts.high_performance,
            active_msaa: r.msaa(),
        };
        self.applied_msaa = self.tools.gpu_opts.msaa;
        self.renderer = Some(r);
    }

    fn draw(&mut self, shot: Option<&std::path::Path>) -> anyhow::Result<()> {
        // Anti-aliasing changed in the Settings window.
        if self.tools.gpu_opts.msaa != self.applied_msaa {
            self.applied_msaa = self.tools.gpu_opts.msaa;
            self.tools.gpu.active_msaa = self.renderer.as_mut().unwrap().set_msaa(self.applied_msaa);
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
            let (g, clear) = self.globals();
            Some((g, clear, plan))
        } else {
            None
        };
        let key = CacheKey { center: self.cam.center, scale: self.cam.scale * self.dpr(), night: self.night };
        self.prep_ms = tp.elapsed().as_secs_f64() * 1000.0;
        let mut ov_ms = 0.0;
        let r = self.renderer.as_mut().unwrap();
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
        let (path, opt, cfg, waker) =
            (self.charts[chart].clone(), self.styles[style].clone(), self.pcfg.clone(), self.tools.waker.clone());
        std::thread::spawn(move || {
            let r = portrayal_for(&cfg, &opt, &path).and_then(|(portrayal, sprite_src)| {
                Ok(Reloaded { chart: load_chart(&path, &portrayal)?, portrayal, sprite_src })
            });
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
        if let Some(rd) = self.renderer.as_mut() {
            if let Err(e) = rd.set_sprites(&r.sprite_src).and_then(|_| rd.set_scene(&r.chart.scene)) {
                eprintln!("could not show {what}: {e:#}");
                self.tools.chart_error = Some(format!("Could not show {what}: {e:#}"));
                self.redraw();
                return;
            }
        }
        let l = r.chart;
        self.portrayal = Arc::new(r.portrayal);
        self.sprite_src = r.sprite_src;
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
        let window = Arc::new(el.create_window(attrs).expect("window"));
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
            self.gui = Some(ui::Gui::new(r.device(), r.format(), Some(&window)));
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
        if let Some((_, at)) = self.press.filter(|(t, _)| now - *t >= LONG_PRESS) {
            self.press = None;
            let w = self.cam.screen_to_world(at, self.logical_viewport());
            if let Some(m) = self.mobile.as_mut() {
                m.long_press(w);
                gps::haptic();
                // The finger no longer pans the chart.
                self.touches.clear();
                self.pan_samples.clear();
                self.redraw();
            }
        }
        // A gliding chart gets its next frame from here: on iOS a redraw
        // asked for while drawing is lost.
        let settling = self.mobile.as_ref().is_some_and(|m| m.animating());
        // A pulsing warning: about 20 frames a second is plenty.
        if self.mobile.as_ref().is_some_and(|m| m.pulsing()) && self.next_repaint.is_none() {
            self.next_repaint = Some(now + Duration::from_millis(50));
        }
        if self.fling.is_some() || settling {
            self.redraw();
        }
        let soonest = |a: Option<Instant>, b: Instant| Some(a.map_or(b, |a| a.min(b)));
        let mut wake = self.next_repaint;
        if self.fling.is_some() || settling {
            wake = soonest(wake, now + Duration::from_millis(8));
        }
        if let Some((t, _)) = self.press {
            wake = soonest(wake, t + LONG_PRESS);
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
            let chart_only = matches!(ev, WindowEvent::MouseWheel { .. } | WindowEvent::PinchGesture { .. })
                && !self.pointer_over_ui
                && !gui.ctx.is_using_pointer();
            if let (Some(st), false) = (gui.winit.as_mut(), chart_only) {
                let r = st.on_window_event(&w, &ev);
                taken = r.consumed;
                // egui asks for a repaint on every cursor move (for hover
                // effects). Over the chart that would redraw the whole chart
                // on each mouse move, so only do it over the panel, or once
                // more when the pointer leaves it to clear hover highlights.
                let mut repaint = r.repaint;
                if let WindowEvent::CursorMoved { position, .. } = &ev {
                    let ppp = gui.ctx.pixels_per_point() as f64;
                    let p = egui::pos2((position.x / ppp) as f32, (position.y / ppp) as f32);
                    let over = gui.ctx.layer_id_at(p).is_some_and(|l| l.order != egui::Order::Background)
                        || gui.ctx.is_using_pointer();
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
            if matches!(ev, WindowEvent::PinchGesture { .. }) {
                taken = gui.ctx.is_pointer_over_area();
            }
        }
        // The iPhone keyboard's Return comes as a newline character, which
        // egui drops: tell the phone layout, to stop editing.
        if let (WindowEvent::KeyboardInput { event, .. }, Some(m)) = (&ev, self.mobile.as_mut()) {
            if event.state == ElementState::Pressed && matches!(event.logical_key.as_ref(), Key::Character("\n" | "\r")) {
                m.typed_return();
                self.next_repaint = Some(Instant::now());
            }
        }
        match ev {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(s) => {
                if let Some(r) = self.renderer.as_mut() {
                    r.resize(s.width, s.height);
                }
                self.chart_dirty = true;
                changed = true;
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(r) = self.renderer.as_mut() {
                    if let Err(e) = r.set_dpr(&self.scene.labels, scale_factor as f32) {
                        eprintln!("text: {e}");
                    }
                }
                self.chart_dirty = true;
                changed = true;
            }
            WindowEvent::CursorMoved { position, .. } => {
                let dpr = self.dpr();
                let p = [position.x / dpr, position.y / dpr];
                if let Some(d) = self.drag {
                    if let Some(m) = self.mobile.as_mut() {
                        m.follow = false;
                    }
                    self.cam.center[0] -= (p[0] - d[0]) / self.cam.scale;
                    self.cam.center[1] -= (p[1] - d[1]) / self.cam.scale;
                    self.drag = Some(p);
                    changed = true;
                }
                self.cursor = p;
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                // Windows may also send mouse events for the first finger;
                // while touching, those are left to the touch code.
                self.drag = (state == ElementState::Pressed && !taken && self.touches.is_empty()).then_some(self.cursor);
                if self.drag.is_some() {
                    self.tools.close_menu();
                    self.redraw();
                }
            }
            // A right click stands in for a long press on the phone layout.
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. } if !taken && self.mobile.is_some() => {
                let w = self.cam.screen_to_world(self.cursor, vp);
                self.mobile.as_mut().unwrap().long_press(w);
                self.redraw();
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. } if !taken => {
                let w = self.cam.screen_to_world(self.cursor, vp);
                self.tools.open_menu(self.cursor, w);
                self.redraw();
            }
            WindowEvent::Touch(t) => {
                let dpr = self.dpr();
                let p = [t.location.x / dpr, t.location.y / dpr];
                let i = self.touches.iter().position(|&(id, _)| id == t.id);
                match (t.phase, i) {
                    (TouchPhase::Started, None) if self.mobile.as_ref().is_some_and(|m| m.hit(p)) => {}
                    (TouchPhase::Started, None) if !taken && self.touches.len() < 2 => {
                        // A touch catches the gliding chart.
                        self.fling = None;
                        self.pan_samples.clear();
                        if self.touches.is_empty() {
                            self.pan_samples.push_back((Instant::now(), p));
                            self.press = Some((Instant::now(), p));
                        } else {
                            self.press = None;
                        }
                        self.touches.push((t.id, p));
                        self.drag = None;
                        self.cursor = p;
                        self.tools.close_menu();
                        changed = true;
                    }
                    (TouchPhase::Moved, Some(i)) => {
                        let old = self.touches[i].1;
                        // Dragging the chart stops following the ship.
                        if let (Some(m), 1) = (self.mobile.as_mut(), self.touches.len()) {
                            m.follow &= old == p;
                        }
                        self.touches[i].1 = p;
                        if self.press.is_some_and(|(_, at)| (p[0] - at[0]).hypot(p[1] - at[1]) > 10.0) {
                            self.press = None;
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
                        changed = true;
                    }
                    (TouchPhase::Ended | TouchPhase::Cancelled, Some(i)) => {
                        self.touches.remove(i);
                        // A finger lifted where it went down, quickly: a tap.
                        if let Some((_, at)) = self.press.take().filter(|_| t.phase == TouchPhase::Ended && self.touches.is_empty()) {
                            if let Some(m) = self.mobile.as_mut() {
                                m.tap(at);
                                changed = true;
                            }
                        }
                        if self.touches.is_empty() && t.phase == TouchPhase::Ended {
                            self.start_fling();
                            changed |= self.fling.is_some();
                        }
                    }
                    _ => {}
                }
            }
            _ if taken => {}
            WindowEvent::MouseWheel { delta, .. } => {
                let f = match delta {
                    MouseScrollDelta::LineDelta(_, y) => 1.25f64.powf(y as f64),
                    MouseScrollDelta::PixelDelta(PhysicalPosition { y, .. }) => (y * 0.004).exp(),
                };
                self.cam.zoom_at(f, self.cursor, vp);
                changed = true;
            }
            WindowEvent::PinchGesture { delta, .. } => {
                self.cam.zoom_at(1.0 + delta, self.cursor, vp);
                changed = true;
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let step = 100.0 / self.cam.scale;
                let mid = [vp[0] / 2.0, vp[1] / 2.0];
                match event.logical_key.as_ref() {
                    Key::Named(NamedKey::Escape) => self.tools.close_menu(),
                    Key::Named(NamedKey::ArrowLeft) => self.cam.center[0] -= step,
                    Key::Named(NamedKey::ArrowRight) => self.cam.center[0] += step,
                    Key::Named(NamedKey::ArrowUp) => self.cam.center[1] -= step,
                    Key::Named(NamedKey::ArrowDown) => self.cam.center[1] += step,
                    Key::Character("+") | Key::Character("=") => self.cam.zoom_at(2.0, mid, vp),
                    Key::Character("-") => self.cam.zoom_at(0.5, mid, vp),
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
                    let rt = self.renderer.as_ref().unwrap().timings;
                    // The encode time includes the overlay; split it out.
                    self.bench.push([self.ui_ms, self.prep_ms, rt[0], rt[1] - self.overlay_ms, self.overlay_ms, rt[2]]);
                    if self.bench.len() >= n + 30 {
                        print_bench(&self.bench[30..], self.gui.is_some());
                        let r = self.renderer.as_ref().unwrap();
                        println!("  chart drawn into cache {} times in {} frames, MSAA {}x on {}", self.chart_draws, self.bench.len(), r.msaa(), r.adapter_name());
                        el.exit();
                    } else {
                        // Pan a few pixels per frame, as when dragging.
                        self.cam.center[0] += 3.0 / self.cam.scale;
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
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("RustCPN")
            .set_description(format!("{e:#}"))
            .show();
        std::process::exit(1);
    }
}

/// A Windows release build has no console of its own. Started from a
/// terminal, print to that one (`fetch`, `--screenshot`, `--help`, errors).
#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    // Fails harmlessly when started from Explorer, or when there already is
    // a console (debug builds).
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
    let r = rfd::MessageDialog::new()
        .set_title("RustCPN")
        .set_description(msg)
        .set_buttons(rfd::MessageButtons::OkCancel)
        .show();
    if r != rfd::MessageDialogResult::Ok {
        return None;
    }
    rfd::FileDialog::new().set_title("Charts folder").pick_folder()
    }
}

fn run() -> anyhow::Result<()> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().is_some_and(|a| a == "fetch") {
        return osm::run_cli(&argv[1..]);
    }
    let args = parse_args()?;
    // Folders from the settings (not for headless runs, whose output should
    // not depend on what was saved). With no charts, ask in the window.
    let (mut charts_dir, styles_dir) = if args.screenshot.is_none() { ui::saved_folders() } else { (None, None) };
    let mut charts = find_charts(args.dir.as_deref(), charts_dir.as_deref());
    let mut tried = None;
    while charts.is_empty() && args.screenshot.is_none() {
        let Some(d) = ask_charts_folder(tried.as_deref()) else { return Ok(()) };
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
        match portrayal_for(&pcfg, &style_list[style], &path) {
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
    let Loaded { scene, index, depth } = load_chart(&path, &portrayal)?;
    // Saved settings apply in the window, not to headless screenshots.
    let mut tools = ui::Tools::new(index, depth, scene.proj(), args.screenshot.is_none());
    tools.debug_grid = args.grid;
    tools.charts_dir = charts_dir;
    tools.styles_dir = styles_dir;
    tools.charts = charts.iter().map(|p| chart_name(p)).collect();
    tools.chart_sel = chart;
    tools.styles = style_list.iter().map(StyleOpt::label).collect();
    tools.style_sel = style;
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
    if let Some(q) = &args.search {
        tools.set_query(q);
    }
    anyhow::ensure!(tools.set_panel(args.panel_width, args.settings.as_deref()), "--settings: expected chart, routing or display");
    if let Some(t) = &args.tab {
        anyhow::ensure!(tools.set_tab(t), "--tab: expected route or saved, not {t}");
    }
    let data_zoom = scene.zoom;
    let lod = Lod::new(&scene, lod::level_order(&scene, data_zoom as f64));
    let mut app = App {
        night: args.night || tools.saved_night().unwrap_or(false),
        args,
        scene,
        cam: Camera { center: [0.0, 0.0], scale: 1.0, data_zoom },
        renderer: None,
        cursor: [0.0, 0.0],
        drag: None,
        touches: Vec::new(),
        pan_samples: Default::default(),
        fling: None,
        press: None,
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
        portrayal: Arc::new(portrayal),
        loading: None,
        styles: style_list,
        style,
        pcfg,
        scanned: None,
        mobile: None,
        gps: None,
        fix: None,
        streamer: None,
        #[cfg(target_os = "ios")]
        in_scene: false,
    };
    if app.args.mobile {
        app.mobile = Some(mobile::Mobile::new());
    }
    if let Some([lon, lat, kn, deg]) = app.args.sim_gps {
        app.gps = Some(gps::Gps::sim(lon, lat, kn, deg));
        app.fix = app.gps.as_ref().and_then(gps::Gps::latest);
    }
    if let Some((a, b)) = app.args.route {
        let m = |(lon, lat): (f64, f64)| ui::Marker {
            name: geo::fmt_pos(lat, lon),
            world: lonlat_to_world(&app.scene, lon, lat),
        };
        let (ma, mb) = (m(a), m(b));
        if app.args.screenshot.is_some() {
            app.tools.sync = true;
        }
        app.pending_route = Some((ma, mb));
    }

    if let Some(out) = app.args.screenshot.clone() {
        let d = app.args.dpr.unwrap_or(1.0);
        let phys = ((app.args.size.0 as f64 * d) as u32, (app.args.size.1 as f64 * d) as u32);
        let r = pollster::block_on(Renderer::new(None, phys, d as f32, &app.scene, app.sprite_src.clone(), app.gpu_opts()))?;
        if !app.args.no_ui {
            app.gui = Some(ui::Gui::new(r.device(), r.format(), None));
            app.tools.no_persist();
        }
        app.set_renderer(r);
        app.start_streaming();
        let vp = app.logical_viewport();
        app.fit(vp);
        if let Some((a, b)) = app.pending_route.take() {
            app.tools.set_route(a, b);
            if let Some(t) = app.tools.route_summary() {
                eprintln!("{t}");
            }
        }
        if app.args.switch_to.is_some() || app.args.switch_style.is_some() {
            let chart = match &app.args.switch_to {
                Some(n) => app.charts.iter().position(|p| chart_name(p) == *n).ok_or_else(|| anyhow::anyhow!("--switch-to: no chart named {n}"))?,
                None => app.chart,
            };
            let style = match &app.args.switch_style {
                Some(n) => app.styles.iter().position(|o| o.key() == *n || o.label() == *n).ok_or_else(|| anyhow::anyhow!("--switch-style: no style named {n}"))?,
                None => app.style,
            };
            app.reload(chart, style);
            while app.loading.is_some() {
                std::thread::sleep(Duration::from_millis(20));
                app.poll_chart();
            }
            if let Some(e) = &app.tools.chart_error {
                anyhow::bail!("{e}");
            }
            eprintln!("switched to {} · {}", chart_name(&app.charts[app.chart]), app.styles[app.style].label());
            if let Some(t) = app.tools.route_summary() {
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
            app.run_ui(Some(raw));
        }
        app.load_view_now();
        app.draw(Some(&out))?;
        eprintln!(
            "wrote {} ({:.1} ms) at z{:.1}: tiles z{}, {} blocks drawn",
            out.display(),
            t.elapsed().as_secs_f64() * 1000.0,
            app.cam.zoom(),
            app.stats.0,
            app.stats.1
        );
        return Ok(());
    }

    #[cfg(target_os = "ios")]
    ios::register_scene_delegate();
    let el = EventLoop::<()>::with_user_event().build()?;
    el.set_control_flow(ControlFlow::Wait);
    let proxy = el.create_proxy();
    app.tools.waker = Some(Arc::new(move || {
        let _ = proxy.send_event(());
    }));
    if let Some((a, b)) = app.pending_route.take() {
        app.tools.set_route(a, b);
    }
    app.start_streaming();
    remember_chart(&app.charts[app.chart]);
    remember_style(&app.styles[app.style].key());
    el.run_app(&mut app)?;
    Ok(())
}
