//! The tool panel drawn with egui on top of the chart: place search, saved
//! positions and the A→B route planner, plus their markers on the map and the
//! right-click menu.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Instant;

use egui::{Align2, Color32, FontId, Key, Pos2, Rect, RichText, Stroke, Vec2};

use crate::geo;
use crate::render::{GpuOptions, MSAA_CHOICES};
use crate::route::{self, DepthGrid};
use crate::scene::{Proj, Scene};
use crate::search::Index;
use crate::Camera;

/// A named point on the chart, in world units.
#[derive(Clone)]
pub struct Marker {
    pub name: String,
    pub world: [f64; 2],
}

pub struct Bookmark {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
}

/// What `Tools::route_view` reports. The path is in world units, start and
/// end included.
/// Water near a route that is deep enough (`Tools::safe_zone`): per grid
/// row, runs of cells `[x0, x1]`.
pub struct SafeZone {
    pub rows: HashMap<i64, Vec<(i64, i64)>>,
    /// World units per cell.
    pub cs: f64,
    /// Its area with a smooth outline: triangles, world units.
    pub tris: Vec<[f64; 2]>,
}

/// Triangles covering the cells in `rows`, with corners rounded: the grid is
/// blurred a little (a 4×4 B-spline kernel) and the 0.5 contour traced with
/// marching squares, interpolated along the cell edges. Inner squares are
/// merged into one quad per run.
fn smooth_outline(rows: &HashMap<i64, Vec<(i64, i64)>>, cs: f64) -> Vec<[f64; 2]> {
    const W: [f32; 4] = [1.0, 3.0, 3.0, 1.0];
    let mut out = Vec::new();
    let Some((&y_lo, &y_hi)) = rows.keys().min().zip(rows.keys().max()) else { return out };
    // Blurred value at grid vertex (x, j): cells x-2..x+1, j-2..j+1.
    let row_vals = |j: i64| -> (i64, Vec<f32>) {
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        for y in j - 2..=j + 1 {
            if let Some(r) = rows.get(&y) {
                lo = lo.min(r[0].0);
                hi = hi.max(r[r.len() - 1].1);
            }
        }
        if lo > hi {
            return (0, Vec::new());
        }
        let (x0, x1) = (lo - 1, hi + 2);
        let mut v = vec![0f32; (x1 - x0 + 1) as usize];
        for (b, y) in (j - 2..=j + 1).enumerate() {
            let Some(r) = rows.get(&y) else { continue };
            for &(s, e) in r {
                for cx in s..=e {
                    for (a, wa) in W.iter().enumerate() {
                        let vx = cx + 2 - a as i64;
                        if vx >= x0 && vx <= x1 {
                            v[(vx - x0) as usize] += wa * W[b] / 64.0;
                        }
                    }
                }
            }
        }
        (x0, v)
    };
    let at = |r: &(i64, Vec<f32>), x: i64| -> f32 {
        let i = x - r.0;
        if i < 0 || i as usize >= r.1.len() { 0.0 } else { r.1[i as usize] }
    };
    let w = |x: f64, y: f64| [x * cs, y * cs];
    let mut prev = row_vals(y_lo - 1);
    for j in y_lo - 1..=y_hi + 1 {
        let cur = row_vals(j + 1);
        let (mut lo, mut hi) = (i64::MAX, i64::MIN);
        for r in [&prev, &cur] {
            if !r.1.is_empty() {
                lo = lo.min(r.0);
                hi = hi.max(r.0 + r.1.len() as i64 - 1);
            }
        }
        let mut run: Option<i64> = None;
        let (yt, yb) = (j as f64, (j + 1) as f64);
        let flush = |run: &mut Option<i64>, x: i64, out: &mut Vec<[f64; 2]>| {
            if let Some(s) = run.take() {
                let (a, b, c, d) = (w(s as f64, yt), w(x as f64, yt), w(x as f64, yb), w(s as f64, yb));
                out.extend([a, b, c, a, c, d]);
            }
        };
        let mut x = lo;
        while x < hi {
            // Corners: top-left, top-right, bottom-right, bottom-left.
            let v = [at(&prev, x), at(&prev, x + 1), at(&cur, x + 1), at(&cur, x)];
            let n = v.iter().filter(|&&v| v >= 0.5).count();
            if n == 4 {
                run.get_or_insert(x);
                x += 1;
                continue;
            }
            flush(&mut run, x, &mut out);
            if n > 0 {
                let c = [(x as f64, yt), ((x + 1) as f64, yt), ((x + 1) as f64, yb), (x as f64, yb)];
                let saddle = n == 2 && (v[0] >= 0.5) == (v[2] >= 0.5);
                let joined = (v.iter().sum::<f32>() / 4.0) >= 0.5;
                let mut poly: Vec<[f64; 2]> = Vec::new();
                let mut pieces: Vec<Vec<[f64; 2]>> = Vec::new();
                for i in 0..4 {
                    let k = (i + 1) % 4;
                    if v[i] >= 0.5 {
                        poly.push(w(c[i].0, c[i].1));
                    }
                    if (v[i] >= 0.5) != (v[k] >= 0.5) {
                        let t = ((0.5 - v[i]) / (v[k] - v[i])) as f64;
                        poly.push(w(c[i].0 + (c[k].0 - c[i].0) * t, c[i].1 + (c[k].1 - c[i].1) * t));
                        if saddle && !joined && v[k] < 0.5 {
                            // Two separate corners: close this one.
                            pieces.push(std::mem::take(&mut poly));
                        }
                    }
                }
                if !poly.is_empty() {
                    if let Some(first) = pieces.first_mut().filter(|_| saddle && !joined) {
                        // The walk started inside the first corner's piece.
                        let mut p = std::mem::take(&mut poly);
                        p.append(first);
                        *first = p;
                    } else {
                        pieces.push(poly);
                    }
                }
                for p in pieces {
                    for i in 1..p.len().saturating_sub(1) {
                        out.extend([p[0], p[i], p[i + 1]]);
                    }
                }
            }
            x += 1;
        }
        flush(&mut run, x, &mut out);
        prev = cur;
    }
    out
}

impl SafeZone {
    pub fn contains(&self, w: [f64; 2]) -> bool {
        let (x, y) = ((w[0] / self.cs).floor() as i64, (w[1] / self.cs).floor() as i64);
        self.rows.get(&y).is_some_and(|r| r.iter().any(|&(a, b)| a <= x && x <= b))
    }
}

pub enum RouteView<'a> {
    None,
    Planning,
    Failed(&'a str),
    Done { path: &'a [[f64; 2]], distance_m: f64, sail_s: f64, wait_s: f64 },
}

enum RouteState {
    Idle,
    Busy,
    Done { plan: Plan, world: Vec<[f64; 2]>, wps: Vec<[f64; 2]>, ms: f64, alt: Option<Alt> },
    Failed(String),
}

/// The other route on offer when the planned one uses a narrow passage.
struct Alt {
    plan: Plan,
    world: Vec<[f64; 2]>,
    /// This one avoids narrow passages (else it is the one through them,
    /// and the route shown avoids them).
    avoids: bool,
}

/// A planned route as the panel shows it. Points are (lat, lon).
pub struct Plan {
    /// Full track, start and end included.
    pub path: Vec<(f64, f64)>,
    pub distance_m: f64,
    pub sail_s: f64,
    pub wait_s: f64,
    /// Locks passed, in order.
    pub locks: Vec<LockPass>,
    pub warnings: Vec<String>,
    /// Metres on charted waterways.
    pub fairway_m: f64,
    /// Connector legs from A / B to navigable water (0 if not moved).
    pub connect_m: (f64, f64),
    pub expanded: usize,
}

pub struct LockPass {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub wait_s: f64,
}

type Waker = Arc<dyn Fn() + Send + Sync>;

pub struct Tools {
    index: Index,
    grid: Arc<DepthGrid>,

    query: String,
    results: Vec<usize>,
    results_for: String,
    coord_hit: Option<(f64, f64)>,
    sel: usize,
    focus_search: bool,
    /// Enter was pressed in the search box this frame.
    search_enter: bool,
    /// Last search result picked, marked on the chart.
    highlight: Option<Marker>,
    /// The panel is shown, and which tab.
    panel_open: bool,
    tab: Tab,
    /// A or B was set from Saved or search: show the Route tab once the
    /// route has been planned.
    show_route_when_done: bool,
    /// From / To fields: their text, the one being typed in, and its
    /// matches (place indices, or a position), for the text `ab_for`.
    ab_text: [String; 2],
    ab_edit: Option<usize>,
    ab_for: String,
    ab_results: Vec<usize>,
    ab_coord: Option<(f64, f64)>,
    ab_sel: usize,

    bookmarks: Vec<Bookmark>,
    bm_path: Option<PathBuf>,
    renaming: Option<usize>,
    /// Where settings are saved (None: don't), and what was last saved.
    settings_path: Option<PathBuf>,
    saved: Option<Settings>,
    /// Day/night as loaded from the settings (applied by the caller).
    loaded_night: Option<bool>,
    /// "Advanced routing" is open.
    advanced_open: bool,
    /// Panel width (logical px), dragged at its right edge, and where its
    /// right edge was last drawn (for the status bar beside it).
    panel_w: f32,
    panel_right: f32,
    /// Settings is open, and which of its tabs.
    settings_open: bool,
    settings_tab: SetTab,
    /// GPU settings as chosen; the caller applies `msaa` live and
    /// `high_performance` at the next start.
    pub gpu_opts: GpuOptions,
    /// The GPU as it is running (filled in by the caller).
    pub gpu: GpuStatus,

    a: Option<Marker>,
    b: Option<Marker>,
    /// Colour of the route line (the phone layout draws it blue).
    pub(crate) route_col: Color32,
    /// Planner settings.
    min_depth: f64,
    /// Preferred depth (m; 0 = off).
    pref_depth: f64,
    shore_m: f64,
    /// Fairway preference: % cheaper on charted waterways.
    fairway_pct: f32,
    use_areas: bool,
    use_tracks: bool,
    /// Corner smoothing: % extra cost a straightening shortcut may add.
    smooth_pct: f32,
    speed_kn: f64,
    lock_wait_min: f64,
    /// Least width of a narrow passage (m).
    narrow_width_m: f64,
    proj: Proj,
    route: RouteState,
    job: u64,
    tx: mpsc::Sender<(u64, Result<(Plan, Option<Plan>), String>, f64)>,
    rx: mpsc::Receiver<(u64, Result<(Plan, Option<Plan>), String>, f64)>,
    /// Wakes the event loop when a background route finishes.
    pub waker: Option<Waker>,
    /// Plan routes on the calling thread (headless screenshots).
    pub sync: bool,
    /// Shade grid cells too shallow for the current draught (--grid).
    pub debug_grid: bool,

    /// Right-click menu: screen position and world point.
    menu: Option<(Pos2, [f64; 2])>,
    night: Option<bool>,

    /// Chart datasets to pick from (names), the one shown, and the one
    /// being loaded. `chart_request` is set when the user picks another.
    pub charts: Vec<String>,
    pub chart_sel: usize,
    pub chart_loading: Option<usize>,
    pub chart_request: Option<usize>,
    pub chart_error: Option<String>,
    /// Style menu entries, the one in use, the one loading, and a new pick.
    pub styles: Vec<String>,
    pub style_sel: usize,
    pub style_loading: Option<usize>,
    pub style_request: Option<usize>,
    /// Chart and style folders (None: automatic). `folders_changed` is set
    /// when the user picks another, for the caller to look again;
    /// `folder_note` is what the caller found there, if worth saying.
    pub charts_dir: Option<PathBuf>,
    pub styles_dir: Option<PathBuf>,
    pub folders_changed: bool,
    pub folder_note: Option<String>,
}

/// What the renderer reports back for the Settings window.
#[derive(Default)]
pub struct GpuStatus {
    pub name: String,
    /// Supported MSAA sample counts.
    pub msaa_counts: Vec<u32>,
    /// GPU preference the renderer was started with.
    pub started_high_performance: bool,
    /// MSAA count in use (differs from the setting with --msaa, or when
    /// the GPU lacks the chosen count).
    pub active_msaa: u32,
}

/// Per-frame access to the camera and data.
pub struct View<'a> {
    pub cam: &'a mut Camera,
    pub scene: &'a Scene,
    /// Logical viewport size.
    pub vp: [f64; 2],
    /// Night colours; the panel's day/night button flips it.
    pub night: &'a mut bool,
}

impl View<'_> {
    pub(crate) fn project(&self, w: [f64; 2]) -> Pos2 {
        Pos2::new(
            ((w[0] - self.cam.center[0]) * self.cam.scale + self.vp[0] / 2.0) as f32,
            ((w[1] - self.cam.center[1]) * self.cam.scale + self.vp[1] / 2.0) as f32,
        )
    }
    pub(crate) fn latlon(&self, w: [f64; 2]) -> (f64, f64) {
        let (lon, lat) = self.scene.to_lonlat(w);
        (lat, lon)
    }
    fn world(&self, lat: f64, lon: f64) -> [f64; 2] {
        crate::lonlat_to_world(self.scene, lon, lat)
    }
    pub(crate) fn fly_to(&mut self, w: [f64; 2], min_zoom: f64) {
        self.cam.center = w;
        if self.cam.zoom() < min_zoom {
            self.cam.set_zoom(min_zoom);
        }
    }
    fn pos_text(&self, w: [f64; 2]) -> String {
        let (lat, lon) = self.latlon(w);
        geo::fmt_pos(lat, lon)
    }
}

const ROUTE: Color32 = Color32::from_rgb(200, 0, 160);
const A_COL: Color32 = Color32::from_rgb(20, 150, 60);
const B_COL: Color32 = Color32::from_rgb(210, 40, 40);
const BM_COL: Color32 = Color32::from_rgb(240, 170, 0);
const HL_COL: Color32 = Color32::from_rgb(0, 120, 255);
const WARN_COL: Color32 = Color32::from_rgb(220, 120, 0);

impl Tools {
    /// `load_settings`: start from the saved settings (off for headless
    /// runs, so their output doesn't depend on what was saved).
    pub fn new(index: Index, grid: DepthGrid, proj: Proj, load_settings: bool) -> Tools {
        let (tx, rx) = mpsc::channel();
        let bm_path = config_file("RUSTCPN_BOOKMARKS", "bookmarks.json");
        let bookmarks = bm_path.as_ref().map(|p| load_bookmarks(p)).unwrap_or_default();
        let settings_path = config_file("RUSTCPN_SETTINGS", "settings.json");
        let loaded = if load_settings { settings_path.as_deref().and_then(read_settings) } else { None };
        let mut t = Tools {
            index,
            grid: Arc::new(grid),
            query: String::new(),
            results: Vec::new(),
            results_for: String::new(),
            coord_hit: None,
            sel: 0,
            focus_search: false,
            search_enter: false,
            highlight: None,
            panel_open: true,
            tab: Tab::Route,
            show_route_when_done: false,
            ab_text: [String::new(), String::new()],
            ab_edit: None,
            ab_for: String::new(),
            ab_results: Vec::new(),
            ab_coord: None,
            ab_sel: 0,
            bookmarks,
            bm_path,
            renaming: None,
            settings_path,
            saved: None,
            loaded_night: None,
            advanced_open: false,
            panel_w: DEFAULTS.panel_w,
            panel_right: EDGE + DEFAULTS.panel_w,
            settings_open: false,
            settings_tab: SetTab::Routing,
            gpu_opts: GpuOptions { msaa: DEFAULTS.msaa, high_performance: DEFAULTS.high_performance },
            gpu: GpuStatus::default(),
            a: None,
            b: None,
            route_col: ROUTE,
            min_depth: DEFAULTS.min_depth,
            pref_depth: DEFAULTS.pref_depth,
            shore_m: DEFAULTS.shore_m,
            fairway_pct: DEFAULTS.fairway_pct,
            use_areas: DEFAULTS.use_areas,
            use_tracks: DEFAULTS.use_tracks,
            smooth_pct: DEFAULTS.smooth_pct,
            speed_kn: DEFAULTS.speed_kn,
            lock_wait_min: DEFAULTS.lock_wait_min,
            narrow_width_m: DEFAULTS.narrow_width_m,
            proj,
            route: RouteState::Idle,
            job: 0,
            tx,
            rx,
            waker: None,
            sync: false,
            debug_grid: false,
            menu: None,
            night: None,
            charts: Vec::new(),
            chart_sel: 0,
            chart_loading: None,
            chart_request: None,
            chart_error: None,
            styles: Vec::new(),
            style_sel: 0,
            style_loading: None,
            style_request: None,
            charts_dir: None,
            styles_dir: None,
            folders_changed: false,
            folder_note: None,
        };
        if let Some(st) = loaded {
            t.apply(&st);
            t.loaded_night = Some(st.night);
            t.saved = Some(st);
        }
        t
    }

