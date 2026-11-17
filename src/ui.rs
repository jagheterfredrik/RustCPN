//! The tool panel drawn with egui on top of the chart: place search, saved
//! positions and the A→B route planner, plus their markers on the map and the
//! right-click menu.

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Instant;

use egui::{Align2, Color32, FontId, Key, Pos2, RichText, Stroke, Vec2};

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

enum RouteState {
    Idle,
    Busy,
    Done { plan: Plan, world: Vec<[f64; 2]>, wps: Vec<[f64; 2]>, ms: f64 },
    Failed(String),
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
    /// Last search result picked, marked on the chart.
    highlight: Option<Marker>,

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
    /// Settings window is open.
    settings_open: bool,
    /// GPU settings as chosen; the caller applies `msaa` live and
    /// `high_performance` at the next start.
    pub gpu_opts: GpuOptions,
    /// The GPU as it is running (filled in by the caller).
    pub gpu: GpuStatus,

    a: Option<Marker>,
    b: Option<Marker>,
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
    proj: Proj,
    route: RouteState,
    job: u64,
    tx: mpsc::Sender<(u64, Result<Plan, String>, f64)>,
    rx: mpsc::Receiver<(u64, Result<Plan, String>, f64)>,
    /// Wakes the event loop when a background route finishes.
    pub waker: Option<Waker>,
    /// Plan routes on the calling thread (headless screenshots).
    pub sync: bool,
    /// Shade grid cells too shallow for the current draught (--grid).
    pub debug_grid: bool,

    /// Right-click menu: screen position and world point.
    menu: Option<(Pos2, [f64; 2])>,
    night: Option<bool>,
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
    pub night: bool,
}

