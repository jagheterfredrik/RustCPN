//! RustCPN — a GPU nautical chart viewer that draws S-57 chart data packed as
//! Mapbox Vector Tiles directly, without converting them to S-57 cells first.
//!
//!   rustcpn [TILE_DIR | TILES.mbtiles] [--night] [--center LON,LAT] [--zoom Z]
//!             [--screenshot OUT.png] [--size WxH] [--dpr N] [--no-ui]
//!             [--style STYLE.json] [--sprites SPRITE_DIR]
//!             [--search TEXT] [--route LON,LAT:LON,LAT]
//!             [--min-depth M] [--lock-wait MIN]
//!             [--pref-depth M] [--fairway-pref PCT] [--smoothing PCT]
//!             [--shore M] [--shortest] [--grid]
//!             [--bench FRAMES] [--msaa 1|2|4|8]
//!
//! Drag to pan, scroll/pinch to zoom, right-click for route/save menu,
//! / to search, N day/night, R reset view, +/- zoom, arrows pan, Esc quits.

mod geo;
mod lod;
mod mbstyle;
mod mvt;
mod render;
mod route;
mod scene;
mod search;
mod tiles;
mod sprites;
mod style;
mod text;
mod ui;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use lod::{FramePlan, Lod};
use render::{ChartFrame, Globals, GpuOptions, Renderer, OVERSCAN};
use scene::{Scene, TILE};

struct Args {
    dir: PathBuf,
    night: bool,
    center: Option<(f64, f64)>,
    zoom: Option<f64>,
    screenshot: Option<PathBuf>,
    size: (u32, u32),
    dpr: Option<f64>,
    style: Option<PathBuf>,
    sprites: Option<PathBuf>,
    no_ui: bool,
    grid: bool,
    bench: Option<usize>,
    msaa: Option<u32>,
    shortest: bool,
    shore: Option<f64>,
    search: Option<String>,
    route: Option<((f64, f64), (f64, f64))>,
    min_depth: Option<f64>,
    lock_wait: Option<f64>,
    fairway_pref: Option<f32>,
    smoothing: Option<f32>,
    pref_depth: Option<f64>,
}

fn parse_args() -> anyhow::Result<Args> {
    let mut a = Args {
        dir: PathBuf::new(),
        night: false,
        center: None,
        zoom: None,
        screenshot: None,
        size: (1400, 900),
        dpr: None,
        style: None,
        sprites: None,
        no_ui: false,
        grid: false,
        bench: None,
        msaa: None,
        shortest: false,
        shore: None,
        search: None,
        route: None,
        min_depth: None,
        lock_wait: None,
        fairway_pref: None,
        smoothing: None,
        pref_depth: None,
    };
    let mut dir = None;
    let mut it = std::env::args().skip(1);
    while let Some(s) = it.next() {
        let mut val = || it.next().ok_or_else(|| anyhow::anyhow!("{s} needs a value"));
        match s.as_str() {
            "--night" => a.night = true,
            "--no-ui" => a.no_ui = true,
            "--grid" => a.grid = true,
            "--bench" => a.bench = Some(val()?.parse()?),
            "--msaa" => a.msaa = Some(val()?.parse()?),
            "--shortest" => a.shortest = true,
            "--shore" => a.shore = Some(val()?.parse()?),
            "--search" => a.search = Some(val()?),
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
            "--sprites" => a.sprites = Some(val()?.into()),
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
                println!("{}", include_str!("main.rs").lines().take(14).map(|l| l.trim_start_matches("//!")).collect::<Vec<_>>().join("\n"));
                std::process::exit(0);
            }
            _ => dir = Some(PathBuf::from(s)),
        }
    }
    a.dir = match dir {
        Some(d) => d,
        None => default_tiles()?,
    };
    Ok(a)
}

/// The first `.mbtiles` file (by name) in `data/` or `../data/`.
fn default_tiles() -> anyhow::Result<PathBuf> {
    ["data", "../data"]
        .iter()
        .find_map(|d| first_file(Path::new(d), |p| p.extension().is_some_and(|e| e == "mbtiles")))
        .ok_or_else(|| anyhow::anyhow!("pass a tile directory ({{z}}/{{x}}/{{y}}.mvt) or an .mbtiles file"))
}

/// The day style in a `style/` folder: the first `.json` file (by name)
/// whose name contains "light" or "day", else the first `.json` file.
fn day_style(dir: &Path) -> Option<PathBuf> {
    let json = |p: &Path| p.extension().is_some_and(|e| e == "json");
    first_file(dir, |p| {
        let n = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        json(p) && (n.contains("light") || n.contains("day"))
    })
    .or_else(|| first_file(dir, json))
}