    fn current_settings(&self, night: bool) -> Settings {
        Settings {
            min_depth: self.min_depth,
            pref_depth: self.pref_depth,
            shore_m: self.shore_m,
            fairway_pct: self.fairway_pct,
            use_areas: self.use_areas,
            use_tracks: self.use_tracks,
            smooth_pct: self.smooth_pct,
            speed_kn: self.speed_kn,
            lock_wait_min: self.lock_wait_min,
            narrow_width_m: self.narrow_width_m,
            night,
            advanced_open: self.advanced_open,
            panel_w: self.panel_w,
            msaa: self.gpu_opts.msaa,
            high_performance: self.gpu_opts.high_performance,
            charts_dir: self.charts_dir.clone(),
            styles_dir: self.styles_dir.clone(),
        }
    }

    fn apply(&mut self, s: &Settings) {
        self.min_depth = s.min_depth;
        self.pref_depth = s.pref_depth;
        self.shore_m = s.shore_m;
        self.fairway_pct = s.fairway_pct;
        self.use_areas = s.use_areas;
        self.use_tracks = s.use_tracks;
        self.smooth_pct = s.smooth_pct;
        self.speed_kn = s.speed_kn;
        self.lock_wait_min = s.lock_wait_min;
        self.narrow_width_m = s.narrow_width_m;
        self.advanced_open = s.advanced_open;
        self.panel_w = s.panel_w;
        self.gpu_opts = GpuOptions { msaa: s.msaa, high_performance: s.high_performance };
        self.charts_dir = s.charts_dir.clone();
        self.styles_dir = s.styles_dir.clone();
    }

    /// Night mode from the saved settings, if any.
    pub fn saved_night(&self) -> Option<bool> {
        self.loaded_night
    }

    /// Writes the settings when they changed (not in the middle of a drag).
    fn save_settings(&mut self, ctx: &egui::Context, night: bool) {
        let Some(p) = self.settings_path.clone() else { return };
        if ctx.is_using_pointer() {
            return;
        }
        let cur = self.current_settings(night);
        if self.saved.as_ref() == Some(&cur) {
            return;
        }
        if let Err(e) = write_settings(&p, &cur) {
            eprintln!("could not save settings to {}: {e}", p.display());
        }
        self.saved = Some(cur);
    }

    /// Don't write bookmark changes to disk (headless runs).
    pub fn no_persist(&mut self) {
        self.bm_path = None;
        self.settings_path = None;
    }

    /// Minutes per lock.
    pub fn set_lock_wait(&mut self, min: f64) {
        self.lock_wait_min = min;
    }
    /// Preferred depth (0 = off).
    pub fn set_pref_depth(&mut self, m: f64) {
        self.pref_depth = m;
    }
    pub fn set_min_depth(&mut self, m: f64) {
        self.min_depth = m;
    }
    /// Least width of a narrow passage (m).
    pub fn set_narrow_width(&mut self, metres: f64) {
        self.narrow_width_m = metres;
    }
    pub fn set_shore(&mut self, metres: f64) {
        self.shore_m = metres;
    }
    /// Fairway preference (% cheaper; 0 = off).
    pub fn set_fairway_pref(&mut self, pct: f32) {
        self.fairway_pct = pct;
    }
    /// Corner smoothing (% extra cost allowed).
    pub fn set_smoothing(&mut self, pct: f32) {
        self.smooth_pct = pct;
    }

    pub fn set_query(&mut self, q: &str) {
        self.query = q.to_string();
    }

    /// Switch to another chart's search index and depth grid. Markers keep
    /// their positions on the globe and the route is planned again.
    pub fn set_data(&mut self, index: Index, grid: DepthGrid, proj: Proj) {
        let (old, new) = (self.proj, proj);
        let remap = |m: &mut Marker| {
            let (lon, lat) = old.to_lonlat(m.world);
            m.world = new.to_world(lon, lat);
        };
        self.a.as_mut().map(remap);
        self.b.as_mut().map(remap);
        self.highlight.as_mut().map(remap);
        self.index = index;
        self.grid = Arc::new(grid);
        self.proj = new;
        self.results.clear();
        self.results_for = String::new();
        self.menu = None;
        self.request_route();
    }

    /// A chart or style is loading.
    fn loading(&self) -> bool {
        self.chart_loading.is_some() || self.style_loading.is_some()
    }

    /// Ask for the next chart in the list (the C key).
    pub fn next_chart(&mut self) {
        if self.charts.len() > 1 && !self.loading() {
            self.chart_request = Some((self.chart_sel + 1) % self.charts.len());
        }
    }

    pub fn set_route(&mut self, a: Marker, b: Marker) {
        self.a = Some(a);
        self.b = Some(b);
        self.request_route();
    }

    /// Sets the start (`to` false) or the destination of the route and plans
    /// it once both are set.
    pub fn set_end(&mut self, to: bool, m: Marker) {
        if to { self.b = Some(m) } else { self.a = Some(m) }
        self.request_route();
    }

    /// Whether the start and the destination are set.
    pub fn ends(&self) -> (bool, bool) {
        (self.a.is_some(), self.b.is_some())
    }