impl View<'_> {
    fn project(&self, w: [f64; 2]) -> Pos2 {
        Pos2::new(
            ((w[0] - self.cam.center[0]) * self.cam.scale + self.vp[0] / 2.0) as f32,
            ((w[1] - self.cam.center[1]) * self.cam.scale + self.vp[1] / 2.0) as f32,
        )
    }
    fn latlon(&self, w: [f64; 2]) -> (f64, f64) {
        let (lon, lat) = self.scene.to_lonlat(w);
        (lat, lon)
    }
    fn world(&self, lat: f64, lon: f64) -> [f64; 2] {
        crate::lonlat_to_world(self.scene, lon, lat)
    }
    fn fly_to(&mut self, w: [f64; 2], min_zoom: f64) {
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
            highlight: None,
            bookmarks,
            bm_path,
            renaming: None,
            settings_path,
            saved: None,
            loaded_night: None,
            advanced_open: false,
            settings_open: false,
            gpu_opts: GpuOptions { msaa: DEFAULTS.msaa, high_performance: DEFAULTS.high_performance },
            gpu: GpuStatus::default(),
            a: None,
            b: None,
            min_depth: DEFAULTS.min_depth,
            pref_depth: DEFAULTS.pref_depth,
            shore_m: DEFAULTS.shore_m,
            fairway_pct: DEFAULTS.fairway_pct,
            use_areas: DEFAULTS.use_areas,
            use_tracks: DEFAULTS.use_tracks,
            smooth_pct: DEFAULTS.smooth_pct,
            speed_kn: DEFAULTS.speed_kn,
            lock_wait_min: DEFAULTS.lock_wait_min,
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
            night,
            advanced_open: self.advanced_open,
            msaa: self.gpu_opts.msaa,
            high_performance: self.gpu_opts.high_performance,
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
        self.advanced_open = s.advanced_open;
        self.gpu_opts = GpuOptions { msaa: s.msaa, high_performance: s.high_performance };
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

    pub fn set_route(&mut self, a: Marker, b: Marker) {
        self.a = Some(a);
        self.b = Some(b);
        self.request_route();
    }

    /// One-paragraph description of the current route (headless runs).
    pub fn route_summary(&self) -> Option<String> {
        match &self.route {
            RouteState::Done { plan, wps, ms, .. } => {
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
                Some(s)
            }
            RouteState::Failed(e) => Some(format!("route failed: {e}")),
            _ => None,
        }
    }

    /// A route is being planned (the spinner needs frames).
    pub fn busy(&self) -> bool {
        matches!(self.route, RouteState::Busy)
    }

    /// Esc: close the menu if open. Returns true if it did something.
    pub fn escape(&mut self) -> bool {
        self.menu.take().is_some()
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
        };
        let grid = self.grid.clone();
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        let work = move || {
            let t = Instant::now();
            let r = route::plan(&grid, a, b, prefs).map(|r| make_plan(&r, &grid, proj, speed, lock_wait_s));
            let _ = tx.send((job, r, t.elapsed().as_secs_f64() * 1000.0));
            if let Some(w) = waker {
                w();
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
                    Ok(plan) => {
                        let world: Vec<[f64; 2]> = plan.path.iter().map(w).collect();
                        let wps = world.clone();
                        RouteState::Done { plan, world, wps, ms }
                    }
                    Err(e) => RouteState::Failed(e),
                };
            }
        }
    }

    /// A name for a clicked point: the nearest place within ~1 km, else
    /// short coordinates.
    fn name_for(&self, v: &View, w: [f64; 2]) -> String {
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
        if self.night != Some(v.night) {
            ctx.set_visuals(if v.night { egui::Visuals::dark() } else { egui::Visuals::light() });
            self.night = Some(v.night);
        }
        let before = (v.cam.center, v.cam.scale);

        // "/" or Cmd/Ctrl+F focuses the search box.
        if !ctx.wants_keyboard_input()
            && ctx.input(|i| i.key_pressed(Key::Slash) || (i.modifiers.command && i.key_pressed(Key::F)))
        {
            self.focus_search = true;
        }

        self.paint_overlay(ctx, v);

        egui::Window::new("Chart tools")
            .anchor(Align2::LEFT_TOP, Vec2::new(10.0, 10.0))
            .default_width(300.0)
            .resizable(false)
            .collapsible(true)
            .show(ctx, |ui| {
                ui.set_width(300.0);
                self.search_ui(ui, v);
                ui.separator();
                egui::CollapsingHeader::new(RichText::new("Saved positions").strong())
                    .default_open(true)
                    .show(ui, |ui| self.bookmarks_ui(ui, v));
                egui::CollapsingHeader::new(RichText::new("Route").strong())
                    .default_open(true)
                    .show(ui, |ui| self.route_ui(ui, v));
                ui.separator();
                if ui.selectable_label(self.settings_open, "⚙ Settings").clicked() {
                    self.settings_open = !self.settings_open;
                }
            });

        let mut open = self.settings_open;
        egui::Window::new("Settings")
            .open(&mut open)
            .default_pos(Pos2::new(330.0, 10.0))
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| self.settings_ui(ui));
        self.settings_open = open;

        self.menu_ui(ctx, v);
        self.save_settings(ctx, v.night);
        before != (v.cam.center, v.cam.scale)
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        ui.set_width(260.0);
        ui.label(RichText::new("Display").strong());
        let name = |n: u32| if n == 1 { "Off".to_string() } else { format!("{n}×") };
        ui.horizontal(|ui| {
            ui.label("Anti-aliasing");
            egui::ComboBox::from_id_salt("msaa").selected_text(name(self.gpu_opts.msaa)).show_ui(ui, |ui| {
                for n in MSAA_CHOICES {
                    let ok = self.gpu.msaa_counts.is_empty() || self.gpu.msaa_counts.contains(&n);
                    ui.add_enabled_ui(ok, |ui| ui.selectable_value(&mut self.gpu_opts.msaa, n, name(n)))
                        .response
                        .on_disabled_hover_text("Not supported by this GPU");
                }
            });
        });
        if self.gpu.active_msaa != 0 && self.gpu.active_msaa != self.gpu_opts.msaa {
            ui.colored_label(WARN_COL, format!("Running at {} now.", name(self.gpu.active_msaa)));
        }
        ui.small("Smoother edges cost GPU time on every redraw. Lower saves battery.");

        ui.add_space(8.0);
        ui.label(RichText::new("GPU").strong());
        ui.radio_value(&mut self.gpu_opts.high_performance, false, "Low power")
            .on_hover_text("Prefer the integrated GPU. Best for battery.");
        ui.radio_value(&mut self.gpu_opts.high_performance, true, "High performance")
            .on_hover_text("Prefer a discrete GPU if there is one.");
        if self.gpu_opts.high_performance != self.gpu.started_high_performance {
            ui.colored_label(WARN_COL, "Takes effect after restart.");
        }
        if !self.gpu.name.is_empty() {
            ui.small(format!("In use: {}", self.gpu.name));
        }
    }

    fn search_ui(&mut self, ui: &mut egui::Ui, v: &mut View) {
        let id = egui::Id::new("search");
        let edit = egui::TextEdit::singleline(&mut self.query)
            .id(id)
            .hint_text("🔍 Search places, or type a position")
            .desired_width(f32::INFINITY);
        let resp = ui.add(edit);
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
        if self.query.trim().is_empty() {
            ui.small(format!("{} named places · / to search", self.index.len()));
            return;
        }

        let n = self.results.len() + self.coord_hit.is_some() as usize;
        let focused = resp.has_focus() || resp.lost_focus();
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
        let enter = focused && ui.input(|i| i.key_pressed(Key::Enter));

        if n == 0 {
            ui.weak("No matches");
            return;
        }
        let mut pick: Option<(Marker, f64)> = None;
        let mut action: Option<(Marker, char)> = None;
        egui::ScrollArea::vertical().max_height(240.0).id_salt("results").show(ui, |ui| {
            let mut row = 0usize;
            if let Some((lat, lon)) = self.coord_hit {
                let m = Marker { name: geo::fmt_pos(lat, lon), world: v.world(lat, lon) };
                let r = result_row(ui, &format!("📍 {}", m.name), "Position", self.sel == row, &mut action, &m);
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
                let r = result_row(ui, &p.name, &sub, self.sel == row, &mut action, &m);
                if r.clicked() || (enter && self.sel == row) {
                    let z = if p.kind == "Sea area" || p.kind == "Place" { 13.0 } else { 14.5 };
                    pick = Some((m, z));
                }
                row += 1;
            }
        });
        if let Some((m, z)) = pick {
            v.fly_to(m.world, z);
            self.highlight = Some(m);
            resp.surrender_focus();
        }
        if let Some((m, what)) = action {
            match what {
                'A' => {
                    self.a = Some(m);
                    self.request_route();
                }
                'B' => {
                    self.b = Some(m);
                    self.request_route();
                }
                _ => {
                    let w = m.world;
                    self.add_bookmark(v, Some(m.name), w);
                    self.renaming = None;
                }
            }
        }
    }

    fn bookmarks_ui(&mut self, ui: &mut egui::Ui, v: &mut View) {
        ui.horizontal(|ui| {
            if ui.button("⭐ Save view centre").clicked() {
                let c = v.cam.center;
                self.add_bookmark(v, None, c);
            }
            if self.bookmarks.is_empty() {
                ui.weak("or right-click the chart");
            }
        });
        let mut remove = None;
        let mut changed = false;
        let mut set: Option<(Marker, char)> = None;
        egui::ScrollArea::vertical().max_height(200.0).id_salt("bookmarks").show(ui, |ui| {
            for (i, bm) in self.bookmarks.iter_mut().enumerate() {
                let w = crate::lonlat_to_world(v.scene, bm.lon, bm.lat);
                ui.horizontal(|ui| {
                    if self.renaming == Some(i) {
                        let r = ui.add(egui::TextEdit::singleline(&mut bm.name).desired_width(150.0));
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
                            .on_hover_text(format!("{}\nClick to go there, double-click to rename", geo::fmt_pos(bm.lat, bm.lon)));
                        if r.double_clicked() {
                            self.renaming = Some(i);
                        } else if r.clicked() {
                            v.fly_to(w, 13.0);
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("🗑").on_hover_text("Delete").clicked() {
                            remove = Some(i);
                        }
                        let m = Marker { name: bm.name.clone(), world: w };
                        if ui.small_button("B").on_hover_text("Route to here").clicked() {
                            set = Some((m.clone(), 'B'));
                        }
                        if ui.small_button("A").on_hover_text("Route from here").clicked() {
                            set = Some((m, 'A'));
                        }
                    });
                });
                ui.label(RichText::new(geo::fmt_pos(bm.lat, bm.lon)).small().weak());
            }
        });
        if let Some(i) = remove {
            self.bookmarks.remove(i);
            self.renaming = None;
            changed = true;
        }
        if changed {
            self.save_bookmarks();
        }
        if let Some((m, w)) = set {
            if w == 'A' {
                self.a = Some(m);
            } else {
                self.b = Some(m);
            }
            self.request_route();
        }
    }

    fn route_ui(&mut self, ui: &mut egui::Ui, v: &mut View) {
        let mut replan = false;
        for (label, col, which) in [("A", A_COL, 'A'), ("B", B_COL, 'B')] {
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).color(col).strong());
                let slot = if which == 'A' { &mut self.a } else { &mut self.b };
                match slot {
                    Some(m) => {
                        let tip = v.pos_text(m.world);
                        let world = m.world;
                        let name = m.name.clone();
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("✖").on_hover_text("Clear").clicked() {
                                *slot = None;
                                replan = true;
                            }
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                let r = ui.add(egui::Label::new(name).sense(egui::Sense::click()).truncate());
                                if r.on_hover_text(tip).clicked() {
                                    v.fly_to(world, 12.0);
                                }
                            });
                        });
                    }
                    None => {
                        ui.weak("right-click the chart, or use A/B in search");
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            if ui.add_enabled(self.a.is_some() || self.b.is_some(), egui::Button::new("⇅ Swap")).clicked() {
                std::mem::swap(&mut self.a, &mut self.b);
                replan = true;
            }
            if ui.add_enabled(self.a.is_some() || self.b.is_some(), egui::Button::new("Clear")).clicked() {
                self.a = None;
                self.b = None;
                replan = true;
            }
        });
        let changed = |r: egui::Response| r.drag_stopped() || (r.changed() && !r.dragged());
        ui.horizontal(|ui| {
            ui.label("Min depth");
            replan |= changed(ui.add(egui::DragValue::new(&mut self.min_depth).range(0.0..=30.0).speed(0.1).suffix(" m")).on_hover_text(
                "Uses depth areas whose shallowest depth is at least this.\nSwedish charts step 0 / 3 / 6 / 10 m.",
            ));
            ui.label("Speed");
            // Speed sets the time, and how much a lock's wait weighs.
            replan |= changed(ui.add(egui::DragValue::new(&mut self.speed_kn).range(0.5..=60.0).speed(0.1).suffix(" kn")));
        });
        let advanced = egui::CollapsingHeader::new("Advanced routing").id_salt("advanced_routing").default_open(self.advanced_open).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Prefer depth");
                let r = ui.add(egui::Slider::new(&mut self.pref_depth, 0.0..=20.0).step_by(0.5).suffix(" m")).on_hover_text(
                    "Water charted shallower than this (but at least Min depth) costs more:\n\
                     up to 50 % more at Min depth, fading out at this depth. Keeps the route\n\
                     off shallow banks and corners when deeper water is close by.\n\
                     At or below Min depth: off.",
                );
                if r.drag_stopped() || (r.changed() && !r.dragged()) {
                    replan = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label("Keep from shore");
                let r = ui.add(egui::Slider::new(&mut self.shore_m, 0.0..=300.0).step_by(5.0).suffix(" m")).on_hover_text(
                    "Water closer than this to land or too-shallow water costs more, the closer the more.\n\
                     0 m: no margin. Narrow channels are still used when there is no other way.",
                );
                if r.drag_stopped() || (r.changed() && !r.dragged()) {
                    replan = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label("Prefer fairways");
                let r = ui.add(egui::Slider::new(&mut self.fairway_pct, 0.0..=50.0).step_by(5.0).suffix(" %")).on_hover_text(
                    "How much cheaper charted waterways are than other water.\n\
                     Higher sticks to them more closely (and steps between them more sharply);\n\
                     0 % with 0 m from shore gives the shortest path.",
                );
                if r.drag_stopped() || (r.changed() && !r.dragged()) {
                    replan = true;
                }
            });
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                replan |= ui
                    .checkbox(&mut self.use_areas, "Fairway areas")
                    .on_hover_text("Charted fairways (FAIRWY).")
                    .changed();
                replan |= ui
                    .checkbox(&mut self.use_tracks, "Tracks & routes")
                    .on_hover_text("~40 m either side of recommended tracks, navigation lines and deep-water routes,\nand the area of two-way route parts.")
                    .changed();
            });
            ui.horizontal(|ui| {
                ui.label("Corner smoothing");
                let r = ui.add(egui::Slider::new(&mut self.smooth_pct, 0.0..=20.0).step_by(1.0).suffix(" %")).on_hover_text(
                    "Straightening may cut a corner if that costs at most this much more\n\
                     than the stretch it replaces. Higher: fewer legs and kinks, a little\n\
                     less time on fairways.",
                );
                if r.drag_stopped() || (r.changed() && !r.dragged()) {
                    replan = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label("Lock wait");
                replan |= changed(ui.add(egui::DragValue::new(&mut self.lock_wait_min).range(0.0..=600.0).suffix(" min")).on_hover_text(
                    "Added to the time per lock, and counted in choosing the route\n(as the distance you would sail meanwhile).",
                ));
            });
        });
        self.advanced_open = advanced.openness > 0.5;

        if replan {
            self.request_route();
        }
        self.route_result_ui(ui, v);
    }

    fn route_result_ui(&mut self, ui: &mut egui::Ui, v: &mut View) {
        match &self.route {
            RouteState::Idle => {
                ui.weak("Set a start (A) and destination (B) to plan a route through water.");
            }
            RouteState::Busy => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Planning…");
                });
            }
            RouteState::Failed(e) => {
                ui.colored_label(B_COL, e);
                if let (Some(a), Some(b)) = (&self.a, &self.b) {
                    let d = geo::distance_nm(v.latlon(a.world), v.latlon(b.world));
                    ui.weak(format!("Straight line: {}", fmt_nm(d)));
                }
            }
            RouteState::Done { plan, world, wps, ms } => {
                let legs = legs(v, wps);
                let nm = plan.distance_m / 1852.0;
                let total_h = (plan.sail_s + plan.wait_s) / 3600.0;
                ui.label(RichText::new(format!("{} · {} · {} legs", fmt_nm(nm), fmt_duration(total_h), legs.len())).strong());
                let waits = if plan.wait_s > 0.0 { format!(" + {} waiting", fmt_duration(plan.wait_s / 3600.0)) } else { String::new() };
                ui.weak(format!(
                    "{} under way at {:.1} kn{waits} · {:.0}% on fairways/tracks · {:.0} ms",
                    fmt_duration(plan.sail_s / 3600.0),
                    self.speed_kn,
                    if plan.distance_m > 0.0 { plan.fairway_m / plan.distance_m * 100.0 } else { 0.0 },
                    ms
                ));
                for l in &plan.locks {
                    let r = ui.add(
                        egui::Label::new(format!("🔒 {} — lock, ~{:.0} min", l.name, l.wait_s / 60.0))
                            .sense(egui::Sense::click())
                            .truncate(),
                    );
                    if r.on_hover_text("Show on chart").clicked() {
                        let w = self.proj.to_world(l.lon, l.lat);
                        v.fly_to(w, 15.0);
                    }
                }
                for w in &plan.warnings {
                    ui.colored_label(WARN_COL, format!("⚠ {w}"));
                }
                ui.horizontal(|ui| {
                    if ui.button("Fit route").clicked() {
                        fit(v, world);
                    }
                });
                egui::CollapsingHeader::new("Legs").id_salt("legs").show(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                        egui::Grid::new("legs_grid").striped(true).num_columns(3).show(ui, |ui| {
                            ui.weak("#");
                            ui.weak("Course");
                            ui.weak("Distance");
                            ui.end_row();
                            for (i, (brg, d)) in legs.iter().enumerate() {
                                ui.label(format!("{}", i + 1));
                                ui.label(format!("{:03.0}°T", brg));
                                ui.label(fmt_nm(*d));
                                ui.end_row();
                            }
                        });
                    });
                });
            }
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
        for y in c0.1..=c1.1 {
            for x in c0.0..=c1.0 {
                let c = self.grid.at(x, y);
                let col = if self.grid.is_lock(x, y) {
                    lock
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

    fn paint_overlay(&self, ctx: &egui::Context, v: &View) {
        let painter = ctx.layer_painter(egui::LayerId::background());
        let halo = if v.night { Color32::from_black_alpha(200) } else { Color32::from_white_alpha(220) };
        let text_col = if v.night { Color32::from_gray(220) } else { Color32::from_gray(20) };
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

        // Route line.
        if let RouteState::Done { plan, world, .. } = &self.route {
            let pts: Vec<Pos2> = world.iter().map(|&p| v.project(p)).collect();
            if pts.len() >= 2 {
                // Connector legs from A / B to the graph are dashed.
                let sa = plan.connect_m.0 > 1.0 && pts.len() > 2;
                let sb = plan.connect_m.1 > 1.0 && pts.len() > 2;
                let dash = |a: Pos2, b: Pos2| {
                    painter.extend(egui::Shape::dashed_line(&[a, b], Stroke::new(2.0_f32, ROUTE), 6.0, 5.0));
                };
                if sa {
                    dash(pts[0], pts[1]);
                }
                if sb {
                    dash(pts[pts.len() - 2], pts[pts.len() - 1]);
                }
                let main = pts[sa as usize..pts.len() - sb as usize].to_vec();
                painter.add(egui::Shape::line(main.clone(), Stroke::new(6.0_f32, halo)));
                painter.add(egui::Shape::line(main, Stroke::new(3.0_f32, ROUTE)));
                // Locks and bridges on the way.
                for c in &plan.locks {
                    let p = v.project(self.proj.to_world(c.lon, c.lat));
                    let col = if c.wait_s > 0.0 { WARN_COL } else { ROUTE };
                    painter.rect(egui::Rect::from_center_size(p, Vec2::splat(9.0)), 2.0, halo, Stroke::new(2.0_f32, col), egui::StrokeKind::Middle);
                }
            }
        } else if let (Some(a), Some(b)) = (&self.a, &self.b) {
            // Busy or failed: dashed straight line for reference.
            let (pa, pb) = (v.project(a.world), v.project(b.world));
            painter.extend(egui::Shape::dashed_line(&[pa, pb], Stroke::new(2.0_f32, ROUTE.gamma_multiply(0.7)), 8.0, 6.0));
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
) -> egui::Response {
    let r = ui
        .horizontal(|ui| {
            let w = ui.available_width() - 72.0;
            let (rect, r) = ui.allocate_exact_size(Vec2::new(w, 32.0), egui::Sense::click());
            let vis = ui.visuals();
            if selected || r.hovered() {
                let fill = if selected { vis.selection.bg_fill } else { vis.widgets.hovered.weak_bg_fill };
                ui.painter().rect_filled(rect, 4.0, fill);
            }
            let strong = if selected { vis.selection.stroke.color } else { vis.strong_text_color() };
            let clip = ui.painter().with_clip_rect(rect.shrink(2.0));
            clip.text(rect.left_top() + Vec2::new(6.0, 3.0), Align2::LEFT_TOP, title, FontId::proportional(13.5), strong);
            let sub_col = if selected { strong.gamma_multiply(0.75) } else { vis.weak_text_color() };
            clip.text(rect.left_bottom() + Vec2::new(6.0, -3.0), Align2::LEFT_BOTTOM, sub, FontId::proportional(10.5), sub_col);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("⭐").on_hover_text("Save position").clicked() {
                    *action = Some((m.clone(), 'S'));
                }
                if ui.small_button("B").on_hover_text("Route to here").clicked() {
                    *action = Some((m.clone(), 'B'));
                }
                if ui.small_button("A").on_hover_text("Route from here").clicked() {
                    *action = Some((m.clone(), 'A'));
                }
            });
            r.on_hover_text(title)
        })
        .inner;
    if selected && ui.input(|i| i.key_pressed(Key::ArrowDown) || i.key_pressed(Key::ArrowUp)) {
        r.scroll_to_me(None);
    }
    r
}

fn star(p: &egui::Painter, c: Pos2, r: f32, fill: Color32, stroke: Stroke) {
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

/// A file in RustCPN's settings folder (`~/Library/Application Support/RustCPN/`,
/// on Linux `$XDG_CONFIG_HOME/RustCPN/`), or the path in `env` if set.
fn config_file(env: &str, name: &str) -> Option<PathBuf> {
    if let Ok(p) = std::env::var(env) {
        return Some(p.into());
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let base = if cfg!(target_os = "macos") {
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
    pub night: bool,
    pub advanced_open: bool,
    /// MSAA samples per pixel (1 = off).
    pub msaa: u32,
    /// Prefer the discrete GPU.
    pub high_performance: bool,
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
    night: false,
    advanced_open: false,
    msaa: 4,
    high_performance: false,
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
        night: flag("night", d.night),
        advanced_open: flag("advanced_routing_open", d.advanced_open),
        msaa: v
            .get("msaa_samples")
            .and_then(|x| x.as_u64())
            .map(|n| n as u32)
            .filter(|n| MSAA_CHOICES.contains(n))
            .unwrap_or(d.msaa),
        high_performance: flag("high_performance_gpu", d.high_performance),
    })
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
        "night": s.night,
        "advanced_routing_open": s.advanced_open,
        "msaa_samples": s.msaa,
        "high_performance_gpu": s.high_performance,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip() {
        let p = std::env::temp_dir().join(format!("rustcpn-settings-{}.json", std::process::id()));
        let s = Settings { min_depth: 2.5, pref_depth: 8.0, night: true, advanced_open: true, use_tracks: false, msaa: 2, high_performance: true, ..DEFAULTS };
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
