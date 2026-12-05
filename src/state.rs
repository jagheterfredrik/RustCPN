//! The app's shared state: the chart's search index and depth grid, the
//! route (planned in the background), saved places and the planner
//! settings. Both layouts drive it: the desktop panel (`ui`) and the phone
//! layout (`mobile`). Widget state of the desktop panel lives in `Tools`
//! too, but only `ui` touches it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use egui::{Color32, Pos2};

use crate::Camera;
use crate::debug::debug;
use crate::draw::ROUTE;
use crate::geo;
use crate::persist::{DEFAULTS, Settings, config_file, load_bookmarks, read_settings};
use crate::render::GpuOptions;
use crate::route::{self, DepthGrid};
use crate::scene::{Proj, Scene};
use crate::search::Index;
use crate::units::{self, M_PER_NM};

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
    /// The home port (one at most).
    pub home: bool,
}

/// What `Tools::route_view` reports. The path is in world units, start and
/// end included.
/// How long after the last plan the depth tiles of its search window are
/// kept (`Tools::tidy_grid`). None on iOS: rasterising them again costs
/// battery, so they stay until the app goes to the background or is low on
/// memory (`Tools::release_grid`)…
const GRID_IDLE: Option<Duration> = if cfg!(target_os = "ios") { None } else { Some(Duration::from_secs(30)) };
/// …or they take more than this.
const GRID_BUDGET: usize = if cfg!(target_os = "ios") { 48 << 20 } else { 192 << 20 };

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
pub(crate) fn smooth_outline(rows: &HashMap<i64, Vec<(i64, i64)>>, cs: f64) -> Vec<[f64; 2]> {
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

pub(crate) enum RouteState {
    Idle,
    Busy,
    Done { plan: Plan, world: Vec<[f64; 2]>, wps: Vec<[f64; 2]>, ms: f64, alt: Option<Alt> },
    Failed(String),
}

/// The other route on offer when the planned one uses a narrow passage.
pub(crate) struct Alt {
    pub(crate) plan: Plan,
    pub(crate) world: Vec<[f64; 2]>,
    /// This one avoids narrow passages (else it is the one through them,
    /// and the route shown avoids them).
    pub(crate) avoids: bool,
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

pub(crate) type Waker = Arc<dyn Fn() + Send + Sync>;

pub struct Tools {
    pub(crate) index: Index,
    pub(crate) grid: Arc<DepthGrid>,

    pub(crate) bookmarks: Vec<Bookmark>,
    pub(crate) bm_path: Option<PathBuf>,
    /// Where settings are saved (None: don't), and what was last saved.
    pub(crate) settings_path: Option<PathBuf>,
    pub(crate) saved: Option<Settings>,
    /// Day/night as loaded from the settings (applied by the caller).
    pub(crate) loaded_night: Option<bool>,
    /// "Advanced routing" is open.
    pub(crate) advanced_open: bool,
    /// The wide layout's side column is shown (remembered).
    pub(crate) column_open: bool,
    /// Desktop panel width (logical px), dragged at its right edge.
    pub(crate) panel_w: f32,
    /// GPU settings as chosen; the caller applies `msaa` live and
    /// `high_performance` at the next start.
    pub gpu_opts: GpuOptions,
    /// The GPU as it is running (filled in by the caller).
    pub gpu: GpuStatus,
    /// North up or course up (leg up on a route), from the compass button.
    pub orient: crate::orient::Mode,
    /// The compass asked for a quick turn to north (the caller takes it).
    pub north_now: bool,
    /// The + / − buttons asked to zoom this many levels, eased about the
    /// middle (or the ship while following); the caller takes it.
    pub zoom_now: f64,
    /// The compass picked course up and asked to follow the ship (the
    /// caller takes it: on a computer it ends a turn by hand).
    pub follow_now: bool,
    /// Desktop: the label flashed beside the compass, and when (egui time).
    pub(crate) compass_hint: Option<(&'static str, f64)>,
    /// The last start of a route other than the own position: (name, lat,
    /// lon), saved with the settings.
    pub(crate) last_start: Option<(String, f64, f64)>,

    pub(crate) a: Option<Marker>,
    pub(crate) b: Option<Marker>,
    /// Colour of the route line (the phone layout draws it blue).
    pub(crate) route_col: Color32,
    /// Planner settings.
    pub(crate) min_depth: f64,
    /// Preferred depth (m; 0 = off).
    pub(crate) pref_depth: f64,
    pub(crate) shore_m: f64,
    /// Fairway preference: % cheaper on charted waterways.
    pub(crate) fairway_pct: f32,
    pub(crate) use_areas: bool,
    pub(crate) use_tracks: bool,
    /// Corner smoothing: % extra cost a straightening shortcut may add.
    pub(crate) smooth_pct: f32,
    pub(crate) speed_kn: f64,
    pub(crate) lock_wait_min: f64,
    /// Least width of a narrow passage (m).
    pub(crate) narrow_width_m: f64,
    pub(crate) proj: Proj,
    pub(crate) route: RouteState,
    pub(crate) job: u64,
    pub(crate) tx: mpsc::Sender<(u64, Result<(Plan, Option<Plan>), String>, f64)>,
    pub(crate) rx: mpsc::Receiver<(u64, Result<(Plan, Option<Plan>), String>, f64)>,
    /// Wakes the event loop when a background route finishes.
    pub waker: Option<Waker>,
    /// Plan routes on the calling thread (headless screenshots).
    pub sync: bool,
    /// When the last plan was asked for, if it may have rasterised depth
    /// tiles that `tidy_grid` has not yet thinned out.
    grid_dirty: Option<Instant>,
    /// Thin them out as soon as no plan is running (`release_grid`).
    grid_release: bool,
    /// Shade grid cells too shallow for the current draught (--grid).
    pub debug_grid: bool,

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
    /// The desktop panel's widget state (only `ui` and the overlay use it).
    pub(crate) panel: crate::ui::Panel,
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
    /// The chart's symbols, for "What's here?" and the chart key.
    pub symbols: &'a mut crate::identify::Symbols,
    /// The chart follows the ship (course up acts only then).
    pub following: bool,
    /// The own ship (world units), with a fix.
    pub ship: Option<[f64; 2]>,
}

impl View<'_> {
    pub(crate) fn project(&self, w: [f64; 2]) -> Pos2 {
        let p = self.cam.world_to_screen(w, self.vp);
        Pos2::new(p[0] as f32, p[1] as f32)
    }
    /// A bearing (°) as an angle on screen (radians clockwise from up),
    /// with the chart turned.
    pub(crate) fn screen_angle(&self, bearing: f64) -> f32 {
        (bearing - self.cam.rot).to_radians() as f32
    }
    /// The chart's rotation (°, the bearing at the top).
    pub(crate) fn rotation(&self) -> f64 {
        self.cam.rot
    }
    /// Puts world point `w` at screen point `at` (logical px).
    pub(crate) fn place(&mut self, w: [f64; 2], at: [f64; 2]) {
        let d = self.cam.to_world_vec([at[0] - self.vp[0] / 2.0, at[1] - self.vp[1] / 2.0]);
        self.cam.center = [w[0] - d[0], w[1] - d[1]];
    }
    pub(crate) fn latlon(&self, w: [f64; 2]) -> (f64, f64) {
        let (lon, lat) = self.scene.to_lonlat(w);
        (lat, lon)
    }
    pub(crate) fn world(&self, lat: f64, lon: f64) -> [f64; 2] {
        crate::lonlat_to_world(self.scene, lon, lat)
    }
    pub(crate) fn fly_to(&mut self, w: [f64; 2], min_zoom: f64) {
        self.cam.center = w;
        if self.cam.zoom() < min_zoom {
            self.cam.set_zoom(min_zoom);
        }
    }
    pub(crate) fn pos_text(&self, w: [f64; 2]) -> String {
        let (lat, lon) = self.latlon(w);
        geo::fmt_pos(lat, lon)
    }
}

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
            bookmarks,
            bm_path,
            settings_path,
            saved: None,
            loaded_night: None,
            advanced_open: false,
            column_open: DEFAULTS.column_open,
            panel_w: DEFAULTS.panel_w,
            gpu_opts: GpuOptions { msaa: DEFAULTS.msaa, high_performance: DEFAULTS.high_performance },
            gpu: GpuStatus::default(),
            orient: DEFAULTS.orient,
            north_now: false,
            zoom_now: 0.0,
            follow_now: false,
            compass_hint: None,
            last_start: None,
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
            grid_dirty: None,
            grid_release: false,
            debug_grid: false,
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

            panel: crate::ui::Panel::new(),
        };
        if let Some(st) = loaded {
            t.apply(&st);
            t.loaded_night = Some(st.night);
            t.saved = Some(st);
        }
        t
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
        self.panel.highlight.as_mut().map(remap);
        self.index = index;
        self.grid = Arc::new(grid);
        self.proj = new;
        self.panel.chart_changed();
        self.request_route();
    }

    /// A chart or style is loading.
    pub(crate) fn loading(&self) -> bool {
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
        if to {
            self.b = Some(m)
        } else {
            self.a = Some(m)
        }
        self.request_route();
    }

    /// Whether the start and the destination are set.
    pub fn ends(&self) -> (bool, bool) {
        (self.a.is_some(), self.b.is_some())
    }

    /// The start and the destination, if set.
    pub(crate) fn end_markers(&self) -> (Option<&Marker>, Option<&Marker>) {
        (self.a.as_ref(), self.b.as_ref())
    }

    /// Sets the start; `remember`: as the last start used (not the own
    /// position).
    pub(crate) fn set_start(&mut self, m: Marker, remember: bool) {
        if remember {
            self.remember_start(&m);
        }
        self.set_end(false, m);
    }

    /// Keeps `m` as the last start used.
    pub(crate) fn remember_start(&mut self, m: &Marker) {
        let (lon, lat) = self.proj.to_lonlat(m.world);
        self.last_start = Some((m.name.clone(), lat, lon));
    }

    /// Unsets the start, keeping the destination.
    pub(crate) fn clear_start(&mut self) {
        self.a = None;
        self.request_route();
    }

    /// The last start used other than the own position.
    pub(crate) fn last_start(&self) -> Option<Marker> {
        self.last_start.as_ref().map(|(name, lat, lon)| Marker { name: name.clone(), world: self.proj.to_world(*lon, *lat) })
    }

    /// Is there charted water within about `m` metres of `w`?
    pub(crate) fn near_water(&self, w: [f64; 2], m: f64) -> bool {
        let cs = DepthGrid::cell_size();
        let (_, lat) = self.proj.to_lonlat(w);
        let cell_m = 40_075_016.686 * lat.to_radians().cos() / (1u64 << self.proj.zoom) as f64 * (cs / crate::scene::TILE);
        let r = (m / cell_m).ceil().clamp(1.0, 64.0) as i64;
        let (cx, cy) = DepthGrid::to_cell(w);
        (-r..=r).any(|dy| (-r..=r).any(|dx| dx * dx + dy * dy <= r * r && self.grid.at(cx + dx, cy + dy) & route::DEPTH >= 1))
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
            let edge: Vec<(i64, i64)> =
                grown.iter().flat_map(|&c| n8(c)).filter(|n| !grown.contains(n) && near_d.contains_key(n) && ok(*n)).collect();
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
        if debug().zone_set {
            eprintln!(
                "safe zone {half_m} m: {} rows, {} triangles in {:.0} ms",
                rows.len(),
                tris.len() / 3,
                t0.elapsed().as_secs_f64() * 1000.0
            );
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
            RouteState::Done { plan, world, .. } => {
                RouteView::Done { path: world, distance_m: plan.distance_m, sail_s: plan.sail_s, wait_s: plan.wait_s }
            }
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
                    plan.distance_m / M_PER_NM,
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
                        alt.plan.distance_m / M_PER_NM,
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

    pub(crate) fn request_route(&mut self) {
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
            lock_cost: (lock_wait_s * units::kn_to_ms(speed.max(0.1)) / cell_m) as f32,
            // Narrow passages are looked for; the route avoiding them is
            // planned too where one is used (`route::alternative`).
            narrow: true,
            // Metres to world units (a cell is `cell_m` metres).
            min_width: self.narrow_width_m.max(0.0) * DepthGrid::cell_size() / cell_m,
        };
        let grid = self.grid.clone();
        self.grid_dirty = Some(Instant::now());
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

    pub(crate) fn poll_route(&mut self) {
        self.tidy_grid();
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
                self.panel.route_done();
            }
        }
    }

    /// Drops the depth tiles plans rasterised for their search, except
    /// along the route (and the alternative), which stay for the safe zone
    /// and for planning again nearby. Not straight after a plan, so that
    /// planning again as a marker is moved or a setting changed reuses the
    /// search window: when asked to (`release_grid`), once routing has been
    /// left alone for `GRID_IDLE` (not on iOS), or when the tiles pass
    /// `GRID_BUDGET`; and only when no plan is running.
    fn tidy_grid(&mut self) {
        let Some(asked) = self.grid_dirty else { return };
        let due = self.grid_release || GRID_IDLE.is_some_and(|d| asked.elapsed() >= d) || self.grid.bytes() > GRID_BUDGET;
        if !due {
            return;
        }
        // A plan still running holds the grid too.
        let Some(grid) = Arc::get_mut(&mut self.grid) else { return };
        let mut paths: Vec<&[[f64; 2]]> = Vec::new();
        if let RouteState::Done { world, alt, .. } = &self.route {
            paths.push(world);
            if let Some(a) = alt {
                paths.push(&a.world);
            }
        }
        grid.keep_near(&paths);
        self.grid_dirty = None;
        self.grid_release = false;
    }

    /// The app is going to the background or is low on memory: drops the
    /// depth tiles of past searches now (those along the route stay), or as
    /// soon as the plan still running is done.
    pub fn release_grid(&mut self) {
        if self.grid_dirty.is_some() {
            self.grid_release = true;
            self.tidy_grid();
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

    /// Saved places.
    pub fn saved(&self) -> &[Bookmark] {
        &self.bookmarks
    }

    /// Saves the place at `w` under `name` (or the nearest place's name).
    pub(crate) fn save_place(&mut self, v: &View, name: Option<String>, w: [f64; 2]) {
        self.add_bookmark(v, name, w);
        self.panel.renaming = None;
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

    /// The home port: the saved place flagged as home.
    pub(crate) fn home(&self) -> Option<usize> {
        self.bookmarks.iter().position(|b| b.home)
    }

    /// Makes saved place `i` the home port (none: no home port).
    pub(crate) fn set_home(&mut self, i: Option<usize>) {
        for (k, b) in self.bookmarks.iter_mut().enumerate() {
            b.home = Some(k) == i;
        }
        self.save_bookmarks();
    }

    /// Whether `w` is at the home port (within `start::SAME_M`).
    pub(crate) fn is_home(&self, w: [f64; 2]) -> bool {
        let (lon, lat) = self.proj.to_lonlat(w);
        self.home()
            .is_some_and(|i| crate::gps::distance((lon, lat), (self.bookmarks[i].lon, self.bookmarks[i].lat)) <= crate::start::SAME_M)
    }

    pub fn forget_place(&mut self, i: usize) {
        if i < self.bookmarks.len() {
            self.bookmarks.remove(i);
            self.save_bookmarks();
        }
    }

    pub(crate) fn add_bookmark(&mut self, v: &View, name: Option<String>, w: [f64; 2]) {
        let (lat, lon) = v.latlon(w);
        let name = name.unwrap_or_else(|| match self.index.nearest([w[0] as f32, w[1] as f32], (crate::scene::TILE * 0.8) as f32) {
            Some(p) => p.name.clone(),
            None => format!("Position {}", self.bookmarks.len() + 1),
        });
        self.bookmarks.push(Bookmark { name, lat, lon, home: false });
        self.panel.renaming = Some(self.bookmarks.len() - 1);
        self.save_bookmarks();
    }
}

/// The panel's view of a planned route.
pub(crate) fn make_plan(r: &route::Route, grid: &DepthGrid, proj: Proj, speed_kn: f64, lock_wait_s: f64) -> Plan {
    let ll = |w: &[f64; 2]| {
        let (lon, lat) = proj.to_lonlat(*w);
        (lat, lon)
    };
    let path: Vec<(f64, f64)> = r.points.iter().map(ll).collect();
    let leg = |i: usize| geo::distance_nm(path[i], path[i + 1]) * M_PER_NM;
    let distance_m: f64 = (0..path.len().saturating_sub(1)).map(leg).sum();
    let n = path.len();
    let connect_m = (if r.snapped.0 && n > 2 { leg(0) } else { 0.0 }, if r.snapped.1 && n > 2 { leg(n - 2) } else { 0.0 });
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
        let len_m = geo::distance_nm(from, to) * M_PER_NM;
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
        let len_m = geo::distance_nm(from, to) * M_PER_NM;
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
        sail_s: distance_m / units::kn_to_ms(speed_kn.max(0.1)),
        wait_s: locks.iter().fold(0.0, |a, l| a + l.wait_s),
        locks,
        warnings,
        fairway_m: r.on_waterway * distance_m,
        connect_m,
        expanded: r.expanded,
    }
}

fn short_pos(v: &View, w: [f64; 2]) -> String {
    let (lat, lon) = v.latlon(w);
    format!("{:.4}, {:.4}", lat, lon)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::TILE;

    /// Tools over a lazy 8×8-tile grid of open 10 m water, planning on the
    /// calling thread.
    fn tools() -> Tools {
        let present = (0..8).flat_map(|y| (0..8).map(move |x| (x, y)));
        let grid = DepthGrid::lazy(
            8,
            8,
            present,
            Box::new(|_| {
                let mut t = route::TileRaster::with_cells(route::CELLS);
                t.cells.fill(route::depth_code(10.0));
                Some(t)
            }),
        );
        let mut t = Tools::new(crate::search::Index::build(Vec::new(), 1.0), grid, Proj { zoom: 14, origin: (8800, 4700) }, false);
        t.sync = true;
        t
    }

    #[test]
    fn search_window_stays_until_released_then_only_the_route_corridor() {
        let mut t = tools();
        let m = |x: f64, y: f64| Marker { name: String::new(), world: [x * TILE, y * TILE] };
        t.set_route(m(0.5, 0.5), m(1.5, 0.5));
        assert!(matches!(t.route, RouteState::Done { .. }));
        let window = t.grid.tiles_loaded().0;
        assert!(window > 6, "{window}");
        // Planning again nearby, and frames going by: the window stays.
        t.set_route(m(0.5, 0.6), m(1.5, 0.6));
        t.poll();
        t.poll();
        assert_eq!(t.grid.tiles_loaded().0, window);
        // Background or memory warning: the tiles within one of the route
        // (two tiles wide, at the top edge) stay.
        t.release_grid();
        assert_eq!(t.grid.tiles_loaded().0, 6);
        // Nothing planned since: nothing more to do.
        t.release_grid();
        assert_eq!(t.grid.tiles_loaded().0, 6);
    }
}