    /// The safe zone along the route: within `half_m` either side, the water at least
    /// the safe depth deep from which both the nearest point
    /// on the route and the next waypoint can be reached in a straight line
    /// without crossing land or shallows. Bays round a corner from the route,
    /// and water from which the course to the next waypoint is blocked, are
    /// left out. None without a route.
    pub(crate) fn safe_zone(&self, half_m: f64) -> Option<SafeZone> {
        let RouteState::Done { world: path, .. } = &self.route else { return None };
        if path.len() < 2 {
            return None;
        }
        let t0 = Instant::now();
        let cs = DepthGrid::cell_size();
        let (_, lat) = self.proj.to_lonlat(path[0]);
        let cell_m = 40_075_016.686 * lat.to_radians().cos() / (1u64 << self.proj.zoom) as f64 * (cs / crate::scene::TILE);
        let r = half_m / cell_m;
        let need = route::depth_code(self.min_depth).max(1);
        let grid = &self.grid;
        let ok = |c: (i64, i64)| grid.at(c.0, c.1) & route::DEPTH >= need;
        // The route in cell units.
        let pts: Vec<[f64; 2]> = path.iter().map(|w| [w[0] / cs, w[1] / cs]).collect();
        // Every cell within r of the route: its distance, nearest point and
        // the leg that is on (the nearest).
        let mut near: HashMap<(i64, i64), (f64, f64, [f64; 2], usize)> = HashMap::new();
        for (leg, w) in pts.windows(2).enumerate() {
            let (a, b) = (w[0], w[1]);
            let ab = [b[0] - a[0], b[1] - a[1]];
            let l2 = ab[0] * ab[0] + ab[1] * ab[1];
            let (x0, x1) = ((a[0].min(b[0]) - r).floor() as i64, (a[0].max(b[0]) + r).ceil() as i64);
            let (y0, y1) = ((a[1].min(b[1]) - r).floor() as i64, (a[1].max(b[1]) + r).ceil() as i64);
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let p = [x as f64 + 0.5, y as f64 + 0.5];
                    let t = if l2 > 0.0 { (((p[0] - a[0]) * ab[0] + (p[1] - a[1]) * ab[1]) / l2).clamp(0.0, 1.0) } else { 0.0 };
                    let foot = [a[0] + ab[0] * t, a[1] + ab[1] * t];
                    let d = (p[0] - foot[0]).hypot(p[1] - foot[1]);
                    if d <= r {
                        let e = near.entry((x, y)).or_insert((f64::MAX, d, foot, leg));
                        if d < e.0 {
                            *e = (d, d, foot, leg);
                        }
                    }
                }
            }
        }
        // A cell is in if it is deep enough and a straight line from it
        // reaches both its nearest point on the route and its leg's
        // waypoint through deep water only. The route's own cells count as
        // deep even where they are not (harbour ends).
        let on_route: std::collections::HashSet<(i64, i64)> = near.iter().filter(|(_, n)| n.1 < 0.75).map(|(&c, _)| c).collect();
        let pass = |c: (i64, i64)| ok(c) || on_route.contains(&c);
        // Every cell a line from cell `c`'s centre to point `t` crosses
        // (sampled finely enough not to slip between diagonal cells).
        let clear = |c: (i64, i64), t: [f64; 2]| {
            let p = [c.0 as f64 + 0.5, c.1 as f64 + 0.5];
            let n = ((t[0] - p[0]).hypot(t[1] - p[1]) / 0.3).ceil() as usize;
            (1..=n).all(|i| {
                let f = i as f64 / n as f64;
                let q = ((p[0] + (t[0] - p[0]) * f).floor() as i64, (p[1] + (t[1] - p[1]) * f).floor() as i64);
                q == c || pass(q)
            })
        };
        let near_d: HashMap<(i64, i64), f64> = near.iter().map(|(&c, &(_, d, _, _))| (c, d)).collect();
        // Long lines to far waypoints add up: spread over the cores.
        use rayon::prelude::*;
        let cand: Vec<((i64, i64), f64, [f64; 2], usize)> = near.iter().map(|(&c, &(_, d, f, leg))| (c, d, f, leg)).collect();
        let mut inside: std::collections::HashSet<(i64, i64)> = cand
            .par_iter()
            .filter(|&&(c, d, foot, leg)| d < 0.75 || (ok(c) && clear(c, foot) && clear(c, pts[leg + 1])))
            .map(|&(c, ..)| c)
            .collect::<Vec<_>>()
            .into_iter()
            .collect();
        // Close gaps up to ~4 cells (40 m): thin shadows cast by small
        // shoals are noise rather than water to keep out of. Only deep
        // cells within reach are added.
        let n8 = |c: (i64, i64)| [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)].map(|d| (c.0 + d.0, c.1 + d.1));
        let mut grown = inside.clone();
        for _ in 0..2 {
            let edge: Vec<(i64, i64)> = grown.iter().flat_map(|&c| n8(c)).filter(|n| !grown.contains(n) && near_d.contains_key(n) && ok(*n)).collect();
            grown.extend(edge);
        }
        for _ in 0..2 {
            let gone: Vec<(i64, i64)> = grown.iter().copied().filter(|&c| n8(c).iter().any(|n| !grown.contains(n))).collect();
            for c in gone {
                grown.remove(&c);
            }
        }
        inside.extend(grown);
        let mut cells: Vec<(i64, i64)> = inside.into_iter().map(|(x, y)| (y, x)).collect();
        cells.sort_unstable();
        let mut rows: HashMap<i64, Vec<(i64, i64)>> = HashMap::new();
        for (y, x) in cells {
            let runs = rows.entry(y).or_default();
            match runs.last_mut() {
                Some(r) if r.1 + 1 == x => r.1 = x,
                _ => runs.push((x, x)),
            }
        }
        let tris = smooth_outline(&rows, cs);
        if std::env::var_os("RUSTCPN_DEBUG_ZONE").is_some() {
            eprintln!("safe zone {half_m} m: {} rows, {} triangles in {:.0} ms", rows.len(), tris.len() / 3, t0.elapsed().as_secs_f64() * 1000.0);
        }
        Some(SafeZone { rows, cs, tris })
    }

    /// The destination's name, if set.
    pub fn dest_name(&self) -> Option<&str> {
        self.b.as_ref().map(|m| m.name.as_str())
    }

    pub fn clear_route(&mut self) {
        self.a = None;
        self.b = None;
        self.job += 1;
        self.route = RouteState::Idle;
    }

    /// Takes in a route planned in the background (the panel does this
    /// itself; other layouts call it each frame).
    pub fn poll(&mut self) {
        self.poll_route();
    }

    /// The route as planned so far.
    pub fn route_view(&self) -> RouteView<'_> {
        match &self.route {
            RouteState::Idle => RouteView::None,
            RouteState::Busy => RouteView::Planning,
            RouteState::Failed(e) => RouteView::Failed(e),
            RouteState::Done { plan, world, .. } => RouteView::Done { path: world, distance_m: plan.distance_m, sail_s: plan.sail_s, wait_s: plan.wait_s },
        }
    }

    /// Planning speed (knots).
    pub fn speed_kn(&self) -> f64 {
        self.speed_kn
    }

    /// One-paragraph description of the current route (headless runs).
    pub fn route_summary(&self) -> Option<String> {
        match &self.route {
            RouteState::Done { plan, wps, ms, alt, .. } => {
                let mut s = format!(
                    "route: {:.2} nm, {} legs, {:.1} h under way + {:.0} min waits, {:.0}% fairways, connectors {:.0}/{:.0} m, {} cells expanded, {:.0} ms",
                    plan.distance_m / 1852.0,
                    wps.len().saturating_sub(1),
                    plan.sail_s / 3600.0,
                    plan.wait_s / 60.0,
                    if plan.distance_m > 0.0 { plan.fairway_m / plan.distance_m * 100.0 } else { 0.0 },
                    plan.connect_m.0,
                    plan.connect_m.1,
                    plan.expanded,
                    ms
                );
                for l in &plan.locks {
                    s += &format!("\n  lock {} ({:.5}, {:.5}): ~{:.0} min", l.name, l.lat, l.lon, l.wait_s / 60.0);
                }
                for w in &plan.warnings {
                    s += &format!("\n  warning: {w}");
                }
                if let Some(alt) = alt {
                    s += &format!(
                        "\n  other route, {} narrow passages: {:.2} nm, {} legs, {:.1} h under way + {:.0} min waits",
                        if alt.avoids { "avoiding" } else { "through" },
                        alt.plan.distance_m / 1852.0,
                        alt.world.len().saturating_sub(1),
                        alt.plan.sail_s / 3600.0,
                        alt.plan.wait_s / 60.0
                    );
                }
                Some(s)
            }
            RouteState::Failed(e) => Some(format!("route failed: {e}")),
            _ => None,
        }
    }

    /// A route is being planned or a chart loaded (the spinner needs frames).
    pub fn busy(&self) -> bool {
        matches!(self.route, RouteState::Busy) || self.loading()
    }

    pub fn open_menu(&mut self, screen: [f64; 2], world: [f64; 2]) {
        self.menu = Some((Pos2::new(screen[0] as f32, screen[1] as f32), world));
    }

    pub fn close_menu(&mut self) {
        self.menu = None;
    }

    fn request_route(&mut self) {
        self.job += 1;
        let (Some(a), Some(b)) = (&self.a, &self.b) else {
            self.route = RouteState::Idle;
            return;
        };
        let (a, b, job, proj) = (a.world, b.world, self.job, self.proj);
        // Grid cells are ~10 m at 59°N; measure them where the route starts.
        let (_, lat) = proj.to_lonlat(a);
        let cell_m = 40_075_016.686 * lat.to_radians().cos() / (1u64 << proj.zoom) as f64 * (DepthGrid::cell_size() / crate::scene::TILE);
        let speed = self.speed_kn;
        let lock_wait_s = self.lock_wait_min * 60.0;
        let prefs = route::Prefs {
            min_depth: self.min_depth,
            shore_cells: (self.shore_m / cell_m) as f32,
            waterway: if self.use_areas { route::FAIRWAY } else { 0 } | if self.use_tracks { route::TRACK } else { 0 },
            waterway_factor: 1.0 - self.fairway_pct.clamp(0.0, 90.0) / 100.0,
            slack: 1.0 + self.smooth_pct.max(0.0) / 100.0,
            pref_depth: self.pref_depth,
            // The wait, as the distance the boat would cover meanwhile.
            lock_cost: (lock_wait_s * speed.max(0.1) * 1852.0 / 3600.0 / cell_m) as f32,
            // Narrow passages are looked for; the route avoiding them is
            // planned too where one is used (`route::alternative`).
            narrow: true,
            // Metres to world units (a cell is `cell_m` metres).
            min_width: self.narrow_width_m.max(0.0) * DepthGrid::cell_size() / cell_m,
        };
        let grid = self.grid.clone();
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        let work = move || {
            let t = Instant::now();
            let plan = |r: &route::Route| make_plan(r, &grid, proj, speed, lock_wait_s);
            let send = |r: Result<(Plan, Option<Plan>), String>| {
                let _ = tx.send((job, r, t.elapsed().as_secs_f64() * 1000.0));
                if let Some(w) = &waker {
                    w();
                }
            };
            match route::plan(&grid, a, b, prefs) {
                Ok(r) => {
                    // The route first; the one avoiding narrow passages,
                    // which can take far longer to find, when it is there.
                    send(Ok((plan(&r), None)));
                    if let Some(alt) = route::alternative(&grid, a, b, prefs, &r) {
                        send(Ok((plan(&r), Some(plan(&alt)))));
                    }
                }
                Err(e) => send(Err(e)),
            }
        };
        self.route = RouteState::Busy;
        if self.sync {
            work();
            self.poll_route();
        } else {
            std::thread::spawn(work);
        }
    }

    fn poll_route(&mut self) {
        while let Ok((job, r, ms)) = self.rx.try_recv() {
            if job == self.job {
                let proj = self.proj;
                let w = |p: &(f64, f64)| proj.to_world(p.1, p.0);
                self.route = match r {
                    Ok((plan, alt)) => {
                        let world: Vec<[f64; 2]> = plan.path.iter().map(w).collect();
                        let wps = world.clone();
                        let alt = alt.map(|plan| Alt { world: plan.path.iter().map(w).collect(), plan, avoids: true });
                        RouteState::Done { plan, world, wps, ms, alt }
                    }
                    Err(e) => RouteState::Failed(e),
                };
                if std::mem::take(&mut self.show_route_when_done) {
                    self.tab = Tab::Route;
                    self.query.clear();
                }
            }
        }
    }

    /// A name for a clicked point: the nearest place within ~1 km, else
    /// short coordinates.
    pub(crate) fn name_for(&self, v: &View, w: [f64; 2]) -> String {
        let max = (crate::scene::TILE * 0.8) as f32;
        match self.index.nearest([w[0] as f32, w[1] as f32], max) {
            Some(p) => format!("near {}", p.name),
            None => short_pos(v, w),
        }
    }

    fn save_bookmarks(&self) {
        if let Some(p) = &self.bm_path {
            if let Err(e) = write_bookmarks(p, &self.bookmarks) {
                eprintln!("could not save bookmarks to {}: {e}", p.display());
            }
        }
    }

    /// Saved places.
    pub fn saved(&self) -> &[Bookmark] {
        &self.bookmarks
    }

    /// Saves the place at `w` under `name` (or the nearest place's name).
    pub(crate) fn save_place(&mut self, v: &View, name: Option<String>, w: [f64; 2]) {
        self.add_bookmark(v, name, w);
        self.renaming = None;
    }

    /// The saved place at `w`, if any.
    pub(crate) fn saved_at(&self, v: &View, w: [f64; 2]) -> Option<usize> {
        let (lat, lon) = v.latlon(w);
        self.bookmarks.iter().position(|b| (b.lat - lat).abs() < 1e-7 && (b.lon - lon).abs() < 1e-7)
    }

    /// Places matching `q`, nearest the view's centre first, or the position
    /// it spells: (name, kind, world point, zoom to show it at).
    pub(crate) fn find(&self, v: &View, q: &str, limit: usize) -> Vec<(String, &'static str, [f64; 2], f64)> {
        if q.trim().is_empty() {
            return Vec::new();
        }
        if let Some((lat, lon)) = geo::parse_pos(q) {
            return vec![(geo::fmt_pos(lat, lon), "Position", v.world(lat, lon), 14.0)];
        }
        let near = [v.cam.center[0] as f32, v.cam.center[1] as f32];
        self.index
            .search(q, near, limit)
            .into_iter()
            .map(|i| {
                let p = &self.index.places[i];
                let z = if p.kind == "Sea area" || p.kind == "Place" { 13.0 } else { 14.5 };
                (p.name.clone(), p.kind, [p.pos[0] as f64, p.pos[1] as f64], z)
            })
            .collect()
    }

    /// Gives saved place `i` a new name.
    pub(crate) fn rename_place(&mut self, i: usize, name: String) {
        if let Some(b) = self.bookmarks.get_mut(i) {
            b.name = name;
            self.save_bookmarks();
        }
    }

    pub fn forget_place(&mut self, i: usize) {
        if i < self.bookmarks.len() {
            self.bookmarks.remove(i);
            self.save_bookmarks();
        }
    }

    fn add_bookmark(&mut self, v: &View, name: Option<String>, w: [f64; 2]) {
        let (lat, lon) = v.latlon(w);
        let name = name.unwrap_or_else(|| match self.index.nearest([w[0] as f32, w[1] as f32], (crate::scene::TILE * 0.8) as f32) {
            Some(p) => p.name.clone(),
            None => format!("Position {}", self.bookmarks.len() + 1),
        });
        self.bookmarks.push(Bookmark { name, lat, lon });
        self.renaming = Some(self.bookmarks.len() - 1);
        self.save_bookmarks();
    }

    /// Builds the UI for one frame. Returns true if the camera moved.
    pub fn show(&mut self, ctx: &egui::Context, v: &mut View) -> bool {
        self.poll_route();
        if self.night != Some(*v.night) {
            apply_theme(ctx, *v.night);
            self.night = Some(*v.night);
        }
        let before = (v.cam.center, v.cam.scale);

        // "/" or Cmd/Ctrl+F focuses the search box (and shows the panel).
        if !ctx.wants_keyboard_input()
            && ctx.input(|i| i.key_pressed(Key::Slash) || (i.modifiers.command && i.key_pressed(Key::F)))
        {
            self.focus_search = true;
            self.panel_open = true;
        }

        self.paint_overlay(ctx, v);
        if self.panel_open {
            self.panel(ctx, v);
        } else {
            egui::Area::new(egui::Id::new("panel_show")).fixed_pos(Pos2::new(EDGE, EDGE)).show(ctx, |ui| {
                if float_button(ui, "Show panel (/ to search)", false, icon_panel).clicked() {
                    self.panel_open = true;
                }
            });
        }
        self.toolbar(ctx, v);
        self.map_controls(ctx, v);

        if self.settings_open {
            self.settings_card(ctx);
        }

        self.menu_ui(ctx, v);
        self.save_settings(ctx, *v.night);
        before != (v.cam.center, v.cam.scale)
    }

    /// Picks the panel's tab by name (`route`, `saved`, `chart`); false if unknown.
    /// Sets the route's A or B (`which`) to `m` from Saved or search, or
    /// clears it if it is already there. The Route tab is shown once the
    /// route has been planned, so you can pick the other end first.
    fn toggle_end(&mut self, which: char, m: Marker) {
        let slot = if which == 'A' { &mut self.a } else { &mut self.b };
        if is_at(slot, m.world) {
            *slot = None;
        } else {
            *slot = Some(m);
            self.show_route_when_done = true;
        }
        self.request_route();
    }

    /// Panel width, and Settings opened at a tab (`chart`, `routing`,
    /// `display`) (headless runs). False if the tab is unknown.
    pub fn set_panel(&mut self, width: Option<f32>, settings: Option<&str>) -> bool {
        if let Some(w) = width {
            self.panel_w = w.clamp(PANEL_MIN, PANEL_MAX);
        }
        let Some(t) = settings else { return true };
        self.settings_tab = match t {
            "chart" => SetTab::Chart,
            "routing" => SetTab::Routing,
            "display" => SetTab::Display,
            _ => return false,
        };
        self.settings_open = true;
        true
    }

    pub fn set_tab(&mut self, name: &str) -> bool {
        self.tab = match name {
            "route" => Tab::Route,
            "saved" => Tab::Saved,
            _ => return false,
        };
        true
    }

    /// The panel down the left side: search, tabs, and the tab's content,
    /// which scrolls inside a panel that always fits the window.
    fn panel(&mut self, ctx: &egui::Context, v: &mut View) {
        let screen = ctx.screen_rect();
        let h = (screen.height() - 2.0 * EDGE).max(240.0);
        // Never wider than leaves some chart beside it.
        let max_w = PANEL_MAX.min(screen.width() - 120.0).max(PANEL_MIN);
        self.panel_w = self.panel_w.clamp(PANEL_MIN, max_w);
        egui::Area::new(egui::Id::new("panel")).fixed_pos(Pos2::new(EDGE, EDGE)).show(ctx, |ui| {
            let frame = egui::Frame::window(ui.style()).corner_radius(12).inner_margin(12).show(ui, |ui| {
                // Frame: 12 px margin and 1 px stroke on each side.
                // Height: as tall as the content, at most the window. An Area
                // offers its content only last frame's size, so widen that to
                // the window or the panel could never grow.
                ui.set_width(self.panel_w - 26.0);
                ui.set_max_height(h - 26.0);
                let top = ui.cursor().top();
                ui.horizontal(|ui| {
                    self.search_box(ui, v);
                    if icon_button(ui, Vec2::splat(36.0), "Hide panel", false, icon_chevron_left).clicked() {
                        self.panel_open = false;
                    }
                });
                ui.add_space(4.0);
                let labels = ["Route", "Saved"];
                let tabs = [Tab::Route, Tab::Saved];
                let searching = !self.query.trim().is_empty();
                let sel = (!searching).then(|| tabs.iter().position(|t| *t == self.tab).unwrap_or(0));
                if let Some(i) = segmented(ui, "tabs", &labels, &["", ""], sel, true) {
                    self.tab = tabs[i];
                    self.show_route_when_done = false;
                    self.query.clear();
                }
                ui.add_space(6.0);
                let rest = (h - 26.0 - (ui.cursor().top() - top)).max(60.0);
                egui::ScrollArea::vertical().id_salt("panel_scroll").max_height(rest).auto_shrink([false, true]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    if searching {
                        self.results_ui(ui, v);
                    } else {
                        match self.tab {
                            Tab::Route => self.route_ui(ui, v),
                            Tab::Saved => self.saved_ui(ui, v),
                        }
                    }
                });
            });

            // Drag the right edge to resize; double-click it for the default width.
            let r = frame.response.rect;
            self.panel_right = r.right();
            let edge = Rect::from_x_y_ranges(r.right() - 7.0..=r.right(), r.top() + 12.0..=r.bottom() - 12.0);
            let grip = ui.interact(edge, egui::Id::new("panel_resize"), egui::Sense::click_and_drag());
            if grip.hovered() || grip.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                let x = r.right() - 3.5;
                let y = r.center().y;
                let col = pal(ui).border;
                ui.painter().line_segment([Pos2::new(x, y - 20.0), Pos2::new(x, y + 20.0)], Stroke::new(3.0_f32, col));
            }
            if grip.dragged() {
                self.panel_w = (self.panel_w + grip.drag_delta().x).clamp(PANEL_MIN, max_w);
            }
            if grip.double_clicked() {
                self.panel_w = DEFAULTS.panel_w;
            }
        });
    }

    fn search_box(&mut self, ui: &mut egui::Ui, v: &mut View) {
        let id = egui::Id::new("search");
        let p = pal(ui);
        let w = ui.available_width() - 36.0 - ui.spacing().item_spacing.x;
        let resp = field_frame(ui)
            .show(ui, |ui| {
                ui.set_width(w - 22.0);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
                    icon_search(ui.painter(), r, p.weak);
                    let has = !self.query.is_empty();
                    let edit = egui::TextEdit::singleline(&mut self.query)
                        .id(id)
                        .frame(false)
                        .margin(egui::Margin::ZERO)
                        .hint_text("Search places or a position")
                        .desired_width(ui.available_width() - 26.0);
                    let resp = ui.add(edit);
                    if has {
                        if icon_button(ui, Vec2::splat(18.0), "Clear search", false, icon_close).clicked() {
                            self.query.clear();
                        }
                    } else {
                        key_hint(ui, "/");
                    }
                    resp
                })
                .inner
            })
            .inner;
        if std::mem::take(&mut self.focus_search) {
            resp.request_focus();
        }
        if self.query != self.results_for {
            self.results_for = self.query.clone();
            self.coord_hit = geo::parse_pos(&self.query);
            let near = [v.cam.center[0] as f32, v.cam.center[1] as f32];
            self.results = if self.coord_hit.is_some() { Vec::new() } else { self.index.search(&self.query, near, 30) };
            self.sel = 0;
        }
        let n = self.results.len() + self.coord_hit.is_some() as usize;
        if resp.has_focus() && n > 0 {
            ui.input(|i| {
                if i.key_pressed(Key::ArrowDown) {
                    self.sel = (self.sel + 1).min(n - 1);
                }
                if i.key_pressed(Key::ArrowUp) {
                    self.sel = self.sel.saturating_sub(1);
                }
            });
        }
        let focused = resp.has_focus() || resp.lost_focus();
        self.search_enter = focused && ui.input(|i| i.key_pressed(Key::Enter));
    }

    /// Search results, shown in place of the tab while the search box has text.
    fn results_ui(&mut self, ui: &mut egui::Ui, v: &mut View) {
        let n = self.results.len() + self.coord_hit.is_some() as usize;
        if n == 0 {
            ui.weak("No matches");
            return;
        }
        let enter = std::mem::take(&mut self.search_enter);
        let mut pick: Option<(Marker, f64)> = None;
        let mut action: Option<(Marker, char)> = None;
        ui.spacing_mut().item_spacing.y = 2.0;
        let mut row = 0usize;
        if let Some((lat, lon)) = self.coord_hit {
            let m = Marker { name: geo::fmt_pos(lat, lon), world: v.world(lat, lon) };
            let ends = (is_at(&self.a, m.world), is_at(&self.b, m.world));
            let r = result_row(ui, &m.name, "Position", self.sel == row, &mut action, &m, ends);
            if r.clicked() || (enter && self.sel == row) {
                pick = Some((m.clone(), 14.0));
            }
            row += 1;
        }
        let here = v.latlon(v.cam.center);
        for &i in &self.results {
            let p = &self.index.places[i];
            let w = [p.pos[0] as f64, p.pos[1] as f64];
            let d = geo::distance_nm(here, v.latlon(w));
            let sub = format!("{} · {}", p.kind, fmt_nm(d));
            let m = Marker { name: p.name.clone(), world: w };
            let ends = (is_at(&self.a, w), is_at(&self.b, w));
            let r = result_row(ui, &p.name, &sub, self.sel == row, &mut action, &m, ends);
            if r.clicked() || (enter && self.sel == row) {
                let z = if p.kind == "Sea area" || p.kind == "Place" { 13.0 } else { 14.5 };
                pick = Some((m, z));
            }
            row += 1;
        }
        if let Some((m, z)) = pick {
            v.fly_to(m.world, z);
            self.highlight = Some(m);
            ui.memory_mut(|mem| mem.surrender_focus(egui::Id::new("search")));
        }
        if let Some((m, what)) = action {
            match what {
                'A' | 'B' => self.toggle_end(what, m),
                _ => {
                    let w = m.world;
                    self.add_bookmark(v, Some(m.name), w);
                    self.renaming = None;
                }
            }
        }
    }

    fn saved_ui(&mut self, ui: &mut egui::Ui, v: &mut View) {
        let p = pal(ui);
        let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), egui::Sense::click());
        let painter = ui.painter();
        if resp.hovered() {
            painter.rect_filled(r, 8.0, p.track.gamma_multiply(0.5));
        }
        let pts = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
        painter.extend(egui::Shape::dashed_line(&pts, Stroke::new(1.0_f32, p.border), 5.0, 4.0));
        painter.text(r.center(), Align2::CENTER_CENTER, "+  Save view centre", FontId::proportional(13.5), p.accent);
        if resp.on_hover_text("Save the point in the middle of the chart").clicked() {
            let c = v.cam.center;
            self.add_bookmark(v, None, c);
        }
        if self.bookmarks.is_empty() {
            ui.weak("No saved positions yet.");
        }

        let mut remove = None;
        let mut changed = false;
        let mut set: Option<(Marker, char)> = None;
        let mut copy = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        for (i, bm) in self.bookmarks.iter_mut().enumerate() {
            let w = crate::lonlat_to_world(v.scene, bm.lon, bm.lat);
            ui.horizontal(|ui| {
                ui.set_min_height(48.0);
                let (sr, _) = ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::hover());
                star(ui.painter(), sr.center(), 7.5, BM_COL, Stroke::new(1.0_f32, Color32::from_black_alpha(160)));
                let text_w = ui.available_width() - 3.0 * 28.0 - 3.0 * ui.spacing().item_spacing.x;
                ui.vertical(|ui| {
                    ui.set_width(text_w);
                    ui.spacing_mut().item_spacing.y = 1.0;
                    if self.renaming == Some(i) {
                        let r = ui.add(egui::TextEdit::singleline(&mut bm.name).desired_width(text_w));
                        if !r.has_focus() && !r.lost_focus() && !r.changed() {
                            r.request_focus();
                        }
                        if r.lost_focus() {
                            self.renaming = None;
                            changed = true;
                        }
                    } else {
                        let r = ui
                            .add(egui::Label::new(RichText::new(&bm.name).strong()).sense(egui::Sense::click()).truncate())
                            .on_hover_text("Click to go there, double-click to rename");
                        if r.double_clicked() {
                            self.renaming = Some(i);
                        } else if r.clicked() {
                            v.fly_to(w, 13.0);
                        }
                    }
                    ui.label(RichText::new(geo::fmt_pos(bm.lat, bm.lon)).small().color(p.weak));
                });
                let m = Marker { name: bm.name.clone(), world: w };
                if pill(ui, "A", A_COL, "Route from here", is_at(&self.a, w)).clicked() {
                    set = Some((m.clone(), 'A'));
                }
                if pill(ui, "B", B_COL, "Route to here", is_at(&self.b, w)).clicked() {
                    set = Some((m, 'B'));
                }
                let more = icon_button(ui, Vec2::splat(28.0), "More", false, icon_dots);
                let pid = ui.id().with(("bm_menu", i));
                if more.clicked() {
                    ui.memory_mut(|mem| mem.toggle_popup(pid));
                }
                egui::popup_below_widget(ui, pid, &more, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                    ui.set_min_width(140.0);
                    if ui.button("Rename").clicked() {
                        self.renaming = Some(i);
                    }
                    if ui.button("Copy position").clicked() {
                        copy = Some(geo::fmt_pos(bm.lat, bm.lon));
                    }
                    if ui.button(RichText::new("Delete").color(B_COL)).clicked() {
                        remove = Some(i);
                    }
                });
            });
            let y = ui.cursor().top();
            let x = ui.min_rect().x_range();
            ui.painter().hline(x, y, Stroke::new(1.0_f32, p.border.gamma_multiply(0.5)));
        }
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.add_space(8.0);
        ui.label(RichText::new("Right-click the chart to save any point. Double-click a name to rename it.").small().color(p.weak));
        if let Some(t) = copy {
            ui.ctx().copy_text(t);
        }
        if let Some(i) = remove {
            self.bookmarks.remove(i);
            self.renaming = None;
            changed = true;
        }
        if changed {
            self.save_bookmarks();
        }
        if let Some((m, w)) = set {
            self.toggle_end(w, m);
        }
    }

    /// Settings › Chart: the chart and style in use, the folders they come
    /// from, and the debug grid.
    fn chart_ui(&mut self, ui: &mut egui::Ui) {
        let busy = self.loading();
        section(ui, "Chart");
        let shown = self.chart_loading.unwrap_or(self.chart_sel);
        if let Some(i) = combo(ui, "chart_pick", &self.charts, shown, busy, self.chart_loading.is_some(), "C: next chart") {
            self.chart_request = Some(i);
        }
        ui.add_space(4.0);
        section(ui, "Style");
        let shown = self.style_loading.unwrap_or(self.style_sel);
        let tip = "How the chart is drawn. Mapbox GL styles need their sprite sheets; S-101 uses the IHO catalogue.";
        if let Some(i) = combo(ui, "style_pick", &self.styles, shown, busy, self.style_loading.is_some(), tip) {
            self.style_request = Some(i);
        }
        if let Some(e) = &self.chart_error {
            warning(ui, e, ui.visuals().dark_mode);
        }
        ui.label(RichText::new("C cycles charts.").small().color(pal(ui).weak));

        ui.add_space(6.0);
        section(ui, "Folders");
        card(ui, |ui| {
            let tip = "Folder with .mbtiles files or tile folders. Automatic: data/ next to the program.";
            self.folders_changed |= folder_row(ui, "Charts", tip, &mut self.charts_dir, busy);
            let tip = "Folder with Mapbox GL style .json files; their sprites go in symbols/sprites beside it. Automatic: style/ next to the charts or the program.";
            self.folders_changed |= folder_row(ui, "Styles", tip, &mut self.styles_dir, busy);
        });
        if let Some(n) = &self.folder_note {
            warning(ui, n, ui.visuals().dark_mode);
        }

        ui.add_space(6.0);
        section(ui, "Debug");
        ui.checkbox(&mut self.debug_grid, "Show routing grid").on_hover_text(
            "Shades the planner's depth grid: red too shallow, green waterway,\nblue lock chamber, amber blocked cell with charted water inside.",
        );
    }

    fn route_ui(&mut self, ui: &mut egui::Ui, v: &mut View) {
        let mut replan = false;
        let p = pal(ui);

        // From / To, with the swap button beside both.
        ui.horizontal(|ui| {
            let field_w = ui.available_width() - 32.0 - ui.spacing().item_spacing.x;
            ui.vertical(|ui| {
                ui.set_width(field_w);
                ui.spacing_mut().item_spacing.y = 6.0;
                for i in 0..2 {
                    self.ab_field(ui, v, i, &mut replan);
                }
            });
            let (r, resp) = ui.allocate_exact_size(Vec2::new(32.0, 76.0), egui::Sense::click());
            let enabled = self.a.is_some() || self.b.is_some();
            let fill = if resp.hovered() && enabled { p.track } else { Color32::TRANSPARENT };
            ui.painter().rect(r, 8.0, fill, Stroke::new(1.0_f32, p.border), egui::StrokeKind::Inside);
            icon_swap(ui.painter(), Rect::from_center_size(r.center(), Vec2::splat(16.0)), if enabled { p.text } else { p.weak });
            if resp.on_hover_text("Swap start and destination").clicked() && enabled {
                std::mem::swap(&mut self.a, &mut self.b);
                replan = true;
            }
        });

        // Presets, then the two settings everyone needs.
        section(ui, "Prefer");
        let tips = [
            "Shortest path through water deep enough: no shore margin, no fairway or depth preference.",
            "Keeps off shallow banks and away from shore, prefers fairways a little (the defaults).",
            "Sticks to charted fairways and recommended tracks where it can.",
        ];
        let names: Vec<&str> = PRESETS.iter().map(|p| p.name).collect();
        if let Some(i) = segmented(ui, "presets", &names, &tips, self.preset(), false) {
            let pr = &PRESETS[i];
            self.pref_depth = pr.pref_depth;
            self.shore_m = pr.shore_m;
            self.fairway_pct = pr.fairway_pct;
            if pr.fairway_pct > 0.0 {
                self.use_areas = true;
                self.use_tracks = true;
            }
            replan = true;
        }
        // Min depth, speed and the finer routing options are in Settings.
        if replan {
            self.request_route();
        }
        ui.add_space(4.0);
        self.route_result_ui(ui, v);
    }

    /// One of the From / To fields: shows the marker's name, and searches
    /// places (or reads a position) as you type.
    fn ab_field(&mut self, ui: &mut egui::Ui, v: &mut View, i: usize, replan: &mut bool) {
        let (letter, col) = if i == 0 { ("A", A_COL) } else { ("B", B_COL) };
        let id = egui::Id::new(("ab_field", i));
        let p = pal(ui);
        if !ui.memory(|m| m.has_focus(id)) && self.ab_edit != Some(i) {
            let slot = if i == 0 { &self.a } else { &self.b };
            self.ab_text[i] = slot.as_ref().map(|m| m.name.clone()).unwrap_or_default();
        }
        let set = if i == 0 { self.a.is_some() } else { self.b.is_some() };
        let mut clear = false;
        let resp = field_frame(ui)
            .inner_margin(egui::Margin::symmetric(8, 7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    dot(ui, letter, col);
                    let hint = if i == 0 { "Start: a place, or right-click the chart" } else { "Destination" };
                    let edit = egui::TextEdit::singleline(&mut self.ab_text[i])
                        .id(id)
                        .frame(false)
                        .margin(egui::Margin::ZERO)
                        .hint_text(hint)
                        .desired_width(ui.available_width() - if set { 24.0 } else { 0.0 });
                    let r = ui.add(edit);
                    if set {
                        let tip = if i == 0 { "Clear start" } else { "Clear destination" };
                        clear = icon_button(ui, Vec2::splat(18.0), tip, false, icon_close).clicked();
                    }
                    r
                })
                .inner
            })
            .inner;
        if let Some(m) = (if i == 0 { &self.a } else { &self.b }).as_ref().filter(|_| !resp.has_focus()) {
            resp.clone().on_hover_text(v.pos_text(m.world));
        }
        if clear {
            *(if i == 0 { &mut self.a } else { &mut self.b }) = None;
            self.ab_text[i].clear();
            *replan = true;
            return;
        }

        // Typing: look up places for the dropdown.
        if resp.has_focus() {
            self.ab_edit = Some(i);
            if self.ab_for != self.ab_text[i] {
                self.ab_for = self.ab_text[i].clone();
                self.ab_coord = geo::parse_pos(&self.ab_for);
                let near = [v.cam.center[0] as f32, v.cam.center[1] as f32];
                self.ab_results = if self.ab_coord.is_some() { Vec::new() } else { self.index.search(&self.ab_for, near, 8) };
                self.ab_sel = 0;
            }
        }
        if self.ab_edit != Some(i) {
            return;
        }
        let typed = {
            let slot = if i == 0 { &self.a } else { &self.b };
            let t = self.ab_text[i].trim();
            !t.is_empty() && slot.as_ref().is_none_or(|m| m.name != t)
        };
        let n = self.ab_results.len() + self.ab_coord.is_some() as usize;
        if resp.has_focus() && n > 0 {
            ui.input(|inp| {
                if inp.key_pressed(Key::ArrowDown) {
                    self.ab_sel = (self.ab_sel + 1).min(n - 1);
                }
                if inp.key_pressed(Key::ArrowUp) {
                    self.ab_sel = self.ab_sel.saturating_sub(1);
                }
            });
        }
        let enter = resp.lost_focus() && ui.input(|inp| inp.key_pressed(Key::Enter));
        let mut pick: Option<Marker> = None;
        if typed && n > 0 {
            egui::Frame::default()
                .fill(p.thumb)
                .stroke(Stroke::new(1.0_f32, p.border))
                .corner_radius(8)
                .inner_margin(4)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let mut row = 0;
                    let mut cands: Vec<(Marker, String)> = Vec::new();
                    if let Some((lat, lon)) = self.ab_coord {
                        cands.push((Marker { name: geo::fmt_pos(lat, lon), world: v.world(lat, lon) }, "Position".into()));
                    }
                    for &k in &self.ab_results {
                        let pl = &self.index.places[k];
                        cands.push((Marker { name: pl.name.clone(), world: [pl.pos[0] as f64, pl.pos[1] as f64] }, pl.kind.to_string()));
                    }
                    for (m, kind) in cands {
                        let on = row == self.ab_sel;
                        let (r, rr) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 26.0), egui::Sense::click());
                        if on || rr.hovered() {
                            ui.painter().rect_filled(r, 6.0, if on { ui.visuals().selection.bg_fill } else { p.track });
                        }
                        let tc = if on { ui.visuals().selection.stroke.color } else { p.strong };
                        let clip = ui.painter().with_clip_rect(r.shrink(2.0));
                        clip.text(r.left_center() + Vec2::new(8.0, 0.0), Align2::LEFT_CENTER, &m.name, FontId::proportional(13.0), tc);
                        clip.text(r.right_center() - Vec2::new(8.0, 0.0), Align2::RIGHT_CENTER, &kind, FontId::proportional(11.0), p.weak);
                        if rr.clicked() || (enter && on) {
                            pick = Some(m);
                        }
                        row += 1;
                    }
                });
        } else if typed && n == 0 {
            ui.label(RichText::new("No matching places").small().color(p.weak));
        }
        if let Some(m) = pick {
            self.ab_text[i] = m.name.clone();
            *(if i == 0 { &mut self.a } else { &mut self.b }) = Some(m);
            self.ab_edit = None;
            ui.memory_mut(|mem| mem.surrender_focus(id));
            *replan = true;
            return;
        }
        // Done editing once focus is gone and no click is under way
        // (a click on the dropdown lands after the field loses focus).
        if !resp.has_focus() && !ui.input(|inp| inp.pointer.any_down() || inp.pointer.any_released()) {
            self.ab_edit = None;
            if self.ab_text[i].trim().is_empty() {
                let slot = if i == 0 { &mut self.a } else { &mut self.b };
                if slot.take().is_some() {
                    *replan = true;
                }
            }
        }
    }

    /// Sliders and switches under "Advanced options". True to plan again.
    fn advanced_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let mut replan = false;
        let done = |r: &egui::Response| r.drag_stopped() || (r.changed() && !r.dragged());
        ui.spacing_mut().item_spacing.y = 6.0;
        // Labels beside the controls when there is room, above them when
        // not; sliders take whatever width is left, so nothing overflows.
        let avail = ui.available_width();
        let gap = ui.spacing().item_spacing.x;
        let label_w = if avail >= 280.0 { 118.0 } else { 0.0 };
        let beside = if label_w > 0.0 { label_w + gap } else { 0.0 };
        // A slider's value box takes about 64 px.
        ui.spacing_mut().slider_width = (avail - beside - 64.0 - gap).max(60.0);
        let row = |ui: &mut egui::Ui, label: &str, add: &mut dyn FnMut(&mut egui::Ui)| {
            if label_w > 0.0 {
                ui.horizontal(|ui| {
                    let h = ui.spacing().interact_size.y;
                    ui.allocate_ui_with_layout(Vec2::new(label_w, h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.set_width(label_w);
                        ui.add(egui::Label::new(label).truncate());
                    });
                    add(ui);
                });
            } else {
                ui.label(label);
                add(ui);
            }
        };
        row(ui, "Prefer depth", &mut |ui| {
            let r = ui.add(egui::Slider::new(&mut self.pref_depth, 0.0..=20.0).step_by(0.5).suffix(" m")).on_hover_text(
                "Water charted shallower than this (but at least Min depth) costs more:\n\
                 up to 50 % more at Min depth, fading out at this depth. Keeps the route\n\
                 off shallow banks and corners when deeper water is close by.\n\
                 At or below Min depth: off.",
            );
            replan |= done(&r);
        });
        row(ui, "Keep from shore", &mut |ui| {
            let r = ui.add(egui::Slider::new(&mut self.shore_m, 0.0..=300.0).step_by(5.0).suffix(" m")).on_hover_text(
                "Water closer than this to land or too-shallow water costs more, the closer the more.\n\
                 0 m: no margin. Narrow channels are still used when there is no other way.",
            );
            replan |= done(&r);
        });
        row(ui, "Prefer fairways", &mut |ui| {
            let r = ui.add(egui::Slider::new(&mut self.fairway_pct, 0.0..=50.0).step_by(5.0).suffix(" %")).on_hover_text(
                "How much cheaper charted waterways are than other water.\n\
                 Higher sticks to them more closely (and steps between them more sharply);\n\
                 0 % with 0 m from shore gives the shortest path.",
            );
            replan |= done(&r);
        });
        // The two waterway checkboxes: on one line if they fit, else stacked.
        let one_line = avail - beside >= 250.0;
        ui.horizontal(|ui| {
            ui.add_space(beside);
            let layout = if one_line { egui::Layout::left_to_right(egui::Align::Center) } else { egui::Layout::top_down(egui::Align::Min) };
            ui.with_layout(layout, |ui| {
                replan |= ui.checkbox(&mut self.use_areas, "Fairway areas").on_hover_text("Charted fairways (FAIRWY).").changed();
                replan |= ui
                    .checkbox(&mut self.use_tracks, "Tracks & routes")
                    .on_hover_text("~40 m either side of recommended tracks, navigation lines and deep-water routes,\nand the area of two-way route parts.")
                    .changed();
            });
        });
        row(ui, "Corner smoothing", &mut |ui| {
            let r = ui.add(egui::Slider::new(&mut self.smooth_pct, 0.0..=20.0).step_by(1.0).suffix(" %")).on_hover_text(
                "Straightening may cut a corner if that costs at most this much more\n\
                 than the stretch it replaces. Higher: fewer legs and kinks, a little\n\
                 less time on fairways.",
            );
            replan |= done(&r);
        });
        row(ui, "Lock wait", &mut |ui| {
            let r = ui.add(egui::DragValue::new(&mut self.lock_wait_min).range(0.0..=600.0).suffix(" min")).on_hover_text(
                "Added to the time per lock, and counted in choosing the route\n(as the distance you would sail meanwhile).",
            );
            replan |= done(&r);
        });
        ui.horizontal(|ui| {
            ui.label("Narrow passages from");
            let r = ui.add(egui::DragValue::new(&mut self.narrow_width_m).range(0.0..=50.0).speed(0.1).suffix(" m")).on_hover_text(
                "Passages narrower than the ~10 m planning grid can see (canals, gaps between\n\
                 skerries) are checked against the chart's own outlines, which gives their real\n\
                 width, and used if at least this wide (0 m: any width). A route through one\n\
                 says so, and the route avoiding them is offered beside it.",
            );
            replan |= done(&r);
        });
        replan
    }

    fn route_result_ui(&mut self, ui: &mut egui::Ui, v: &mut View) {
        let p = pal(ui);
        let card = egui::Frame::default()
            .fill(ROUTE.linear_multiply(if *v.night { 0.12 } else { 0.05 }))
            .stroke(Stroke::new(1.0_f32, ROUTE.linear_multiply(0.25)))
            .corner_radius(10)
            .inner_margin(12);
        let mut fit_route = None;
        let mut clear = false;
        let mut swap = false;
        match &self.route {
            RouteState::Idle => {
                ui.label(RichText::new("Set a start and a destination to plan a route through water.").color(p.weak));
            }
            RouteState::Busy => {
                card.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Planning…");
                    });
                });
            }
            RouteState::Failed(e) => {
                card.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.colored_label(B_COL, e);
                    if let (Some(a), Some(b)) = (&self.a, &self.b) {
                        let d = geo::distance_nm(v.latlon(a.world), v.latlon(b.world));
                        ui.label(RichText::new(format!("Straight line: {}", fmt_nm(d))).color(p.weak));
                    }
                });
            }
            RouteState::Done { plan, world, wps, ms, alt } => {
                let legs = legs(v, wps);
                card.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 8.0;
                    let nm = plan.distance_m / 1852.0;
                    let total_h = (plan.sail_s + plan.wait_s) / 3600.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        ui.label(RichText::new(fmt_nm(nm)).size(22.0).strong().color(p.strong));
                        ui.label(RichText::new(fmt_duration(total_h)).size(15.0).color(p.text));
                    });
                    let waits = if plan.wait_s > 0.0 {
                        format!(" · {} under way + {} waiting", fmt_duration(plan.sail_s / 3600.0), fmt_duration(plan.wait_s / 3600.0))
                    } else {
                        String::new()
                    };
                    let fair = if plan.distance_m > 0.0 { plan.fairway_m / plan.distance_m * 100.0 } else { 0.0 };
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{} legs · {:.0}% on fairways · at {:.1} kn{waits}", legs.len(), fair, self.speed_kn)).color(p.weak),
                        )
                        .wrap(),
                    )
                    .on_hover_text(format!("Planned in {ms:.0} ms"));
                    for l in &plan.locks {
                        let r = ui
                            .horizontal(|ui| {
                                let (r, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                                icon_lock(ui.painter(), r, p.text);
                                ui.add(egui::Label::new(format!("{}: lock, about {:.0} min", l.name, l.wait_s / 60.0)).sense(egui::Sense::click()).truncate())
                            })
                            .inner;
                        if r.on_hover_text("Show on chart").clicked() {
                            let w = self.proj.to_world(l.lon, l.lat);
                            fit_route = Some((Some(w), None));
                        }
                    }
                    for w in &plan.warnings {
                        warning(ui, w, *v.night);
                    }
                    // The other route (drawn thin on the chart).
                    if let Some(alt) = alt {
                        let what = if alt.avoids { "Avoiding narrow passages" } else { "Through narrow passages" };
                        let (nm, h) = (alt.plan.distance_m / 1852.0, (alt.plan.sail_s + alt.plan.wait_s) / 3600.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(format!("{what}: {} · {}", fmt_nm(nm), fmt_duration(h))).color(p.text));
                            if ui.button("Use this route").on_hover_text("The thin line on the chart").clicked() {
                                swap = true;
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        let fit = egui::Button::new(RichText::new("Fit route").color(Color32::WHITE).strong()).fill(ROUTE).min_size(Vec2::new(0.0, 30.0));
                        if ui.add(fit).clicked() {
                            fit_route = Some((None, Some(world.clone())));
                        }
                        if ui.add(egui::Button::new("Clear").min_size(Vec2::new(0.0, 30.0))).on_hover_text("Clear start and destination").clicked() {
                            clear = true;
                        }
                    });
                });
                if !legs.is_empty() {
                    ui.add_space(4.0);
                    let title = RichText::new(format!("LEGS ({})", legs.len())).size(11.0).strong().color(p.weak);
                    egui::CollapsingHeader::new(title).id_salt("legs").default_open(false).show_unindented(ui, |ui| {
                        let col_w = (ui.available_width() - 2.0 * 16.0) / 3.0;
                        egui::Grid::new("legs_grid").striped(true).num_columns(3).min_col_width(col_w).spacing([16.0, 6.0]).show(ui, |ui| {
                            for (i, (brg, d)) in legs.iter().enumerate() {
                                ui.label(RichText::new(format!("{}", i + 1)).color(p.weak));
                                ui.label(format!("{:03.0}°T", brg));
                                ui.label(fmt_nm(*d));
                                ui.end_row();
                            }
                        });
                    });
                }
            }
        }
        match fit_route {
            Some((Some(w), _)) => v.fly_to(w, 15.0),
            Some((None, Some(pts))) => fit(v, &pts),
            _ => {}
        }
        if swap {
            if let RouteState::Done { plan, world, wps, alt: Some(alt), .. } = &mut self.route {
                std::mem::swap(plan, &mut alt.plan);
                std::mem::swap(world, &mut alt.world);
                *wps = world.clone();
                alt.avoids = !alt.avoids;
            }
        }
        if clear {
            self.a = None;
            self.b = None;
            self.request_route();
        }
    }

    /// Top right: day/night and Settings (and a note while a chart loads).
    fn toolbar(&mut self, ctx: &egui::Context, v: &mut View) {
        egui::Area::new(egui::Id::new("toolbar")).anchor(Align2::RIGHT_TOP, Vec2::new(-EDGE, EDGE)).show(ctx, |ui| {
            ui.horizontal(|ui| {
                // While a chart or style loads (e.g. after C), say so.
                if self.loading() {
                    let p = pal(ui);
                    egui::Frame::default()
                        .fill(p.thumb)
                        .corner_radius(8)
                        .shadow(ui.visuals().popup_shadow)
                        .inner_margin(egui::Margin::symmetric(12, 9))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add(egui::Spinner::new().size(14.0));
                                let what = if self.chart_loading.is_some() { "Loading chart…" } else { "Loading style…" };
                                ui.label(RichText::new(what).color(p.text));
                            });
                        });
                }
                let night = *v.night;
                let tip = if night { "Day colours (N)" } else { "Night colours (N)" };
                if float_button(ui, tip, false, if night { icon_sun } else { icon_moon }).clicked() {
                    *v.night = !night;
                    ui.ctx().request_repaint();
                }
                if float_button(ui, "Settings", self.settings_open, icon_gear).clicked() {
                    self.settings_open = !self.settings_open;
                }
            });
        });
    }

    /// Zoom buttons (bottom right) and the scale / position / zoom readout
    /// (bottom left, beside the panel).
    fn map_controls(&mut self, ctx: &egui::Context, v: &mut View) {
        egui::Area::new(egui::Id::new("zoom")).anchor(Align2::RIGHT_BOTTOM, Vec2::new(-EDGE, -EDGE)).show(ctx, |ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::new(36.0, 72.0), egui::Sense::hover());
            let p = pal(ui);
            ui.painter().add(ui.visuals().popup_shadow.as_shape(r, 8));
            ui.painter().rect_filled(r, 8.0, p.thumb);
            let mid = [v.vp[0] / 2.0, v.vp[1] / 2.0];
            for (k, tip, f) in [(0.0, "Zoom in (+)", 2.0), (36.0, "Zoom out (−)", 0.5)] {
                let br = Rect::from_min_size(r.min + Vec2::new(0.0, k), Vec2::splat(36.0));
                let resp = ui.interact(br, ui.id().with(("zoom", k as i32)), egui::Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(br.shrink(2.0), 6.0, p.track);
                }
                let c = br.center();
                let s = Stroke::new(1.8_f32, p.text);
                ui.painter().line_segment([c - Vec2::new(6.0, 0.0), c + Vec2::new(6.0, 0.0)], s);
                if f > 1.0 {
                    ui.painter().line_segment([c - Vec2::new(0.0, 6.0), c + Vec2::new(0.0, 6.0)], s);
                }
                if resp.on_hover_text(tip).clicked() {
                    v.cam.zoom_at(f, mid, v.vp);
                }
            }
            ui.painter().hline(r.x_range().shrink(6.0), r.center().y, Stroke::new(1.0_f32, p.border.gamma_multiply(0.5)));
        });

        let left = if self.panel_open { self.panel_right + EDGE } else { EDGE };
        egui::Area::new(egui::Id::new("status"))
            .anchor(Align2::LEFT_BOTTOM, Vec2::new(left, -EDGE))
            .interactable(false)
            .show(ctx, |ui| {
                let p = pal(ui);
                egui::Frame::default()
                    .fill(p.thumb.gamma_multiply(0.92))
                    .corner_radius(6)
                    .shadow(ui.visuals().popup_shadow)
                    .inner_margin(egui::Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let small = |s: String| RichText::new(s).size(12.0).color(p.text);
                            if let Some((px, text)) = scale_bar(v) {
                                let (r, _) = ui.allocate_exact_size(Vec2::new(px, 10.0), egui::Sense::hover());
                                let s = Stroke::new(1.5_f32, p.text);
                                ui.painter().line(vec![r.left_top(), r.left_bottom(), r.right_bottom(), r.right_top()], s);
                                ui.label(small(text));
                                ui.label(RichText::new("|").size(12.0).color(p.border));
                            }
                            // The view centre, not the pointer: following the
                            // pointer would need a redraw on every mouse move.
                            ui.label(small(format!("Centre {}", v.pos_text(v.cam.center))));
                            ui.label(RichText::new("|").size(12.0).color(p.border));
                            ui.label(small(format!("z {:.1}", v.cam.zoom())));
                        });
                    });
            });
    }

    /// Settings: a card under the gear, styled like the panel, as tall as
    /// its content (at most the window) and scrolling inside.
    fn settings_card(&mut self, ctx: &egui::Context) {
        const W: f32 = 340.0;
        let top = EDGE + 46.0;
        let h = (ctx.screen_rect().height() - top - EDGE).max(200.0);
        egui::Area::new(egui::Id::new("settings")).anchor(Align2::RIGHT_TOP, Vec2::new(-EDGE, top)).show(ctx, |ui| {
            egui::Frame::window(ui.style()).corner_radius(12).inner_margin(12).show(ui, |ui| {
                ui.set_width(W - 26.0);
                ui.set_max_height(h - 26.0);
                let start = ui.cursor().top();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Settings").size(16.0).strong().color(pal(ui).strong));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, Vec2::splat(28.0), "Close", false, icon_close).clicked() {
                            self.settings_open = false;
                        }
                    });
                });
                ui.add_space(4.0);
                let tabs = [SetTab::Routing, SetTab::Chart, SetTab::Display];
                let sel = tabs.iter().position(|t| *t == self.settings_tab);
                if let Some(i) = segmented(ui, "settings_tabs", &["Routing", "Chart", "Display"], &["", "", ""], sel, true) {
                    self.settings_tab = tabs[i];
                }
                ui.add_space(6.0);
                let rest = (h - 26.0 - (ui.cursor().top() - start)).max(60.0);
                egui::ScrollArea::vertical().id_salt("settings_scroll").max_height(rest).auto_shrink([false, true]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    match self.settings_tab {
                        SetTab::Chart => self.chart_ui(ui),
                        SetTab::Routing => self.routing_ui(ui),
                        SetTab::Display => self.display_ui(ui),
                    }
                });
            });
        });
    }

    /// Settings › Routing: depth, speed and the finer planner options.
    fn routing_ui(&mut self, ui: &mut egui::Ui) {
        let mut replan = false;
        let changed = |r: egui::Response| r.drag_stopped() || (r.changed() && !r.dragged());
        ui.columns(2, |cols| {
            replan |= value_box(&mut cols[0], "Min depth", |ui| {
                changed(ui.add(egui::DragValue::new(&mut self.min_depth).range(0.0..=30.0).speed(0.1).suffix(" m")).on_hover_text(
                    "Uses depth areas whose shallowest depth is at least this.\nSwedish charts step 0 / 3 / 6 / 10 m.",
                ))
            });
            // Speed sets the time, and how much a lock's wait weighs.
            replan |= value_box(&mut cols[1], "Speed", |ui| {
                changed(ui.add(egui::DragValue::new(&mut self.speed_kn).range(0.5..=60.0).speed(0.1).suffix(" kn")))
            });
        });
        card(ui, |ui| replan |= self.advanced_ui(ui));
        if replan {
            self.request_route();
        }
    }

    /// Settings › Display: anti-aliasing and which GPU.
    fn display_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        section(ui, "Anti-aliasing");
        let name = |n: u32| if n == 1 { "Off".to_string() } else { format!("{n}×") };
        value_box(ui, "Samples", |ui| {
            egui::ComboBox::from_id_salt("msaa").selected_text(name(self.gpu_opts.msaa)).show_ui(ui, |ui| {
                for n in MSAA_CHOICES {
                    let ok = self.gpu.msaa_counts.is_empty() || self.gpu.msaa_counts.contains(&n);
                    ui.add_enabled_ui(ok, |ui| ui.selectable_value(&mut self.gpu_opts.msaa, n, name(n)))
                        .response
                        .on_disabled_hover_text("Not supported by this GPU");
                }
            });
            false
        });
        if self.gpu.active_msaa != 0 && self.gpu.active_msaa != self.gpu_opts.msaa {
            warning(ui, &format!("Running at {} now.", name(self.gpu.active_msaa)), ui.visuals().dark_mode);
        }
        ui.label(RichText::new("Smoother edges cost GPU time on every redraw. Lower saves battery.").small().color(p.weak));

        ui.add_space(6.0);
        section(ui, "GPU");
        let tips = ["Prefer the integrated GPU. Best for battery.", "Prefer a discrete GPU if there is one."];
        let sel = Some(self.gpu_opts.high_performance as usize);
        if let Some(i) = segmented(ui, "gpu_pref", &["Low power", "High performance"], &tips, sel, false) {
            self.gpu_opts.high_performance = i == 1;
        }
        if self.gpu_opts.high_performance != self.gpu.started_high_performance {
            warning(ui, "Takes effect after restart.", ui.visuals().dark_mode);
        }
        if !self.gpu.name.is_empty() {
            ui.label(RichText::new(format!("In use: {}", self.gpu.name)).small().color(p.weak));
        }
    }

    fn menu_ui(&mut self, ctx: &egui::Context, v: &mut View) {
        let Some((pos, w)) = self.menu else { return };
        let mut close = false;
        egui::Area::new(egui::Id::new("chart_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos + Vec2::new(4.0, 4.0))
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(200.0);
                    let text = v.pos_text(w);
                    ui.label(RichText::new(&text).monospace().small());
                    ui.separator();
                    let short = self.name_for(v, w);
                    if ui.button(RichText::new("Route from here (A)").color(A_COL)).clicked() {
                        self.a = Some(Marker { name: short.clone(), world: w });
                        self.request_route();
                        close = true;
                    }
                    if ui.button(RichText::new("Route to here (B)").color(B_COL)).clicked() {
                        self.b = Some(Marker { name: short.clone(), world: w });
                        self.request_route();
                        close = true;
                    }
                    if ui.button("⭐ Save position").clicked() {
                        self.add_bookmark(v, None, w);
                        close = true;
                    }
                    if ui.button("Copy position").clicked() {
                        ctx.copy_text(text);
                        close = true;
                    }
                });
            });
        // A left press on the chart closes it too (handled by the caller).
        if close {
            self.menu = None;
        }
    }

    fn paint_grid(&self, painter: &egui::Painter, v: &View) {
        let cs = DepthGrid::cell_size();
        let px = (cs * v.cam.scale) as f32;
        if px < 2.0 {
            return;
        }
        let need = route::depth_code(self.min_depth).max(1);
        let a = v.cam.screen_to_world([0.0, 0.0], v.vp);
        let b = v.cam.screen_to_world(v.vp, v.vp);
        let (c0, c1) = (DepthGrid::to_cell(a), DepthGrid::to_cell(b));
        let blocked = Color32::from_rgba_unmultiplied(255, 0, 0, 70);
        let way = Color32::from_rgba_unmultiplied(0, 160, 0, 60);
        let lock = Color32::from_rgba_unmultiplied(0, 90, 255, 90);
        let narrow = Color32::from_rgba_unmultiplied(255, 200, 0, 110);
        for y in c0.1..=c1.1 {
            for x in c0.0..=c1.0 {
                let c = self.grid.at(x, y);
                let col = if self.grid.is_lock(x, y) {
                    lock
                } else if c & route::DEPTH < need && self.grid.candidate(x, y) {
                    narrow
                } else if c & route::DEPTH < need {
                    blocked
                } else if c & route::WATERWAY != 0 {
                    way
                } else {
                    continue;
                };
                let p = v.project([x as f64 * cs, y as f64 * cs]);
                painter.rect_filled(egui::Rect::from_min_size(p, Vec2::splat(px)), 0.0, col);
            }
        }
    }

    pub(crate) fn paint_overlay(&self, ctx: &egui::Context, v: &View) {
        let painter = ctx.layer_painter(egui::LayerId::background());
        let halo = if *v.night { Color32::from_black_alpha(200) } else { Color32::from_white_alpha(220) };
        let text_col = if *v.night { Color32::from_gray(220) } else { Color32::from_gray(20) };
        let font = FontId::proportional(12.0);
        let label = |p: Pos2, s: &str, col: Color32| {
            let off = p + Vec2::new(9.0, 0.0);
            for d in [Vec2::new(-1.0, 0.0), Vec2::new(1.0, 0.0), Vec2::new(0.0, -1.0), Vec2::new(0.0, 1.0)] {
                painter.text(off + d, Align2::LEFT_CENTER, s, font.clone(), halo);
            }
            painter.text(off, Align2::LEFT_CENTER, s, font.clone(), col);
        };

        if self.debug_grid {
            self.paint_grid(&painter, v);
        }

        // The other route on offer, thin, under the route itself.
        if let RouteState::Done { alt: Some(alt), .. } = &self.route {
            let pts: Vec<Pos2> = alt.world.iter().map(|&p| v.project(p)).collect();
            if pts.len() >= 2 {
                painter.add(egui::Shape::line(pts.clone(), Stroke::new(4.0_f32, halo)));
                painter.add(egui::Shape::line(pts, Stroke::new(1.5_f32, self.route_col.gamma_multiply(0.75))));
            }
        }
        // Route line.
        if let RouteState::Done { plan, world, .. } = &self.route {
            let pts: Vec<Pos2> = world.iter().map(|&p| v.project(p)).collect();
            if pts.len() >= 2 {
                // Connector legs from A / B to the graph are dashed.
                let sa = plan.connect_m.0 > 1.0 && pts.len() > 2;
                let sb = plan.connect_m.1 > 1.0 && pts.len() > 2;
                let dash = |a: Pos2, b: Pos2| {
                    painter.extend(egui::Shape::dashed_line(&[a, b], Stroke::new(2.0_f32, self.route_col), 6.0, 5.0));
                };
                if sa {
                    dash(pts[0], pts[1]);
                }
                if sb {
                    dash(pts[pts.len() - 2], pts[pts.len() - 1]);
                }
                let main = pts[sa as usize..pts.len() - sb as usize].to_vec();
                painter.add(egui::Shape::line(main.clone(), Stroke::new(6.0_f32, halo)));
                painter.add(egui::Shape::line(main, Stroke::new(3.0_f32, self.route_col)));
                // Locks and bridges on the way.
                for c in &plan.locks {
                    let p = v.project(self.proj.to_world(c.lon, c.lat));
                    let col = if c.wait_s > 0.0 { WARN_COL } else { self.route_col };
                    painter.rect(egui::Rect::from_center_size(p, Vec2::splat(9.0)), 2.0, halo, Stroke::new(2.0_f32, col), egui::StrokeKind::Middle);
                }
            }
        } else if let (Some(a), Some(b)) = (&self.a, &self.b) {
            // Busy or failed: dashed straight line for reference.
            let (pa, pb) = (v.project(a.world), v.project(b.world));
            painter.extend(egui::Shape::dashed_line(&[pa, pb], Stroke::new(2.0_f32, self.route_col.gamma_multiply(0.7)), 8.0, 6.0));
        }

        // Saved positions.
        for bm in &self.bookmarks {
            let p = v.project(crate::lonlat_to_world(v.scene, bm.lon, bm.lat));
            if !ctx.screen_rect().expand(50.0).contains(p) {
                continue;
            }
            star(&painter, p, 7.0, BM_COL, Stroke::new(1.0_f32, Color32::from_black_alpha(160)));
            label(p, &bm.name, text_col);
        }

        // Search pick.
        if let Some(h) = &self.highlight {
            let p = v.project(h.world);
            painter.circle_stroke(p, 11.0, Stroke::new(4.0_f32, halo));
            painter.circle_stroke(p, 11.0, Stroke::new(2.5_f32, HL_COL));
            label(p + Vec2::new(6.0, 0.0), &h.name, text_col);
        }

        // A and B.
        for (m, col, t) in [(&self.a, A_COL, "A"), (&self.b, B_COL, "B")] {
            if let Some(m) = m {
                let p = v.project(m.world);
                painter.circle(p, 9.0, col, Stroke::new(2.0_f32, Color32::WHITE));
                painter.text(p, Align2::CENTER_CENTER, t, FontId::proportional(11.0), Color32::WHITE);
            }
        }

        // Menu target.
        if let Some((_, w)) = self.menu {
            let p = v.project(w);
            painter.circle_stroke(p, 5.0, Stroke::new(2.0_f32, text_col));
        }
    }
}