/// The first entry of `dir`, sorted by name, that satisfies `pred`.
fn first_file(dir: &Path, pred: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.filter_map(|e| Some(e.ok()?.path())).filter(|p| pred(p)).collect();
    v.sort();
    v.into_iter().next()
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
    sprite_dir: Option<PathBuf>,
    /// Level drawn first (for the title) and blocks drawn last frame.
    stats: (u32, usize),
    tools: ui::Tools,
    gui: Option<ui::Gui>,
    /// When egui next wants a frame (cursor blink, animations).
    next_repaint: Option<Instant>,
    /// --route, applied once the UI exists.
    pending_route: Option<(ui::Marker, ui::Marker)>,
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
        let palette = style::palette(self.night);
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
        let plan = self.lod.plan(&self.scene, [a[0] as f32, a[1] as f32, b[0] as f32, b[1] as f32]);
        self.stats = (self.scene.levels[self.lod.order[0]].zoom, plan.blocks_drawn);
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
        let mut view = ui::View { cam: &mut self.cam, scene: &self.scene, vp, night: self.night };
        let tools = &mut self.tools;
        // A camera move from the panel (search jump) is picked up by
        // cache_offset like any other.
        let out = gui.ctx.run(raw, |ctx| {
            tools.show(ctx, &mut view);
        });
        let delay = gui.finish(out, window.as_deref());
        self.ui_frames += 1;
        // egui asks for follow-up frames after any input, e.g. six for one
        // scroll tick to animate its smooth scrolling. Each one would redraw
        // the whole chart, so only honour them when the panel can actually
        // be changing: pointer over it, typing, a route being planned, or
        // the first frames (layout and fade-in).
        let ctx = &gui.ctx;
        let live = self.ui_frames < 10
            || ctx.is_pointer_over_area()
            || ctx.is_using_pointer()
            || ctx.wants_keyboard_input()
            || self.tools.busy();
        if !live {
            return;
        }
        if delay.is_zero() {
            self.redraw();
        } else if delay < Duration::from_secs(60) {
            self.next_repaint = Some(Instant::now() + delay);
        }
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
        let window = Arc::new(
            el.create_window(
                Window::default_attributes()
                    .with_title("RustCPN")
                    .with_inner_size(LogicalSize::new(self.args.size.0, self.args.size.1)),
            )
            .expect("window"),
        );
        let size = window.inner_size();
        let r = pollster::block_on(Renderer::new(
            Some(window.clone()),
            (size.width, size.height),
            window.scale_factor() as f32,
            &self.scene,
            self.sprite_dir.clone(),
            self.gpu_opts(),
        ))
            .expect("renderer");
        if !self.args.no_ui {
            self.gui = Some(ui::Gui::new(r.device(), r.format(), Some(&window)));
        }
        self.set_renderer(r);
        let vp = self.logical_viewport();
        self.fit(vp);
        self.redraw();
    }

    fn user_event(&mut self, _el: &ActiveEventLoop, _: ()) {
        // A background route finished.
        self.redraw();
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        match self.next_repaint {
            Some(t) if t <= Instant::now() => {
                self.next_repaint = None;
                self.redraw();
                el.set_control_flow(ControlFlow::Wait);
            }
            Some(t) => el.set_control_flow(ControlFlow::WaitUntil(t)),
            None => el.set_control_flow(ControlFlow::Wait),
        }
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
            }
            if matches!(ev, WindowEvent::PinchGesture { .. }) {
                taken = gui.ctx.is_pointer_over_area();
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
                    self.cam.center[0] -= (p[0] - d[0]) / self.cam.scale;
                    self.cam.center[1] -= (p[1] - d[1]) / self.cam.scale;
                    self.drag = Some(p);
                    changed = true;
                }
                self.cursor = p;
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                self.drag = (state == ElementState::Pressed && !taken).then_some(self.cursor);
                if self.drag.is_some() {
                    self.tools.close_menu();
                    self.redraw();
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. } if !taken => {
                let w = self.cam.screen_to_world(self.cursor, vp);
                self.tools.open_menu(self.cursor, w);
                self.redraw();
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
                    Key::Named(NamedKey::Escape) => {
                        if !self.tools.escape() {
                            el.exit()
                        }
                    }
                    Key::Named(NamedKey::ArrowLeft) => self.cam.center[0] -= step,
                    Key::Named(NamedKey::ArrowRight) => self.cam.center[0] += step,
                    Key::Named(NamedKey::ArrowUp) => self.cam.center[1] -= step,
                    Key::Named(NamedKey::ArrowDown) => self.cam.center[1] += step,
                    Key::Character("+") | Key::Character("=") => self.cam.zoom_at(2.0, mid, vp),
                    Key::Character("-") => self.cam.zoom_at(0.5, mid, vp),
                    Key::Character("n") | Key::Character("N") => self.night = !self.night,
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
                let t = Instant::now();
                self.run_ui(None);
                self.ui_ms = t.elapsed().as_secs_f64() * 1000.0;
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

/// Find the Mapbox GL style and sprite sheets (next to the data by default)
/// and load the icon rules. Without them, built-in placeholder symbols are used.
fn load_icons(args: &Args) -> (Option<scene::Icons>, Option<PathBuf>) {
    let roots: Vec<PathBuf> = [
        tiles::project_root(&args.dir),
        PathBuf::from("."),
        PathBuf::from(".."),
    ]
    .into_iter()
    .collect();
    let find = |explicit: &Option<PathBuf>, rel: &str| {
        explicit.clone().or_else(|| roots.iter().map(|r| r.join(rel)).find(|p| p.exists()))
    };
    let style = args.style.clone().or_else(|| roots.iter().find_map(|r| day_style(&r.join("style"))));
    let (Some(style), Some(dir)) = (style, find(&args.sprites, "symbols/sprites"))
    else {
        eprintln!("no style/sprites found; using placeholder symbols");
        return (None, None);
    };
    let loaded = (|| -> anyhow::Result<scene::Icons> {
        Ok(scene::Icons { style: mbstyle::IconStyle::load(&style)?, sprites: sprites::SpriteIndex::load(&dir)? })
    })();
    match loaded {
        Ok(ic) => {
            eprintln!(
                "icons: {} style layers from {}, {} sprites from {}",
                ic.style.layer_count(mbstyle::Kind::Icon)
                    + ic.style.layer_count(mbstyle::Kind::LinePattern)
                    + ic.style.layer_count(mbstyle::Kind::FillPattern),
                style.display(),
                ic.sprites.icons.len(),
                dir.display()
            );
            (Some(ic), Some(dir))
        }
        Err(e) => {
            eprintln!("could not load icons ({e}); using placeholder symbols");
            (None, None)
        }
    }
}

fn main() -> anyhow::Result<()> {
    let args = parse_args()?;
    let t0 = Instant::now();
    let (icons, sprite_dir) = load_icons(&args);
    let scene = scene::load(&args.dir, icons.as_ref())?;
    eprintln!(
        "loaded {} tiles (levels {}), {} features in {:.0} ms: {} fill tris, {} line tris, {} symbols, {} icons, {} labels",
        scene.tile_count,
        scene
            .levels
            .iter()
            .map(|l| format!("z{}: {} tiles / {} blocks", l.zoom, l.tiles.len(), l.blocks.len()))
            .collect::<Vec<_>>()
            .join(", "),
        scene.feature_count,
        t0.elapsed().as_secs_f64() * 1000.0,
        scene.fills.iter().map(|m| m.indices.len()).sum::<usize>() / 3,
        scene.lines.iter().map(|m| m.indices.len()).sum::<usize>() / 3,
        scene.symbols.len(),
        scene.sprites.len(),
        scene.labels.len(),
    );
    let t1 = Instant::now();
    let mut scene = scene;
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
    // Saved settings apply in the window, not to headless screenshots.
    let mut tools = ui::Tools::new(index, depth, scene.proj(), args.screenshot.is_none());
    tools.debug_grid = args.grid;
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
        sprite_dir,
        stats: (0, 0),
        tools,
        gui: None,
        next_repaint: None,
        pending_route: None,
    };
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
        let r = pollster::block_on(Renderer::new(None, phys, d as f32, &app.scene, app.sprite_dir.clone(), app.gpu_opts()))?;
        if !app.args.no_ui {
            app.gui = Some(ui::Gui::new(r.device(), r.format(), None));
            app.tools.no_persist();
        }
        app.set_renderer(r);
        let vp = app.logical_viewport();
        app.fit(vp);
        if let Some((a, b)) = app.pending_route.take() {
            app.tools.set_route(a, b);
            if let Some(t) = app.tools.route_summary() {
                eprintln!("{t}");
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

    let el = EventLoop::<()>::with_user_event().build()?;
    el.set_control_flow(ControlFlow::Wait);
    let proxy = el.create_proxy();
    app.tools.waker = Some(Arc::new(move || {
        let _ = proxy.send_event(());
    }));
    if let Some((a, b)) = app.pending_route.take() {
        app.tools.set_route(a, b);
    }
    el.run_app(&mut app)?;
    Ok(())
}