fn result_row(
    ui: &mut egui::Ui,
    title: &str,
    sub: &str,
    selected: bool,
    action: &mut Option<(Marker, char)>,
    m: &Marker,
    ends: (bool, bool),
) -> egui::Response {
    let r = ui
        .horizontal(|ui| {
            let w = ui.available_width() - 3.0 * 28.0 - 3.0 * ui.spacing().item_spacing.x;
            let (rect, r) = ui.allocate_exact_size(Vec2::new(w, 38.0), egui::Sense::click());
            let vis = ui.visuals();
            if selected || r.hovered() {
                let fill = if selected { vis.selection.bg_fill } else { vis.widgets.inactive.weak_bg_fill };
                ui.painter().rect_filled(rect, 6.0, fill);
            }
            let strong = if selected { vis.selection.stroke.color } else { vis.strong_text_color() };
            let clip = ui.painter().with_clip_rect(rect.shrink(2.0));
            clip.text(rect.left_top() + Vec2::new(8.0, 4.0), Align2::LEFT_TOP, title, FontId::proportional(13.5), strong);
            let sub_col = if selected { strong.gamma_multiply(0.75) } else { vis.weak_text_color() };
            clip.text(rect.left_bottom() + Vec2::new(8.0, -4.0), Align2::LEFT_BOTTOM, sub, FontId::proportional(11.0), sub_col);
            if pill(ui, "A", A_COL, "Route from here", ends.0).clicked() {
                *action = Some((m.clone(), 'A'));
            }
            if pill(ui, "B", B_COL, "Route to here", ends.1).clicked() {
                *action = Some((m.clone(), 'B'));
            }
            let (sr, sresp) = ui.allocate_exact_size(Vec2::splat(28.0), egui::Sense::click());
            if sresp.hovered() {
                ui.painter().rect_filled(sr, 6.0, ui.visuals().widgets.inactive.weak_bg_fill);
            }
            let fill = if sresp.hovered() { BM_COL } else { Color32::TRANSPARENT };
            star(ui.painter(), sr.center(), 7.5, fill, Stroke::new(1.2_f32, ui.visuals().text_color()));
            if sresp.on_hover_text("Save position").clicked() {
                *action = Some((m.clone(), 'S'));
            }
            r.on_hover_text(title)
        })
        .inner;
    if selected && ui.input(|i| i.key_pressed(Key::ArrowDown) || i.key_pressed(Key::ArrowUp)) {
        r.scroll_to_me(None);
    }
    r
}
pub(crate) fn star(p: &egui::Painter, c: Pos2, r: f32, fill: Color32, stroke: Stroke) {
    let pts: Vec<Pos2> = (0..10)
        .map(|i| {
            let a = std::f32::consts::PI * (i as f32 / 5.0) - std::f32::consts::FRAC_PI_2;
            let rr = if i % 2 == 0 { r } else { r * 0.45 };
            c + Vec2::new(a.cos(), a.sin()) * rr
        })
        .collect();
    // Concave: draw as a fan of triangles from the centre, then the outline.
    for i in 0..10 {
        p.add(egui::Shape::convex_polygon(vec![c, pts[i], pts[(i + 1) % 10]], fill, Stroke::NONE));
    }
    p.add(egui::Shape::closed_line(pts, stroke));
}

/// (true bearing, distance nm) of each leg.
/// The panel's view of a planned route.
fn make_plan(r: &route::Route, grid: &DepthGrid, proj: Proj, speed_kn: f64, lock_wait_s: f64) -> Plan {
    let ll = |w: &[f64; 2]| {
        let (lon, lat) = proj.to_lonlat(*w);
        (lat, lon)
    };
    let path: Vec<(f64, f64)> = r.points.iter().map(ll).collect();
    let leg = |i: usize| geo::distance_nm(path[i], path[i + 1]) * 1852.0;
    let distance_m: f64 = (0..path.len().saturating_sub(1)).map(leg).sum();
    let n = path.len();
    let connect_m = (
        if r.snapped.0 && n > 2 { leg(0) } else { 0.0 },
        if r.snapped.1 && n > 2 { leg(n - 2) } else { 0.0 },
    );
    let mut warnings = Vec::new();
    if grid.assumed_depth {
        warnings.push("This chart has no depths: all water is assumed deep enough.".to_string());
    }
    if r.snapped.0 || r.snapped.1 {
        warnings.push("Start or end moved to the nearest navigable water.".to_string());
    }
    let locks: Vec<LockPass> = r
        .locks
        .iter()
        .filter_map(|&l| grid.locks.get(l as usize))
        .map(|l| {
            let (lon, lat) = proj.to_lonlat(l.pos);
            LockPass { name: l.name.clone(), lat, lon, wait_s: lock_wait_s }
        })
        .collect();
    if !locks.is_empty() {
        warnings.push("Lock chambers have no charted depth.".to_string());
    }
    // Fallback route: say where it is not navigable at the asked depth.
    for c in &r.crossings {
        let (from, to) = (ll(&c.from), ll(&c.to));
        let len_m = geo::distance_nm(from, to) * 1852.0;
        let what = match (c.land, c.depth_m) {
            (true, Some(d)) => format!("land/structures and water charted from {d:.1} m"),
            (true, None) => "land or a structure".to_string(),
            (false, Some(d)) => format!("water charted from {d:.1} m"),
            (false, None) => "too-shallow water".to_string(),
        };
        warnings.push(format!(
            "No water route at this depth: crosses ~{:.0} m of {what} at {}. Check the chart there.",
            len_m.max(10.0),
            geo::fmt_pos(from.0, from.1)
        ));
    }
    // Narrow passages the route uses (experimental option).
    for c in &r.narrow {
        let (from, to) = (ll(&c.from), ll(&c.to));
        let len_m = geo::distance_nm(from, to) * 1852.0;
        // Its narrowest width, if it has one (a point has none).
        if let Some(w) = c.width.filter(|w| w.is_finite()) {
            // Metres per world unit at the passage.
            let m_per_unit = 40_075_016.686 * from.0.to_radians().cos() / (1u64 << proj.zoom) as f64 / crate::scene::TILE;
            warnings.push(format!(
                "Narrow passage (~{:.0} m long, ~{:.0} m wide at its narrowest) at {}: narrower than the planning grid shows, checked against the chart outlines. Check the chart there.",
                len_m.max(10.0),
                w * m_per_unit,
                geo::fmt_pos(from.0, from.1)
            ));
            continue;
        }
        warnings.push(format!(
            "Narrow passage (~{:.0} m long) at {}: narrower than the planning grid shows, checked against the chart outlines. Check the chart there.",
            len_m.max(10.0),
            geo::fmt_pos(from.0, from.1)
        ));
    }
    Plan {
        path,
        distance_m,
        sail_s: distance_m / (speed_kn.max(0.1) * 1852.0 / 3600.0),
        wait_s: locks.iter().fold(0.0, |a, l| a + l.wait_s),
        locks,
        warnings,
        fairway_m: r.on_waterway * distance_m,
        connect_m,
        expanded: r.expanded,
    }
}

fn legs(v: &View, pts: &[[f64; 2]]) -> Vec<(f64, f64)> {
    pts.windows(2)
        .map(|w| {
            let (a, b) = (v.latlon(w[0]), v.latlon(w[1]));
            (geo::bearing(a, b), geo::distance_nm(a, b))
        })
        .collect()
}

fn fit(v: &mut View, pts: &[[f64; 2]]) {
    let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
    for p in pts {
        lo = [lo[0].min(p[0]), lo[1].min(p[1])];
        hi = [hi[0].max(p[0]), hi[1].max(p[1])];
    }
    // Leave room for the panel on the left.
    let panel = 330.0;
    let avail = [(v.vp[0] - panel - 60.0).max(100.0), (v.vp[1] - 80.0).max(100.0)];
    let s = (avail[0] / (hi[0] - lo[0]).max(1.0)).min(avail[1] / (hi[1] - lo[1]).max(1.0));
    v.cam.scale = s;
    let z = v.cam.zoom().clamp(7.0, 17.0);
    v.cam.set_zoom(z);
    let mid = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0];
    // Shift so the box is centred in the area right of the panel.
    v.cam.center = [mid[0] - panel / 2.0 / v.cam.scale, mid[1]];
}

fn short_pos(v: &View, w: [f64; 2]) -> String {
    let (lat, lon) = v.latlon(w);
    format!("{:.4}, {:.4}", lat, lon)
}

fn fmt_nm(d: f64) -> String {
    if d < 10.0 { format!("{d:.2} nm") } else { format!("{d:.1} nm") }
}

fn fmt_duration(h: f64) -> String {
    let m = (h * 60.0).round() as i64;
    if m < 60 { format!("{m} min") } else { format!("{} h {:02} min", m / 60, m % 60) }
}

/// One labelled menu row of a grid. Returns the entry picked, if it differs
/// from `shown`. `busy` disables it; `spin` shows a spinner beside it.
/// A folder setting: its name or "Automatic", and buttons to choose one or
/// go back to automatic. Returns true when it changed.
fn folder_row(ui: &mut egui::Ui, label: &str, tip: &str, dir: &mut Option<PathBuf>, busy: bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(format!("{label}:")).on_hover_text(tip);
        let shown = match dir {
            Some(d) => d.file_name().map_or_else(|| d.display().to_string(), |n| n.to_string_lossy().into_owned()),
            None => "Automatic".into(),
        };
        let r = ui.label(RichText::new(shown).strong());
        if let Some(d) = dir {
            r.on_hover_text(d.display().to_string());
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                if dir.is_some() && ui.small_button("Automatic").clicked() {
                    *dir = None;
                    changed = true;
                }
                #[cfg(not(target_os = "ios"))]
                if ui.small_button("Choose…").on_hover_text(tip).clicked() {
                    let mut dlg = rfd::FileDialog::new().set_title(format!("{label} folder"));
                    if let Some(d) = dir.as_ref().filter(|d| d.is_dir()) {
                        dlg = dlg.set_directory(d);
                    }
                    if let Some(d) = dlg.pick_folder() {
                        changed |= dir.as_ref() != Some(&d);
                        *dir = Some(d);
                    }
                }
            });
        });
    });
    changed
}

/// A file in RustCPN's settings folder (`~/Library/Application Support/RustCPN/`,
/// on Windows `%APPDATA%\RustCPN\`, on Linux `$XDG_CONFIG_HOME/RustCPN/`),
/// or the path in `env` if set.
pub fn config_file(env: &str, name: &str) -> Option<PathBuf> {
    if let Ok(p) = std::env::var(env) {
        return Some(p.into());
    }
    if cfg!(windows) {
        return Some(PathBuf::from(std::env::var_os("APPDATA")?).join("RustCPN").join(name));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let base = if cfg!(any(target_os = "macos", target_os = "ios")) {
        home.join("Library/Application Support")
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or(home.join(".config"))
    };
    Some(base.join("RustCPN").join(name))
}

/// Route planner and display settings, saved to `settings.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub min_depth: f64,
    pub pref_depth: f64,
    pub shore_m: f64,
    pub fairway_pct: f32,
    pub use_areas: bool,
    pub use_tracks: bool,
    pub smooth_pct: f32,
    pub speed_kn: f64,
    pub lock_wait_min: f64,
    /// Least width of a narrow passage (m).
    pub narrow_width_m: f64,
    pub night: bool,
    pub advanced_open: bool,
    /// Panel width (logical px).
    pub panel_w: f32,
    /// MSAA samples per pixel (1 = off).
    pub msaa: u32,
    /// Prefer the discrete GPU.
    pub high_performance: bool,
    /// Folder with the charts (None: look in `data/` by the program).
    pub charts_dir: Option<PathBuf>,
    /// Folder with the Mapbox GL styles (None: look for `style/`).
    pub styles_dir: Option<PathBuf>,
}

pub const DEFAULTS: Settings = Settings {
    min_depth: 3.0,
    pref_depth: 6.0,
    shore_m: 75.0,
    fairway_pct: 20.0,
    use_areas: true,
    use_tracks: true,
    smooth_pct: 5.0,
    speed_kn: 6.0,
    lock_wait_min: 60.0,
    narrow_width_m: 5.0,
    night: false,
    advanced_open: false,
    panel_w: 344.0,
    msaa: 4,
    high_performance: false,
    charts_dir: None,
    styles_dir: None,
};

/// Reads saved settings; missing or unreadable values keep their defaults.
fn read_settings(p: &std::path::Path) -> Option<Settings> {
    let text = std::fs::read_to_string(p).ok()?;
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        eprintln!("ignoring unreadable settings file {}", p.display());
        return None;
    };
    let d = DEFAULTS;
    let num = |k: &str, def: f64| v.get(k).and_then(|x| x.as_f64()).filter(|x| x.is_finite()).unwrap_or(def);
    let flag = |k: &str, def: bool| v.get(k).and_then(|x| x.as_bool()).unwrap_or(def);
    let folder = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|x| !x.is_empty()).map(PathBuf::from);
    Some(Settings {
        min_depth: num("min_depth_m", d.min_depth).clamp(0.0, 30.0),
        pref_depth: num("prefer_depth_m", d.pref_depth).clamp(0.0, 20.0),
        shore_m: num("keep_from_shore_m", d.shore_m).clamp(0.0, 300.0),
        fairway_pct: num("prefer_fairways_pct", d.fairway_pct as f64).clamp(0.0, 50.0) as f32,
        use_areas: flag("fairway_areas", d.use_areas),
        use_tracks: flag("tracks_and_routes", d.use_tracks),
        smooth_pct: num("corner_smoothing_pct", d.smooth_pct as f64).clamp(0.0, 20.0) as f32,
        speed_kn: num("speed_kn", d.speed_kn).clamp(0.5, 60.0),
        lock_wait_min: num("lock_wait_min", d.lock_wait_min).clamp(0.0, 600.0),
        narrow_width_m: num("narrow_min_width_m", d.narrow_width_m).clamp(0.0, 50.0),
        night: flag("night", d.night),
        advanced_open: flag("advanced_routing_open", d.advanced_open),
        panel_w: (num("panel_width", d.panel_w as f64) as f32).clamp(PANEL_MIN, PANEL_MAX),
        msaa: v
            .get("msaa_samples")
            .and_then(|x| x.as_u64())
            .map(|n| n as u32)
            .filter(|n| MSAA_CHOICES.contains(n))
            .unwrap_or(d.msaa),
        high_performance: flag("high_performance_gpu", d.high_performance),
        charts_dir: folder("charts_folder"),
        styles_dir: folder("styles_folder"),
    })
}

/// The chart and style folders from the saved settings.
pub fn saved_folders() -> (Option<PathBuf>, Option<PathBuf>) {
    let s = config_file("RUSTCPN_SETTINGS", "settings.json").as_deref().and_then(read_settings);
    s.map(|s| (s.charts_dir, s.styles_dir)).unwrap_or_default()
}

fn write_settings(p: &std::path::Path, s: &Settings) -> anyhow::Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let v = serde_json::json!({
        "min_depth_m": s.min_depth,
        "prefer_depth_m": s.pref_depth,
        "keep_from_shore_m": s.shore_m,
        "prefer_fairways_pct": s.fairway_pct,
        "fairway_areas": s.use_areas,
        "tracks_and_routes": s.use_tracks,
        "corner_smoothing_pct": s.smooth_pct,
        "speed_kn": s.speed_kn,
        "lock_wait_min": s.lock_wait_min,
        "narrow_min_width_m": s.narrow_width_m,
        "night": s.night,
        "advanced_routing_open": s.advanced_open,
        "panel_width": s.panel_w,
        "msaa_samples": s.msaa,
        "high_performance_gpu": s.high_performance,
        "charts_folder": s.charts_dir.as_ref().map(|p| p.to_string_lossy()),
        "styles_folder": s.styles_dir.as_ref().map(|p| p.to_string_lossy()),
    });
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&v)?)?;
    std::fs::rename(tmp, p)?;
    Ok(())
}

fn load_bookmarks(p: &std::path::Path) -> Vec<Bookmark> {
    let Ok(text) = std::fs::read_to_string(p) else { return Vec::new() };
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(&text) else {
        eprintln!("ignoring unreadable bookmarks file {}", p.display());
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|it| {
            Some(Bookmark {
                name: it.get("name")?.as_str()?.to_string(),
                lat: it.get("lat")?.as_f64()?,
                lon: it.get("lon")?.as_f64()?,
            })
        })
        .collect()
}

fn write_bookmarks(p: &std::path::Path, bms: &[Bookmark]) -> anyhow::Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let v: Vec<serde_json::Value> = bms
        .iter()
        .map(|b| serde_json::json!({ "name": b.name, "lat": b.lat, "lon": b.lon }))
        .collect();
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&v)?)?;
    std::fs::rename(tmp, p)?;
    Ok(())
}

/// egui context, its winit glue (absent when headless) and its wgpu painter.
pub struct Gui {
    pub ctx: egui::Context,
    pub winit: Option<egui_winit::State>,
    renderer: egui_wgpu::Renderer,
    jobs: Vec<egui::ClippedPrimitive>,
    textures: egui::TexturesDelta,
    ppp: f32,
}

impl Gui {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, window: Option<&winit::window::Window>) -> Gui {
        let ctx = egui::Context::default();
        let winit = window.map(|w| {
            egui_winit::State::new(ctx.clone(), egui::ViewportId::ROOT, w, Some(w.scale_factor() as f32), None, None)
        });
        Gui {
            ctx,
            winit,
            renderer: egui_wgpu::Renderer::new(device, format, None, 1, false),
            jobs: Vec::new(),
            textures: Default::default(),
            ppp: 1.0,
        }
    }

    /// Keeps the output of `ctx.run` for painting; returns how soon egui
    /// wants another frame.
    pub fn finish(&mut self, out: egui::FullOutput, window: Option<&winit::window::Window>) -> std::time::Duration {
        if let (Some(st), Some(w)) = (self.winit.as_mut(), window) {
            st.handle_platform_output(w, out.platform_output);
        }
        self.ppp = out.pixels_per_point;
        self.jobs = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        self.textures.append(out.textures_delta);
        out.viewport_output.get(&egui::ViewportId::ROOT).map(|v| v.repaint_delay).unwrap_or(std::time::Duration::MAX)
    }

    pub fn paint(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, size: [u32; 2]) {
        for (id, delta) in &self.textures.set {
            self.renderer.update_texture(device, queue, *id, delta);
        }
        let sd = egui_wgpu::ScreenDescriptor { size_in_pixels: size, pixels_per_point: self.ppp };
        let extra = self.renderer.update_buffers(device, queue, enc, &self.jobs, &sd);
        debug_assert!(extra.is_empty());
        {
            let mut pass = enc
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("egui"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                })
                .forget_lifetime();
            self.renderer.render(&mut pass, &self.jobs, &sd);
        }
        for id in std::mem::take(&mut self.textures).free {
            self.renderer.free_texture(&id);
        }
    }
}

/// Which part of the panel is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Route,
    Saved,
}

/// Which part of Settings is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SetTab {
    Routing,
    Chart,
    Display,
}

/// Limits of the panel width, and the gap between floating controls and
/// the window edge.
const PANEL_MIN: f32 = 280.0;
const PANEL_MAX: f32 = 640.0;
const EDGE: f32 = 12.0;

/// A routing preset: the cost settings it sets.
struct Preset {
    name: &'static str,
    pref_depth: f64,
    shore_m: f64,
    fairway_pct: f32,
}

const PRESETS: [Preset; 3] = [
    Preset { name: "Shortest", pref_depth: 0.0, shore_m: 0.0, fairway_pct: 0.0 },
    Preset { name: "Balanced", pref_depth: DEFAULTS.pref_depth, shore_m: DEFAULTS.shore_m, fairway_pct: DEFAULTS.fairway_pct },
    Preset { name: "Fairways", pref_depth: DEFAULTS.pref_depth, shore_m: DEFAULTS.shore_m, fairway_pct: 40.0 },
];

impl Tools {
    /// The preset the current settings match, if any.
    fn preset(&self) -> Option<usize> {
        PRESETS.iter().position(|p| {
            (p.pref_depth - self.pref_depth).abs() < 1e-6 && (p.shore_m - self.shore_m).abs() < 1e-6 && (p.fairway_pct - self.fairway_pct).abs() < 1e-3
        })
    }
}

/// egui's light or dark look, with rounder corners and a little more room.
pub(crate) fn apply_theme(ctx: &egui::Context, night: bool) {
    let mut style = (*ctx.style()).clone();
    style.visuals = if night { egui::Visuals::dark() } else { egui::Visuals::light() };
    let vis = &mut style.visuals;
    vis.window_corner_radius = egui::CornerRadius::same(12);
    vis.menu_corner_radius = egui::CornerRadius::same(8);
    for w in [&mut vis.widgets.noninteractive, &mut vis.widgets.inactive, &mut vis.widgets.hovered, &mut vis.widgets.active, &mut vis.widgets.open] {
        w.corner_radius = egui::CornerRadius::same(6);
    }
    if !night {
        vis.window_fill = Color32::WHITE;
        vis.panel_fill = Color32::WHITE;
        vis.extreme_bg_color = Color32::from_rgb(241, 244, 247);
        vis.faint_bg_color = Color32::from_rgb(246, 248, 250);
        vis.widgets.noninteractive.bg_stroke.color = Color32::from_rgb(214, 220, 227);
        vis.widgets.inactive.weak_bg_fill = Color32::from_rgb(232, 236, 241);
        vis.widgets.inactive.bg_fill = Color32::from_rgb(232, 236, 241);
        vis.hyperlink_color = Color32::from_rgb(11, 92, 173);
    }
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 4.0);
    style.spacing.interact_size.y = 24.0;
    use egui::TextStyle;
    style.text_styles.insert(TextStyle::Body, FontId::proportional(13.5));
    style.text_styles.insert(TextStyle::Button, FontId::proportional(13.5));
    style.text_styles.insert(TextStyle::Small, FontId::proportional(11.0));
    ctx.set_style(style);
}

/// The panel's colours, from the current light or dark visuals.
struct Pal {
    field: Color32,
    border: Color32,
    weak: Color32,
    text: Color32,
    strong: Color32,
    accent: Color32,
    /// Background of the tab strip and of hovered rows.
    track: Color32,
    /// The panel itself (and the selected tab).
    thumb: Color32,
}

fn pal(ui: &egui::Ui) -> Pal {
    let v = ui.visuals();
    Pal {
        field: v.extreme_bg_color,
        border: v.widgets.noninteractive.bg_stroke.color,
        weak: v.weak_text_color(),
        text: v.text_color(),
        strong: v.strong_text_color(),
        accent: v.hyperlink_color,
        track: v.widgets.inactive.weak_bg_fill,
        thumb: v.window_fill,
    }
}

/// The frame of a text field (search, From, To).
fn field_frame(ui: &egui::Ui) -> egui::Frame {
    let p = pal(ui);
    egui::Frame::default()
        .fill(p.field)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 9))
}

/// A small upper-case heading.
fn section(ui: &mut egui::Ui, text: &str) {
    let c = pal(ui).weak;
    ui.label(RichText::new(text.to_uppercase()).size(11.0).strong().color(c));
}

/// A framed "Label   value" box; `add` adds the value widget and says
/// whether it changed.
fn value_box(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui) -> bool) -> bool {
    let p = pal(ui);
    egui::Frame::default()
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).color(p.weak));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), add).inner
            })
            .inner
        })
        .inner
}

/// A bordered box around a group of controls.
fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let p = pal(ui);
    egui::Frame::default()
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

/// A row of equal buttons, one selected: the tab strip (`tabs`) or a
/// bordered choice (presets). Returns the one clicked.
fn segmented(ui: &mut egui::Ui, salt: &str, labels: &[&str], tips: &[&str], sel: Option<usize>, tabs: bool) -> Option<usize> {
    let p = pal(ui);
    let h = if tabs { 36.0 } else { 32.0 };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), egui::Sense::hover());
    let painter = ui.painter().clone();
    if tabs {
        painter.rect_filled(rect, 8.0, p.track);
    }
    let inner = if tabs { rect.shrink(3.0) } else { rect };
    let n = labels.len();
    let w = inner.width() / n as f32;
    let mut out = None;
    for i in 0..n {
        let r = Rect::from_min_size(inner.min + Vec2::new(w * i as f32, 0.0), Vec2::new(w, inner.height()));
        let mut resp = ui.interact(r, ui.id().with((salt, i)), egui::Sense::click());
        let on = sel == Some(i);
        if tabs {
            if on {
                painter.add(ui.visuals().popup_shadow.as_shape(r, 6));
                painter.rect_filled(r, 6.0, p.thumb);
            } else if resp.hovered() {
                painter.rect_filled(r, 6.0, p.thumb.gamma_multiply(0.5));
            }
        } else {
            // Round only the outer corners.
            let cr = |first: bool, last: bool| egui::CornerRadius {
                nw: if first { 8 } else { 0 },
                sw: if first { 8 } else { 0 },
                ne: if last { 8 } else { 0 },
                se: if last { 8 } else { 0 },
            };
            let fill = if on {
                p.accent.linear_multiply(0.14)
            } else if resp.hovered() {
                p.track.gamma_multiply(0.6)
            } else {
                Color32::TRANSPARENT
            };
            painter.rect_filled(r, cr(i == 0, i == n - 1), fill);
            if i > 0 {
                painter.vline(r.left(), r.y_range(), Stroke::new(1.0_f32, p.border));
            }
        }
        let col = match (on, tabs) {
            (true, true) => p.strong,
            (true, false) => p.accent,
            _ => p.text,
        };
        painter.text(r.center(), Align2::CENTER_CENTER, labels[i], FontId::proportional(13.5), col);
        if let Some(t) = tips.get(i).filter(|t| !t.is_empty()) {
            resp = resp.on_hover_text(*t);
        }
        if resp.clicked() {
            out = Some(i);
        }
    }
    if !tabs {
        painter.rect_stroke(rect, 8.0, Stroke::new(1.0_f32, p.border), egui::StrokeKind::Inside);
    }
    out
}

/// A full-width combo box of `items`; returns a new pick.
fn combo(ui: &mut egui::Ui, salt: &str, items: &[String], shown: usize, busy: bool, spin: bool, tip: &str) -> Option<usize> {
    let mut pick = shown;
    ui.horizontal(|ui| {
        let w = ui.available_width() - if spin { 24.0 } else { 0.0 };
        ui.add_enabled_ui(!busy && items.len() > 1, |ui| {
            egui::ComboBox::from_id_salt(salt)
                .width(w)
                .height(400.0)
                .selected_text(items.get(shown).cloned().unwrap_or_default())
                .show_ui(ui, |ui| {
                    for (i, n) in items.iter().enumerate() {
                        ui.selectable_value(&mut pick, i, n);
                    }
                })
                .response
                .on_hover_text(tip);
        });
        if spin {
            ui.spinner();
        }
    });
    (pick != shown).then_some(pick)
}

/// A boxed warning line.
fn warning(ui: &mut egui::Ui, text: &str, night: bool) {
    let col = if night { Color32::from_rgb(255, 190, 110) } else { Color32::from_rgb(138, 75, 0) };
    egui::Frame::default()
        .fill(WARN_COL.linear_multiply(if night { 0.18 } else { 0.12 }))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                icon_warn(ui.painter(), r, col);
                ui.add(egui::Label::new(RichText::new(text).color(col)).wrap());
            });
        });
}

/// A round A or B button; `on`: this place is the route's A or B (solid).
fn pill(ui: &mut egui::Ui, letter: &str, col: Color32, tip: &str, on: bool) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(28.0), egui::Sense::click());
    let (fill, text) = if on {
        (if resp.hovered() { col.gamma_multiply(0.85) } else { col }, Color32::WHITE)
    } else {
        (col.linear_multiply(if resp.hovered() { 0.28 } else { 0.12 }), col)
    };
    ui.painter().circle(r.center(), 13.0, fill, Stroke::new(1.0_f32, col.linear_multiply(if on { 1.0 } else { 0.5 })));
    ui.painter().text(r.center(), Align2::CENTER_CENTER, letter, FontId::proportional(12.0), text);
    let tip = if on { format!("{tip} (set: click to clear)") } else { tip.to_string() };
    resp.on_hover_text(tip)
}

/// The marker is at world point `w` (a saved position or search result).
fn is_at(m: &Option<Marker>, w: [f64; 2]) -> bool {
    m.as_ref().is_some_and(|m| (m.world[0] - w[0]).abs() < 1e-3 && (m.world[1] - w[1]).abs() < 1e-3)
}

/// The coloured A / B dot in front of the From / To fields.
fn dot(ui: &mut egui::Ui, letter: &str, col: Color32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::hover());
    ui.painter().circle_filled(r.center(), 9.0, col);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, letter, FontId::proportional(10.5), Color32::WHITE);
}

/// A key cap, as in "/ to search".
fn key_hint(ui: &mut egui::Ui, key: &str) {
    let p = pal(ui);
    let (r, _) = ui.allocate_exact_size(Vec2::new(18.0, 18.0), egui::Sense::hover());
    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0_f32, p.border), egui::StrokeKind::Inside);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, key, FontId::proportional(11.0), p.weak);
}

type Icon = fn(&egui::Painter, Rect, Color32);

/// A borderless button showing a drawn icon.
fn icon_button(ui: &mut egui::Ui, size: Vec2, tip: &str, selected: bool, icon: Icon) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let p = pal(ui);
    if selected {
        ui.painter().rect_filled(r, 6.0, ui.visuals().selection.bg_fill);
    } else if resp.hovered() {
        ui.painter().rect_filled(r, 6.0, p.track);
    }
    let s = (size.x.min(size.y) * 0.5).clamp(10.0, 16.0);
    icon(ui.painter(), Rect::from_center_size(r.center(), Vec2::splat(s)), if resp.hovered() { p.strong } else { p.text });
    resp.on_hover_text(tip)
}

/// A 36 px icon button floating over the chart, with a shadow.
fn float_button(ui: &mut egui::Ui, tip: &str, selected: bool, icon: Icon) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(36.0), egui::Sense::click());
    let p = pal(ui);
    let painter = ui.painter();
    painter.add(ui.visuals().popup_shadow.as_shape(r, 8));
    let fill = if selected {
        ui.visuals().selection.bg_fill
    } else if resp.hovered() {
        p.field
    } else {
        p.thumb
    };
    painter.rect_filled(r, 8.0, fill);
    icon(painter, Rect::from_center_size(r.center(), Vec2::splat(16.0)), p.text);
    resp.on_hover_text(tip)
}

fn stroke(c: Color32) -> Stroke {
    Stroke::new(1.6_f32, c)
}

fn icon_search(p: &egui::Painter, r: Rect, c: Color32) {
    let ctr = r.center() - Vec2::splat(r.width() * 0.08);
    let rad = r.width() * 0.32;
    p.circle_stroke(ctr, rad, stroke(c));
    let d = Vec2::splat(std::f32::consts::FRAC_1_SQRT_2);
    p.line_segment([ctr + d * rad, r.right_bottom() - Vec2::splat(r.width() * 0.08)], stroke(c));
}

fn icon_close(p: &egui::Painter, r: Rect, c: Color32) {
    let r = r.shrink(r.width() * 0.2);
    p.line_segment([r.left_top(), r.right_bottom()], stroke(c));
    p.line_segment([r.right_top(), r.left_bottom()], stroke(c));
}

fn icon_swap(p: &egui::Painter, r: Rect, c: Color32) {
    let (w, h) = (r.width(), r.height());
    let x1 = r.left() + w * 0.3;
    let x2 = r.left() + w * 0.7;
    let a = w * 0.2;
    p.line_segment([Pos2::new(x1, r.bottom()), Pos2::new(x1, r.top())], stroke(c));
    p.line(vec![Pos2::new(x1 - a, r.top() + a), Pos2::new(x1, r.top()), Pos2::new(x1 + a, r.top() + a)], stroke(c));
    p.line_segment([Pos2::new(x2, r.top()), Pos2::new(x2, r.top() + h)], stroke(c));
    p.line(vec![Pos2::new(x2 - a, r.bottom() - a), Pos2::new(x2, r.bottom()), Pos2::new(x2 + a, r.bottom() - a)], stroke(c));
}

fn icon_moon(p: &egui::Painter, r: Rect, c: Color32) {
    // A crescent: the part of one circle outside another of the same size.
    use std::f32::consts::TAU;
    let o = r.center() + Vec2::new(-r.width() * 0.05, r.width() * 0.05);
    let rad = r.width() * 0.46;
    let off = Vec2::new(rad * 0.65, -rad * 0.65);
    let q = o + off;
    let m = o + off / 2.0;
    let perp = Vec2::new(-off.y, off.x).normalized();
    let h = (rad * rad - (off.length() / 2.0).powi(2)).sqrt();
    let (i1, i2) = (m + perp * h, m - perp * h);
    // Arc round `ctr` from `from` to `to`, the way whose middle passes `keep`.
    let arc = |ctr: Pos2, from: Pos2, to: Pos2, keep: &dyn Fn(Pos2) -> bool| -> Vec<Pos2> {
        let a0 = (from - ctr).angle();
        let mut d = ((to - ctr).angle() - a0).rem_euclid(TAU);
        if !keep(ctr + Vec2::angled(a0 + d / 2.0) * rad) {
            d -= TAU;
        }
        (0..=20).map(|i| ctr + Vec2::angled(a0 + d * i as f32 / 20.0) * rad).collect()
    };
    let mut pts = arc(o, i1, i2, &|x| x.distance(q) > rad);
    pts.extend(arc(q, i2, i1, &|x| x.distance(o) < rad));
    p.add(egui::Shape::closed_line(pts, stroke(c)));
}

fn icon_sun(p: &egui::Painter, r: Rect, c: Color32) {
    let ctr = r.center();
    let w = r.width();
    p.circle_stroke(ctr, w * 0.22, stroke(c));
    for i in 0..8 {
        let d = Vec2::angled(i as f32 * std::f32::consts::TAU / 8.0);
        p.line_segment([ctr + d * w * 0.36, ctr + d * w * 0.5], stroke(c));
    }
}

fn icon_gear(p: &egui::Painter, r: Rect, c: Color32) {
    let ctr = r.center();
    let w = r.width();
    p.circle_stroke(ctr, w * 0.3, stroke(c));
    p.circle_stroke(ctr, w * 0.1, stroke(c));
    for i in 0..8 {
        let d = Vec2::angled(i as f32 * std::f32::consts::TAU / 8.0);
        p.line_segment([ctr + d * w * 0.3, ctr + d * w * 0.48], Stroke::new(2.4_f32, c));
    }
}

fn icon_warn(p: &egui::Painter, r: Rect, c: Color32) {
    let pts = vec![Pos2::new(r.center().x, r.top()), r.right_bottom(), r.left_bottom()];
    p.add(egui::Shape::closed_line(pts, stroke(c)));
    let x = r.center().x;
    p.line_segment([Pos2::new(x, r.top() + r.height() * 0.38), Pos2::new(x, r.top() + r.height() * 0.68)], stroke(c));
    p.circle_filled(Pos2::new(x, r.top() + r.height() * 0.84), 1.0, c);
}

fn icon_dots(p: &egui::Painter, r: Rect, c: Color32) {
    for k in [-1.0, 0.0, 1.0] {
        p.circle_filled(r.center() + Vec2::new(k * r.width() * 0.32, 0.0), 1.6, c);
    }
}

fn icon_chevron_left(p: &egui::Painter, r: Rect, c: Color32) {
    let (x, y, h) = (r.center().x, r.center().y, r.height() * 0.32);
    for dx in [-0.18, 0.18] {
        let x = x + dx * r.width();
        p.line(vec![Pos2::new(x + h * 0.6, y - h), Pos2::new(x - h * 0.4, y), Pos2::new(x + h * 0.6, y + h)], stroke(c));
    }
}

fn icon_panel(p: &egui::Painter, r: Rect, c: Color32) {
    p.rect_stroke(r, 2.0, stroke(c), egui::StrokeKind::Middle);
    let x = r.left() + r.width() * 0.36;
    p.line_segment([Pos2::new(x, r.top()), Pos2::new(x, r.bottom())], stroke(c));
}

fn icon_lock(p: &egui::Painter, r: Rect, c: Color32) {
    let body = Rect::from_min_max(Pos2::new(r.left(), r.center().y - 1.0), r.right_bottom());
    p.rect_filled(body, 2.0, c);
    let ctr = Pos2::new(r.center().x, r.center().y - 1.0);
    let rad = r.width() * 0.3;
    let pts: Vec<Pos2> = (0..=12).map(|i| ctr + Vec2::angled(std::f32::consts::PI * (1.0 + i as f32 / 12.0)) * rad).collect();
    p.line(pts, stroke(c));
}

/// A scale bar at most ~100 px long: its length in px and label.
fn scale_bar(v: &View) -> Option<(f32, String)> {
    let c = [v.vp[0] / 2.0, v.vp[1] / 2.0];
    let a = v.latlon(v.cam.screen_to_world(c, v.vp));
    let b = v.latlon(v.cam.screen_to_world([c[0] + 100.0, c[1]], v.vp));
    let m_per_px = geo::distance_nm(a, b) * 1852.0 / 100.0;
    if !(m_per_px > 0.0) {
        return None;
    }
    const STEPS: [(f64, &str); 16] = [
        (10.0, "10 m"),
        (20.0, "20 m"),
        (50.0, "50 m"),
        (100.0, "100 m"),
        (200.0, "200 m"),
        (0.25 * 1852.0, "¼ nm"),
        (0.5 * 1852.0, "½ nm"),
        (1852.0, "1 nm"),
        (2.0 * 1852.0, "2 nm"),
        (5.0 * 1852.0, "5 nm"),
        (10.0 * 1852.0, "10 nm"),
        (20.0 * 1852.0, "20 nm"),
        (50.0 * 1852.0, "50 nm"),
        (100.0 * 1852.0, "100 nm"),
        (200.0 * 1852.0, "200 nm"),
        (500.0 * 1852.0, "500 nm"),
    ];
    let (m, label) = STEPS.iter().rev().find(|(m, _)| m / m_per_px <= 100.0).or(STEPS.first())?;
    Some(((m / m_per_px) as f32, label.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip() {
        let p = std::env::temp_dir().join(format!("rustcpn-settings-{}.json", std::process::id()));
        let s = Settings { min_depth: 2.5, pref_depth: 8.0, night: true, advanced_open: true, use_tracks: false, narrow_width_m: 7.5, msaa: 2, high_performance: true, charts_dir: Some("C:\\Charts".into()), styles_dir: Some("/x/style".into()), ..DEFAULTS };
        write_settings(&p, &s).unwrap();
        assert_eq!(read_settings(&p), Some(s));
        // Unknown or missing keys fall back to defaults.
        std::fs::write(&p, r#"{"speed_kn": 7.5, "something_else": 1}"#).unwrap();
        assert_eq!(read_settings(&p), Some(Settings { speed_kn: 7.5, ..DEFAULTS }));
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn bookmarks_round_trip() {
        let p = std::env::temp_dir().join(format!("rustcpn-bm-{}.json", std::process::id()));
        let bms = vec![Bookmark { name: "Sandhamn \"gästhamn\"".into(), lat: 59.2875, lon: 18.9125 }];
        write_bookmarks(&p, &bms).unwrap();
        let back = load_bookmarks(&p);
        std::fs::remove_file(&p).ok();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].name, bms[0].name);
        assert_eq!((back[0].lat, back[0].lon), (59.2875, 18.9125));
    }
}
