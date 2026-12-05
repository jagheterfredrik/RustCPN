//! The phone layout: map buttons down the right edge, speed and course in a
//! panel at the bottom with a button to start and stop a trip, the own ship
//! with a course line marked in distance and time, and a scale bar.
//!
//! Routes: a long press on the chart drops a pin and swaps the panel for a
//! sheet with its distance and time from the own position, and buttons to
//! route there or from there. The route shows with a card for its
//! length and time; with a position fix the panel gives the distance to go
//! and the ETA, and a dashed line leads to the next turn.

use egui::{Align2, Color32, CornerRadius, FontId, Id, Order, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Vec2, pos2, vec2};

use crate::gps::{self, Fix};
use crate::ui::{star, Marker, RouteView, SafeZone, Tools, View};

const NAVY: Color32 = Color32::from_rgb(14, 41, 66);
const NAVY_LIGHT: Color32 = Color32::from_rgb(45, 72, 98);
const YELLOW: Color32 = Color32::from_rgb(255, 212, 0);
const LABEL: Color32 = Color32::from_rgb(168, 186, 204);
const OWN: Color32 = Color32::from_rgb(30, 90, 235);
/// The route ahead, and the part already passed.
const ROUTE: Color32 = Color32::from_rgb(35, 90, 235);
const PASSED: Color32 = Color32::from_rgb(150, 156, 164);
const BUTTON: f32 = 44.0;
const GAP: f32 = 12.0;
const MARGIN: f32 = 14.0;
/// Height of the bottom panel above the home indicator.
const PANEL: f32 = 112.0;
/// The saved list: its title and each row.
const LIST_HEAD: f32 = 104.0;
const LIST_ROW: f32 = 56.0;
/// Height of the minimised dashboard.
const MINI: f32 = 62.0;
/// Time the dashboard takes to settle on a size after a swipe.
const SETTLE_S: f64 = 0.3;

/// The dashboard's height for a size, home indicator included.
fn dash_height(d: Dash, vp: Vec2, ins: Insets) -> f32 {
    match d {
        Dash::Min => MINI + ins.bottom,
        Dash::Part => PANEL + ins.bottom,
        Dash::Full => vp.y,
    }
}

/// The dropped-pin sheet's height above the home indicator.
const SHEET: f32 = 206.0;

/// Space the system keeps for itself (notch, status bar, home indicator), in points.
#[derive(Clone, Copy, Default, Debug)]
pub struct Insets {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
}

/// How much of the screen the dashboard takes; swiped up and down.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Dash {
    Min,
    Part,
    Full,
}

struct Trip {
    /// Start, seconds since 1970.
    start: f64,
    metres: f64,
    last: Option<(f64, f64)>,
}

pub struct Mobile {
    /// Keep the own ship in view as it moves.
    pub follow: bool,
    trip: Option<Trip>,
    /// Time of the last fix handled.
    last_fix: f64,
    /// Zoomed in on the first fix.
    zoomed: bool,
    /// Where the buttons and panels were last frame, to keep touches on them
    /// away from the chart.
    hits: Vec<Rect>,
    night: Option<bool>,
    /// A dropped pin (long press) and its name, once known.
    pin: Option<([f64; 2], Option<String>)>,
    /// The list of saved places is open.
    list: bool,
    /// A tap on the chart to look at next frame (screen point).
    tap: Option<Pos2>,
    dash: Dash,
    /// The dashboard's height following a finger and settling.
    drawer: Drawer,
    /// The pin sheet or saved list: its height, and which rest it is at
    /// (0 closed, 1 normal, 2 pulled up), and which sheet was open last
    /// frame (0 none, 1 pin, 2 list).
    sheet: Drawer,
    sheet_level: usize,
    sheet_kind: u8,
    /// A saved place's name being edited in the pulled-up pin sheet.
    name_edit: Option<(usize, String)>,
    /// The search field's text, and the places found for it.
    query: String,
    found_for: String,
    found: Vec<(String, &'static str, [f64; 2], f64)>,
    /// Put the keyboard in the search field next frame.
    focus_query: bool,
    /// Return was pressed on the keyboard: stop editing.
    typed_return: bool,
    /// The route bar at the top shows course and distance, not just the arrow.
    bar_open: bool,
    /// The waypoint chosen in the route bar, if not the next one.
    wp: Option<usize>,
    /// The safe zone's width either side of the route (metres), if shown.
    zone: Option<f64>,
    /// Outside the safe zone at the last fix (warned once on leaving).
    outside: bool,
    /// The safe zone's water, for the route and width it was found for.
    zone_cells: Option<((u64, u64, usize), SafeZone)>,
}

/// A sheet that follows a finger up and down and then settles, as UIKit's
/// do, on one of its rest heights.
#[derive(Default)]
struct Drawer {
    /// While a finger is on it: the height it had when grabbed, and how far
    /// the finger has moved since (points, down positive).
    grab: Option<(f32, f32)>,
    /// Recent (time, moved) while dragging, for the release velocity.
    samples: Vec<(f64, f32)>,
    /// Its height last frame.
    h: f32,
    /// Settling: the height it started from and when (egui time, seconds).
    settle: Option<(f32, f64)>,
}

impl Drawer {
    /// This frame's height, for rest height `target`, kept within lo..=hi
    /// while dragged.
    fn height(&mut self, target: f32, lo: f32, hi: f32, now: f64) -> f32 {
        self.h = if let Some((base, dy)) = self.grab {
            (base - dy).clamp(lo, hi)
        } else if let Some((from, t0)) = self.settle {
            let t = ((now - t0) / SETTLE_S).clamp(0.0, 1.0) as f32;
            if t >= 1.0 {
                self.settle = None;
            }
            // Ease out (cubic), as UIKit's sheets do.
            from + (target - from) * (1.0 - (1.0 - t).powi(3))
        } else {
            target
        };
        self.h
    }

    /// Slides from height `h` to wherever it rests next.
    fn animate_from(&mut self, h: f32, now: f64) {
        self.grab = None;
        self.samples.clear();
        self.settle = Some((h, now));
    }

    /// Moving: settling or held.
    fn busy(&self) -> bool {
        self.settle.is_some() || self.grab.is_some()
    }

    /// Follows a drag on `resp`. On release, the rest (an index into
    /// `rests`, heights from low to high) to settle on.
    fn drag(&mut self, resp: &egui::Response, now: f64, rests: &[f32]) -> Option<usize> {
        if resp.drag_started() {
            self.grab = Some((self.h, 0.0));
            self.settle = None;
            self.samples.clear();
        }
        if resp.dragged() {
            if let Some(g) = self.grab.as_mut() {
                g.1 += resp.drag_delta().y;
                self.samples.push((now, g.1));
            }
            self.samples.retain(|s| now - s.0 <= 0.1);
        }
        if !resp.drag_stopped() || self.grab.is_none() {
            return None;
        }
        // Where a flick would carry it (UIKit projects the release velocity
        // the same way), then the rest nearest that. egui's own pointer
        // velocity is gone by the time a finger lifts, so measure it over
        // the drag's last 100 ms.
        let vel = match (self.samples.first(), self.samples.last()) {
            (Some(a), Some(b)) if b.0 - a.0 > 0.01 && now - b.0 < 0.05 => (b.1 - a.1) / (b.0 - a.0) as f32,
            _ => 0.0,
        };
        let h = self.h;
        let aim = h - vel * 0.4;
        let mut pick = (0..rests.len()).min_by(|&a, &b| (rests[a] - aim).abs().total_cmp(&(rests[b] - aim).abs())).unwrap_or(0);
        // A real flick always goes at least one rest its way.
        if vel < -300.0 && rests[pick] <= h {
            pick = rests.iter().position(|&r| r > h + 1.0).unwrap_or(rests.len() - 1);
        } else if vel > 300.0 && rests[pick] >= h {
            pick = rests.iter().rposition(|&r| r < h - 1.0).unwrap_or(0);
        }
        self.animate_from(h, now);
        Some(pick)
    }
}

/// What the dashboard and route bar show for the route.
#[derive(Clone, Copy)]
struct RouteNow {
    distance_m: f64,
    secs: f64,
    prog: Option<Progress>,
}

/// The ship's progress along the route.
#[derive(Clone, Copy)]
struct Leg {
    /// Which waypoint (1 = after the start) of how many.
    index: usize,
    count: usize,
    /// From the own position to it.
    bearing: f64,
    metres: f64,
}

/// Where the ship is along the route.
#[derive(Clone, Copy)]
struct Progress {
    /// The segment the ship is beside, and the nearest point on it.
    seg: usize,
    at: [f64; 2],
    /// The next turn (world units).
    next: [f64; 2],
    remaining_m: f64,
    /// How far the ship is off the route line.
    off_m: f64,
    leg: Option<Leg>,
}

/// The ship's place on `path` (world units): the nearest point on it, the
/// turn after that, and the length from there to the end, as a share of the
/// whole length (so it converts with the route's own metres).
fn progress(path: &[[f64; 2]], p: [f64; 2], total_m: f64) -> Option<Progress> {
    let len = |a: [f64; 2], b: [f64; 2]| (b[0] - a[0]).hypot(b[1] - a[1]);
    let total: f64 = path.windows(2).map(|w| len(w[0], w[1])).sum();
    if path.len() < 2 || total <= 0.0 {
        return None;
    }
    let (mut best, mut best_d, mut best_q) = (0, f64::MAX, path[0]);
    for (i, w) in path.windows(2).enumerate() {
        let (a, b) = (w[0], w[1]);
        let ab = [b[0] - a[0], b[1] - a[1]];
        let l2 = ab[0] * ab[0] + ab[1] * ab[1];
        let t = if l2 > 0.0 { (((p[0] - a[0]) * ab[0] + (p[1] - a[1]) * ab[1]) / l2).clamp(0.0, 1.0) } else { 0.0 };
        let q = [a[0] + ab[0] * t, a[1] + ab[1] * t];
        let d = len(p, q);
        if d < best_d {
            (best, best_d, best_q) = (i, d, q);
        }
    }
    let rest: f64 = len(best_q, path[best + 1]) + path[best + 1..].windows(2).map(|w| len(w[0], w[1])).sum::<f64>();
    Some(Progress { seg: best, at: best_q, next: path[best + 1], remaining_m: rest / total * total_m, off_m: best_d / total * total_m, leg: None })
}

impl Mobile {
    pub fn new() -> Mobile {
        // The safe zone is off for now: its fill reads as a depth area.
        // RUSTCPN_DEBUG_ZONE=M shows it at that width.
        let zone = std::env::var("RUSTCPN_DEBUG_ZONE").ok().and_then(|s| s.parse().ok());
        // RUSTCPN_NAVIGATING=1 starts navigating at once (screenshots).
        let trip = std::env::var_os("RUSTCPN_NAVIGATING").map(|_| Trip { start: 0.0, metres: 0.0, last: None });
        Mobile { follow: true, trip, last_fix: f64::NAN, zoomed: false, hits: Vec::new(), night: None, pin: None, list: std::env::var_os("RUSTCPN_DEBUG_SAVED").is_some(), tap: None, dash: Dash::Part, drawer: Drawer::default(), sheet: Drawer::default(), sheet_level: 0, sheet_kind: 0, name_edit: None, query: std::env::var("RUSTCPN_DEBUG_QUERY").unwrap_or_default(), found_for: String::new(), found: Vec::new(), focus_query: false, typed_return: false, bar_open: true, wp: None, zone, outside: false, zone_cells: None }
    }

    /// Start or stop navigating (recording the trip).
    fn toggle_trip(&mut self, fix: Option<Fix>) {
        self.trip = match self.trip {
            Some(_) => None,
            None => Some(Trip {
                start: fix.map_or(self.last_fix, |f| f.time),
                metres: 0.0,
                last: fix.filter(|f| f.accuracy < 50.0).map(|f| (f.lon, f.lat)),
            }),
        };
        gps::keep_awake(self.trip.is_some());
    }

    /// Outside the safe zone: the warning pulses (wants a frame now and
    /// then).
    pub fn pulsing(&self) -> bool {
        self.outside
    }

    /// The dashboard or a sheet is settling after a swipe (wants frames).
    pub fn animating(&self) -> bool {
        self.drawer.settle.is_some() || self.sheet.settle.is_some()
    }

    /// Return on the keyboard: done typing.
    pub fn typed_return(&mut self) {
        self.typed_return = true;
    }

    /// A long press on the chart at `world`: drops a pin there.
    pub fn long_press(&mut self, world: [f64; 2]) {
        self.list = false;
        self.pin = Some((world, None));
    }

    /// A short tap on the chart: opens a saved place under it, or closes
    /// the sheet.
    pub fn tap(&mut self, screen: [f64; 2]) {
        self.tap = Some(pos2(screen[0] as f32, screen[1] as f32));
    }

    /// Is logical point `p` on one of the controls?
    pub fn hit(&self, p: [f64; 2]) -> bool {
        let p = pos2(p[0] as f32, p[1] as f32);
        self.hits.iter().any(|r| r.contains(p))
    }

    /// Builds the layout for one frame.
    pub fn show(&mut self, ctx: &egui::Context, v: &mut View, tools: &mut Tools, fix: Option<Fix>, ins: Insets) {
        tools.poll();
        if self.night != Some(*v.night) {
            crate::ui::apply_theme(ctx, *v.night);
            self.night = Some(*v.night);
        }
        self.hits.clear();
        let vp = vec2(v.vp[0] as f32, v.vp[1] as f32);
        let now = ctx.input(|i| i.time);
        // The dashboard follows a dragging finger, then settles on a size.
        let target = dash_height(self.dash, vp, ins);
        let h = self.drawer.height(target, dash_height(Dash::Min, vp, ins), vp.y, now);
        // RUSTCPN_DEBUG_DASH_H=PX holds the dashboard at a height (screenshots).
        let h = std::env::var("RUSTCPN_DEBUG_DASH_H").ok().and_then(|s| s.parse().ok()).unwrap_or(h);
        self.drawer.h = h;
        // RUSTCPN_DEBUG_PIN=LON,LAT drops a pin there at the start (screenshots).
        static DEBUG_PIN: std::sync::Once = std::sync::Once::new();
        DEBUG_PIN.call_once(|| {
            let ll: Option<Vec<f64>> = std::env::var("RUSTCPN_DEBUG_PIN").ok().map(|s| s.split(',').filter_map(|x| x.parse().ok()).collect());
            if let Some([lon, lat]) = ll.as_deref() {
                self.pin = Some((crate::lonlat_to_world(v.scene, *lon, *lat), None));
                self.list = false;
            }
        });
        // A sheet swiped or closed away is gone once it has slid off.
        if self.sheet_kind != 0 && self.sheet_level == 0 && !self.sheet.busy() {
            self.pin = None;
            self.list = false;
        }
        // A sheet just opened slides up from the bottom (or from where the
        // other one was).
        let kind = if self.pin.is_some() { 1 } else if self.list { 2 } else { 0 };
        if kind != self.sheet_kind {
            if kind != 0 {
                let from = if self.sheet_kind == 0 { 0.0 } else { self.sheet.h };
                // RUSTCPN_DEBUG_SHEET=2 opens it pulled up (screenshots).
                self.sheet_level = std::env::var("RUSTCPN_DEBUG_SHEET").ok().and_then(|s| s.parse().ok()).unwrap_or(1).min(2);
                if kind == 2 && self.focus_query {
                    self.sheet_level = 2;
                }
                self.sheet.animate_from(from, now);
                // The dashboard below it at its usual size.
                if self.dash == Dash::Full {
                    self.dash = Dash::Part;
                    self.drawer.animate_from(h, now);
                }
            }
            self.sheet_kind = kind;
            self.name_edit = None;
        }
        // The saved list: a row per place, up to half the screen.
        let list_h = (LIST_HEAD + LIST_ROW * tools.saved().len().max(1) as f32).min(vp.y * 0.5);
        let rests = self.sheet_rests(kind, list_h, vp, ins);
        let sheet_h = if kind == 0 { 0.0 } else { self.sheet.height(rests[self.sheet_level], 0.0, rests[2], now) };
        let full = kind == 0 && h >= vp.y - 0.5;
        let panel_top = if kind != 0 { (vp.y - sheet_h).min(vp.y - h) } else { vp.y - h };
        tools.route_col = ROUTE;

        if let Some(f) = fix {
            if f.time != self.last_fix {
                self.last_fix = f.time;
                if let Some(t) = self.trip.as_mut() {
                    // Skip poor fixes and jitter while lying still.
                    if f.accuracy < 50.0 {
                        let d = t.last.map_or(0.0, |l| gps::distance(l, (f.lon, f.lat)));
                        if t.last.is_none() || d > f.accuracy.max(5.0) {
                            t.metres += d;
                            t.last = Some((f.lon, f.lat));
                        }
                    }
                }
            }
            if self.follow {
                if !self.zoomed {
                    self.zoomed = true;
                    if v.cam.zoom() < 13.0 {
                        v.cam.set_zoom(14.0);
                    }
                }
                // The ship low in the chart area when moving, so the course
                // ahead shows; in the middle when not.
                let w = crate::lonlat_to_world(v.scene, f.lon, f.lat);
                let (top, bottom) = (ins.top, panel_top.max(vp.y * 0.45));
                let y = if f.course.is_some() { top + (bottom - top) * 0.72 } else { (top + bottom) / 2.0 };
                v.cam.center = [w[0], w[1] - (y as f64 - v.vp[1] / 2.0) / v.cam.scale];
            }
        }

        let bg = ctx.layer_painter(egui::LayerId::background());
        let ink = if *v.night { Color32::from_rgb(200, 215, 230) } else { NAVY };
        // The safe zone under the route: deep enough water the set width
        // either side, found once per route and width.
        let key = match (self.zone, tools.route_view()) {
            (Some(half), RouteView::Done { path, distance_m, .. }) => Some((half.to_bits(), distance_m.to_bits(), path.len())),
            _ => None,
        };
        if key.is_none() {
            self.zone_cells = None;
        } else if self.zone_cells.as_ref().map(|z| z.0) != key {
            self.zone_cells = tools.safe_zone(self.zone.unwrap()).map(|z| (key.unwrap(), z));
        }
        if let (Some(half), Some((_, zc)), RouteView::Done { path, .. }) = (self.zone, &self.zone_cells, tools.route_view()) {
            let col = ROUTE.gamma_multiply(0.15);
            let px = (zc.cs * v.cam.scale) as f32;
            if px >= 0.5 {
                bg.add(zone_mesh(v, zc, col));
            } else {
                // Too small to show cell by cell: the plain corridor.
                let (lat, lon) = v.latlon(path[0]);
                let wpx = 2.0 * half as f32 * px_per_m(v, lon, lat);
                if wpx > 3.0 {
                    let pts: Vec<Pos2> = path.iter().map(|&w| v.project(w)).collect();
                    bg.add(band(&pts, wpx / 2.0, vp.y, col));
                }
            }
        }
        tools.paint_overlay(ctx, v);
        // Along the route: the part passed in grey, a dashed line to the next
        // turn, and how far and which way that is.
        let route = match tools.route_view() {
            RouteView::Done { path, distance_m, sail_s, wait_s } => {
                let mut prog = fix.and_then(|f| progress(path, crate::lonlat_to_world(v.scene, f.lon, f.lat), distance_m));
                if let (Some(f), Some(pr)) = (fix, prog.as_mut()) {
                    let mut passed: Vec<Pos2> = path[..=pr.seg].iter().map(|&w| v.project(w)).collect();
                    passed.push(v.project(pr.at));
                    bg.add(Shape::line(passed, Stroke::new(3.0f32, PASSED)));
                    bg.extend(Shape::dashed_line(&[screen(v, f.lon, f.lat), v.project(pr.next)], Stroke::new(2.0f32, ROUTE), 8.0, 6.0));
                    // The waypoint picked in the bar while still ahead.
                    if self.wp.is_some_and(|i| i <= pr.seg || i >= path.len()) {
                        self.wp = None;
                    }
                    let index = self.wp.unwrap_or(pr.seg + 1);
                    if index != pr.seg + 1 {
                        bg.extend(Shape::dashed_line(&[screen(v, f.lon, f.lat), v.project(path[index])], Stroke::new(1.5f32, ROUTE.gamma_multiply(0.6)), 4.0, 6.0));
                    }
                    let (lat, lon) = v.latlon(path[index]);
                    pr.leg = Some(Leg { index, count: path.len() - 1, bearing: gps::bearing((f.lon, f.lat), (lon, lat)), metres: gps::distance((f.lon, f.lat), (lon, lat)) });
                }
                waypoints(&bg, v, path, prog.map(|p| p.seg), ink);
                // Leaving the safe zone: a tap from the phone, and a warning
                // while outside.
                // Only while navigating.
                let out = self.trip.is_some() && match (&self.zone_cells, fix) {
                    (Some((_, zc)), Some(f)) => !zc.contains(crate::lonlat_to_world(v.scene, f.lon, f.lat)),
                    _ => self.zone.zip(prog).is_some_and(|(half, p)| p.off_m > half),
                };
                if out && !self.outside {
                    gps::haptic();
                }
                self.outside = out;
                Some(RouteNow { distance_m, secs: sail_s + wait_s, prog })
            }
            _ => None,
        };
        // Speed for arrival times: over ground when under way, else the
        // planning speed.
        let speed = fix.and_then(|f| f.speed).filter(|&s| s > 0.5).unwrap_or(tools.speed_kn() * 1852.0 / 3600.0).max(0.1);
        if full {
            self.panel(ctx, v, tools, fix, vp, panel_top, ins, route, speed);
            return;
        }
        if let Some(f) = fix {
            own_ship(&bg, v, f, ink);
        }
        let x = vp.x - ins.right - MARGIN - BUTTON;
        let top = ins.top + MARGIN;
        // A tap on a saved place's star opens it; elsewhere closes sheets.
        if let Some(t) = self.tap.take() {
            let hit = tools.saved().iter().map(|b| (b, crate::lonlat_to_world(v.scene, b.lon, b.lat))).find(|(_, w)| (v.project(*w) - t).length() < 22.0);
            match hit {
                Some((b, w)) => {
                    self.pin = Some((w, Some(b.name.clone())));
                    self.list = false;
                }
                None => self.close_sheet(now),
            }
        }
        if let Some((w, _)) = self.pin {
            pin(&bg, v.project(w));
        }
        if panel_top > vp.y * 0.4 {
            scale_bar(&bg, v, pos2(ins.left + MARGIN, panel_top - 22.0), ink);
        }

        // Buttons: day/night and search at the top, follow and zoom above the panel.
        let night = *v.night;
        if self.button(ctx, "night", pos2(x, top), |p, r| if night { sun(p, r) } else { moon(p, r) }) {
            *v.night = !*v.night;
        }
        // Open, not sliding away.
        let list_open = self.list && self.sheet_level > 0;
        let saved_pos = pos2(x, top + BUTTON + GAP);
        if self.button(ctx, "saved", saved_pos, |p, r| {
            magnifier(p, r.center() - vec2(2.0, 2.0), 8.5, Stroke::new(2.2f32, if list_open { YELLOW } else { Color32::WHITE }));
        }) {
            if list_open {
                self.close_sheet(now);
            } else {
                // Sliding away: back up again.
                if self.sheet_kind == 2 {
                    self.sheet_level = 2;
                    self.sheet.animate_from(self.sheet.h, now);
                }
                self.list = true;
                self.pin = None;
                self.focus_query = true;
            }
        }
        let mid = [v.vp[0] / 2.0, v.vp[1] / 2.0];
        let bottom = panel_top - MARGIN - BUTTON;
        // While the dashboard is pulled up there may be no room for the
        // lower buttons below the upper ones.
        let room = bottom - 2.0 * (BUTTON + 8.0) - GAP >= saved_pos.y + BUTTON + GAP;
        if room && self.button(ctx, "minus", pos2(x, bottom), |p, r| {
            p.line_segment([r.center() - vec2(9.0, 0.0), r.center() + vec2(9.0, 0.0)], Stroke::new(2.0f32, Color32::WHITE));
        }) {
            v.cam.zoom_at(0.5, mid, v.vp);
        }
        if room && self.button(ctx, "plus", pos2(x, bottom - BUTTON - 8.0), |p, r| {
            let s = Stroke::new(2.0f32, Color32::WHITE);
            p.line_segment([r.center() - vec2(9.0, 0.0), r.center() + vec2(9.0, 0.0)], s);
            p.line_segment([r.center() - vec2(0.0, 9.0), r.center() + vec2(0.0, 9.0)], s);
        }) {
            v.cam.zoom_at(2.0, mid, v.vp);
        }
        let follow = self.follow;
        if room && self.button(ctx, "follow", pos2(x, bottom - 2.0 * (BUTTON + 8.0) - GAP), |p, r| locate(p, r, follow)) {
            self.follow = !self.follow;
        }

        let leg = route.and_then(|r| r.prog).and_then(|p| p.leg);
        match (leg.filter(|_| self.trip.is_some()), fix) {
            (Some(leg), Some(f)) => self.route_bar(ctx, tools, pos2(ins.left + MARGIN, top), x - GAP - ins.left - MARGIN, leg, f, speed),
            _ => self.route_card(ctx, tools, fix, pos2(ins.left + MARGIN, top), x - GAP - ins.left - MARGIN),
        }
        // Holding this course leaves the zone: the course line red and
        // dashed up to where it does.
        if let (Some(f), Some((_, zc)), true) = (fix, &self.zone_cells, self.trip.is_some() && route.is_some()) {
            if let Some(course) = f.course {
                let start = crate::lonlat_to_world(v.scene, f.lon, f.lat);
                let a = course.to_radians();
                // World units per metre here, from one metre east.
                let (lo2, la2) = gps::offset(f.lon, f.lat, 90.0, 1.0);
                let wpm = { let e = crate::lonlat_to_world(v.scene, lo2, la2); (e[0] - start[0]).hypot(e[1] - start[1]) };
                let step = zc.cs * 0.5;
                let max = (3704.0 * wpm / step) as usize; // 2 nm
                // Only from inside: outside, the warning button says it.
                let exit = if zc.contains(start) {
                    (1..max.min(8000))
                        .map(|i| [start[0] + a.sin() * step * i as f64, start[1] - a.cos() * step * i as f64])
                        .find(|&w| !zc.contains(w))
                } else {
                    None
                };
                if let Some(e) = exit {
                    let (p0, p1) = (screen(v, f.lon, f.lat), v.project(e));
                    let red = Color32::from_rgb(214, 48, 49);
                    bg.extend(Shape::dashed_line(&[p0, p1], Stroke::new(2.5f32, red), 7.0, 5.0));
                    bg.circle(p1, 5.0, red, Stroke::new(1.5f32, Color32::WHITE));
                }
            }
        }
        // Outside the zone: a pulsing button bottom left, its arrow the way
        // back to the route.
        if let (true, Some(r), Some(f)) = (self.outside, route, fix) {
            if let Some(p) = r.prog {
                let (lat, lon) = v.latlon(p.at);
                let back = gps::bearing((f.lon, f.lat), (lon, lat));
                let turn = (back - f.course.unwrap_or(0.0) + 540.0).rem_euclid(360.0) - 180.0;
                let c = pos2(ins.left + MARGIN + 26.0, panel_top - 22.0 - 30.0 - 26.0);
                let t = ctx.input(|i| i.time);
                let pulse = (0.5 + 0.5 * (t * std::f64::consts::TAU).sin()) as f32;
                let red = Color32::from_rgb(214, 48, 49);
                let fg = ctx.layer_painter(egui::LayerId::new(Order::Foreground, Id::new("mout")));
                fg.circle_filled(c, 26.0 + 10.0 * pulse, red.gamma_multiply(0.35 * (1.0 - pulse)));
                fg.circle(c, 24.0, red, Stroke::new(2.0f32, Color32::WHITE));
                arrow(&fg, c, 12.0, (turn as f32).to_radians(), Color32::WHITE);
                let off = metres_text((p.off_m / 10.0).round() * 10.0);
                fg.text(c + vec2(32.0, 0.0), Align2::LEFT_CENTER, format!("{off} off"), FontId::proportional(14.0), ink);
            }
        }
        // The dashboard stays below a sheet, to show as it slides away.
        self.panel(ctx, v, tools, fix, vp, vp.y - h, ins, route, speed);
        let top = vp.y - sheet_h;
        if self.pin.is_some() {
            self.pin_sheet(ctx, v, tools, fix, vp, top, ins, rests);
        } else if self.list {
            self.saved_list(ctx, v, tools, fix, vp, top, ins, rests);
        }
    }

    /// The heights a sheet rests at: closed, normal, pulled up.
    fn sheet_rests(&self, kind: u8, list_h: f32, vp: Vec2, ins: Insets) -> [f32; 3] {
        let normal = if kind == 1 { SHEET } else { list_h } + ins.bottom;
        [0.0, normal, (vp.y - ins.top - 8.0).max(normal)]
    }

    /// Slides the open sheet away.
    fn close_sheet(&mut self, now: f64) {
        if self.sheet_kind != 0 {
            self.sheet_level = 0;
            self.sheet.animate_from(self.sheet.h, now);
        }
    }

    /// A sheet's handle drag: up and down between its rests, away when
    /// swiped down.
    fn sheet_drag(&mut self, resp: &egui::Response, now: f64, rests: [f32; 3]) {
        if let Some(i) = self.sheet.drag(resp, now, &rests) {
            self.sheet_level = i;
        }
    }

    /// Top left while navigating a route: an arrow and the degrees to turn
    /// for the waypoint (red to port, green to starboard), and tapped open
    /// its bearing, distance and time, with arrows to pick another waypoint.
    #[allow(clippy::too_many_arguments)]
    fn route_bar(&mut self, ctx: &egui::Context, _tools: &mut Tools, at: Pos2, max_w: f32, leg: Leg, f: Fix, speed: f64) {
        let h = 52.0;
        let w = if self.bar_open { max_w.min(330.0) } else { h };
        let turn = f.course.map(|c| (leg.bearing - c + 540.0).rem_euclid(360.0) - 180.0);
        let tint = match turn {
            Some(t) if t <= -5.0 => Color32::from_rgb(214, 48, 49),
            Some(t) if t >= 5.0 => Color32::from_rgb(22, 150, 72),
            _ => Color32::from_rgb(35, 90, 235),
        };
        let r = egui::Area::new(Id::new("mbar")).fixed_pos(at).order(Order::Foreground).show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
            let p = ui.painter();
            p.rect_filled(rect, CornerRadius::same(10), NAVY_LIGHT);
            // Without a course over ground the arrow points to the waypoint
            // with north up.
            let angle = turn.unwrap_or(leg.bearing) as f32;
            if !self.bar_open {
                p.rect_filled(rect.shrink(6.0), CornerRadius::same(7), tint);
                arrow(p, rect.center(), 13.0, angle.to_radians(), Color32::WHITE);
                if resp.clicked() {
                    self.bar_open = true;
                }
                return;
            }
            let side = |x: f32, id: &str, right: bool| {
                let r = Rect::from_min_max(pos2(x, rect.top()), pos2(x + 26.0, rect.bottom()));
                let c = r.center();
                let d = if right { 1.0 } else { -1.0 };
                p.add(Shape::line(vec![c + vec2(-3.0 * d, -7.0), c + vec2(4.0 * d, 0.0), c + vec2(-3.0 * d, 7.0)], Stroke::new(2.0f32, Color32::WHITE)));
                ui.interact(r, Id::new(("mbarside", id)), Sense::click()).clicked()
            };
            if side(rect.left() + 2.0, "prev", false) && leg.index > 1 {
                self.wp = Some(leg.index - 1);
            }
            let block = Rect::from_min_size(pos2(rect.left() + 28.0, rect.top() + 5.0), vec2(100.0, h - 10.0));
            p.rect_filled(block, CornerRadius::same(7), NAVY);
            let tile = Rect::from_min_size(block.min + vec2(4.0, 4.0), Vec2::splat(block.height() - 8.0));
            p.rect_filled(tile, CornerRadius::same(5), tint);
            arrow(p, tile.center(), 11.0, angle.to_radians(), Color32::WHITE);
            let deg = turn.map_or("–".into(), |t| format!("{:.0}°", t.abs()));
            p.text(pos2((tile.right() + block.right()) / 2.0, block.center().y), Align2::CENTER_CENTER, deg, FontId::proportional(20.0), Color32::WHITE);

            let x0 = block.right() + 10.0;
            let label = if leg.index == leg.count { "To destination".to_string() } else { format!("To WP {}", leg.index) };
            p.text(pos2(x0, rect.top() + 17.0), Align2::LEFT_CENTER, label, FontId::proportional(13.5), Color32::WHITE);
            let info = format!("{:03.0}° · {:.1} nm · {}", leg.bearing.round() % 360.0, leg.metres / 1852.0, duration(leg.metres / speed));
            p.text(pos2(x0, rect.top() + 36.0), Align2::LEFT_CENTER, info, FontId::proportional(13.0), LABEL);
            if side(rect.right() - 62.0, "next", true) && leg.index < leg.count {
                self.wp = Some(leg.index + 1);
            }
            let cx = Rect::from_center_size(pos2(rect.right() - 18.0, rect.center().y), vec2(32.0, h));
            let (c, s) = (cx.center(), Stroke::new(2.0f32, Color32::WHITE));
            p.line_segment([c - vec2(6.0, 6.0), c + vec2(6.0, 6.0)], s);
            p.line_segment([c + vec2(-6.0, 6.0), c + vec2(6.0, -6.0)], s);
            if ui.interact(cx, Id::new("mbarx"), Sense::click()).clicked() {
                self.bar_open = false;
            }
        });
        self.hits.push(r.response.rect.expand(4.0));
    }

    /// Top left: the route's length and time with a button to clear it, or
    /// what to do next while it is being set up.
    fn route_card(&mut self, ctx: &egui::Context, tools: &mut Tools, fix: Option<Fix>, at: Pos2, max_w: f32) {
        let done = matches!(tools.route_view(), RouteView::Done { .. });
        let text = match (tools.route_view(), tools.ends()) {
            (RouteView::Done { distance_m, sail_s, wait_s, .. }, _) => {
                format!("{:.1} nm · {} ({:.0} kn)", distance_m / 1852.0, duration(sail_s + wait_s), tools.speed_kn())
            }
            (RouteView::Planning, _) => "Planning route…".into(),
            (RouteView::Failed(e), _) => format!("No route: {e}"),
            (RouteView::None, (true, false)) => "Long-press where to go".into(),
            (RouteView::None, (false, true)) => "Long-press where to start".into(),
            (RouteView::None, _) => return,
        };
        let r = egui::Area::new(Id::new("mroute")).fixed_pos(at).order(Order::Foreground).show(ctx, |ui| {
            egui::Frame::new().fill(NAVY).corner_radius(9).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
                ui.set_max_width(max_w - 24.0);
                ui.horizontal(|ui| {
                    // Room for the start and close buttons beside the text.
                    let room = max_w - 24.0 - 40.0 - if done && self.trip.is_none() { 72.0 } else { 0.0 };
                    ui.scope(|ui| {
                        ui.set_max_width(room);
                        ui.add(egui::Label::new(egui::RichText::new(text).color(Color32::WHITE).size(15.0)).wrap());
                    });
                    if done && self.trip.is_none() {
                        let (rect, resp) = ui.allocate_exact_size(vec2(64.0, 28.0), Sense::click());
                        let p = ui.painter();
                        p.rect_filled(rect, CornerRadius::same(14), if resp.is_pointer_button_down_on() { NAVY } else { NAVY_LIGHT });
                        let c = pos2(rect.left() + 15.0, rect.center().y);
                        p.add(Shape::convex_polygon(vec![c + vec2(-4.0, -6.0), c + vec2(6.0, 0.0), c + vec2(-4.0, 6.0)], YELLOW, Stroke::NONE));
                        p.text(pos2(rect.left() + 25.0, rect.center().y), Align2::LEFT_CENTER, "Start", FontId::proportional(14.0), Color32::WHITE);
                        if resp.clicked() {
                            self.toggle_trip(fix);
                            self.follow = true;
                            self.bar_open = true;
                        }
                    }
                    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
                    let c = rect.center();
                    let s = Stroke::new(2.0f32, LABEL);
                    ui.painter().line_segment([c - vec2(6.0, 6.0), c + vec2(6.0, 6.0)], s);
                    ui.painter().line_segment([c + vec2(-6.0, 6.0), c + vec2(6.0, -6.0)], s);
                    if resp.clicked() {
                        tools.clear_route();
                    }
                });
            });
        });
        self.hits.push(r.response.rect.expand(4.0));
    }

    /// In place of the panel while a pin is dropped: its name, how far and
    /// how long from the own position, and buttons to route.
    #[allow(clippy::too_many_arguments)]
    fn pin_sheet(&mut self, ctx: &egui::Context, v: &View, tools: &mut Tools, fix: Option<Fix>, vp: Vec2, top: f32, ins: Insets, rests: [f32; 3]) {
        let now = ctx.input(|i| i.time);
        // Pulled up past its normal height: details, and a saved place's name
        // to edit.
        let more = vp.y - top > rests[1] + 1.0;
        let mut edit = self.name_edit.take();
        let typed_return = std::mem::take(&mut self.typed_return);
        let mut renamed: Option<String> = None;
        let Some((w, name)) = self.pin.as_mut() else { return };
        let w = *w;
        // A saved place goes by its saved name.
        if let Some(i) = tools.saved_at(v, w) {
            *name = Some(tools.saved()[i].name.clone());
        }
        let name = name.get_or_insert_with(|| capitalise(&tools.name_for(v, w))).clone();
        let (lat, lon) = v.latlon(w);
        let rect = Rect::from_min_max(pos2(0.0, top), pos2(vp.x, vp.y));
        self.hits.push(rect);
        let night = *v.night;
        let (bg, ink, card, dim) = if night {
            (NAVY, Color32::WHITE, NAVY_LIGHT, LABEL)
        } else {
            (Color32::from_rgb(246, 244, 238), NAVY, Color32::WHITE, Color32::from_rgb(90, 104, 120))
        };
        let mut close = false;
        let mut chosen: Option<(Option<Marker>, Option<Marker>)> = None;
        let grab = egui::Area::new(Id::new("mpin")).fixed_pos(rect.min).constrain(false).order(Order::Tooltip).show(ctx, |ui| {
            let (rect, grab) = ui.allocate_exact_size(rect.size(), Sense::click_and_drag());
            let p = &ui.painter().clone();
            // A little past the bottom edge, so nothing shows below it.
            p.rect_filled(rect.with_max_y(rect.max.y + 200.0), CornerRadius { nw: 14, ne: 14, sw: 0, se: 0 }, bg);
            let h = rect.center_top() + vec2(0.0, 8.0);
            p.line_segment([h - vec2(16.0, 0.0), h + vec2(16.0, 0.0)], Stroke::new(3.0f32, dim.gamma_multiply(0.6)));
            let (l, r) = (rect.left() + ins.left + 18.0, rect.right() - ins.right - 18.0);

            // Title and close.
            let cx = Rect::from_center_size(pos2(r - 14.0, top + 36.0), Vec2::splat(40.0));
            let resp = ui.interact(cx, Id::new("mpinx"), Sense::click());
            let (c, s) = (cx.center(), Stroke::new(2.2f32, ink));
            p.line_segment([c - vec2(8.0, 8.0), c + vec2(8.0, 8.0)], s);
            p.line_segment([c + vec2(-8.0, 8.0), c + vec2(8.0, -8.0)], s);
            close |= resp.clicked();
            let title = p.layout(name.clone(), FontId::proportional(24.0), ink, r - l - 44.0);
            let title_h = title.size().y.min(60.0);
            p.galley(pos2(l, top + 36.0 - title_h.min(30.0) / 2.0), title, ink);

            // Distance and time from here, or the position without a fix.
            let cr = Rect::from_min_max(pos2(l, top + 66.0), pos2(r, top + 130.0));
            p.rect_filled(cr, CornerRadius::same(12), card);
            let speed_kn = fix.and_then(|f| f.speed).map(|s| s * 3600.0 / 1852.0).filter(|&k| k > 1.0).unwrap_or(tools.speed_kn());
            let (a, b) = match fix {
                Some(f) => {
                    let d = gps::distance((f.lon, f.lat), (lon, lat));
                    (("Distance".to_string(), format!("{:.1} nm", d / 1852.0)), (format!("{speed_kn:.0} kn"), duration(d / (speed_kn * 1852.0 / 3600.0))))
                }
                None => (("Latitude".to_string(), format!("{lat:.4}°")), ("Longitude".to_string(), format!("{lon:.4}°"))),
            };
            let mid = cr.left() + cr.width() * 0.45;
            p.line_segment([pos2(mid, cr.top() + 12.0), pos2(mid, cr.bottom() - 12.0)], Stroke::new(1.0f32, dim.gamma_multiply(0.4)));
            for (x, (label, value)) in [(cr.left() + 16.0, a), (mid + 16.0, b)] {
                p.text(pos2(x, cr.top() + 20.0), Align2::LEFT_CENTER, label, FontId::proportional(14.0), dim);
                p.text(pos2(x, cr.top() + 44.0), Align2::LEFT_CENTER, value, FontId::proportional(24.0), ink);
            }

            // Route here: from the own position. Without one, a route is
            // set up end by end: a start once the destination is set.
            let from_here = fix.is_none() && tools.ends() == (false, true);
            let by = top + 146.0;
            let split = l + (r - l) * 0.6;
            let here_r = Rect::from_min_max(pos2(l, by), pos2(split - 6.0, by + 48.0));
            let save_r = Rect::from_min_max(pos2(split + 6.0, by), pos2(r, by + 48.0));
            let here = ui.interact(here_r, Id::new("mpinto"), Sense::click());
            let save = ui.interact(save_r, Id::new("mpinsave"), Sense::click());
            let fill = if night { Color32::from_rgb(6, 22, 38) } else { NAVY };
            p.rect_filled(here_r, CornerRadius::same(24), if here.is_pointer_button_down_on() { NAVY_LIGHT } else { fill });
            let pc = pos2(here_r.left() + 30.0, here_r.center().y);
            p.add(Shape::convex_polygon(vec![pc + vec2(-7.0, -10.0), pc + vec2(10.0, 0.0), pc + vec2(-7.0, 10.0)], YELLOW, Stroke::NONE));
            let label = if from_here { "Route from here" } else { "Route here" };
            p.text(pos2(here_r.left() + 50.0, here_r.center().y), Align2::LEFT_CENTER, label, FontId::proportional(17.0), Color32::WHITE);
            // Save, or saved (tap again to forget it).
            let saved = tools.saved_at(v, w);
            p.rect(save_r, CornerRadius::same(24), if save.is_pointer_button_down_on() { card } else { bg }, Stroke::new(1.0f32, dim.gamma_multiply(0.5)), StrokeKind::Inside);
            let sc = pos2(save_r.left() + 26.0, save_r.center().y);
            let gold = Color32::from_rgb(240, 170, 0);
            star(p, sc, 9.0, if saved.is_some() { gold } else { Color32::TRANSPARENT }, Stroke::new(1.8f32, if saved.is_some() { gold } else { ink }));
            p.text(pos2(sc.x + 18.0, sc.y), Align2::LEFT_CENTER, if saved.is_some() { "Saved" } else { "Save" }, FontId::proportional(16.0), ink);

            let marker = || Marker { name: name.clone(), world: w };
            if here.clicked() {
                if from_here {
                    chosen = Some((Some(marker()), None));
                } else {
                    let me = fix.map(|f| Marker { name: "My position".into(), world: crate::lonlat_to_world(v.scene, f.lon, f.lat) });
                    chosen = Some((me, Some(marker())));
                }
            }
            if save.clicked() {
                match saved {
                    Some(i) => tools.forget_place(i),
                    None => tools.save_place(v, Some(name.trim_start_matches("Near ").to_string()), w),
                }
                gps::haptic();
            }

            if !more {
                return grab;
            }
            // Pulled up: the name to edit near the top (clear of the
            // keyboard), then where it is.
            let mut y = by + 48.0 + 24.0;
            let label = |y: f32, s: &str| {
                p.text(pos2(l, y), Align2::LEFT_CENTER, s, FontId::proportional(14.0), dim);
            };
            match saved {
                Some(i) => {
                    label(y, "Name");
                    if edit.as_ref().map(|e| e.0) != Some(i) {
                        edit = Some((i, tools.saved()[i].name.clone()));
                    }
                    let buf = &mut edit.as_mut().unwrap().1;
                    let fr = Rect::from_min_max(pos2(l, y + 14.0), pos2(r, y + 58.0));
                    p.rect_filled(fr, CornerRadius::same(10), card);
                    let te = egui::TextEdit::singleline(buf)
                        .font(FontId::proportional(18.0))
                        .text_color(ink)
                        .frame(false)
                        .margin(vec2(12.0, 11.0))
                        .desired_width(fr.width());
                    let resp = ui.put(fr, te);
                    if resp.changed() && !buf.trim().is_empty() {
                        tools.rename_place(i, buf.trim().to_string());
                        renamed = Some(buf.trim().to_string());
                    }
                    if typed_return && resp.has_focus() {
                        resp.surrender_focus();
                    }
                    y += 82.0;
                }
                None => {
                    p.text(pos2(l, y + 8.0), Align2::LEFT_CENTER, "Save the place to give it a name.", FontId::proportional(15.0), dim);
                    y += 40.0;
                }
            }
            let (la, lo) = gps::dm(lon, lat);
            label(y, "Position");
            p.text(pos2(l, y + 24.0), Align2::LEFT_CENTER, format!("{la}  {lo}"), FontId::proportional(18.0), ink);
            y += 60.0;
            if let Some(f) = fix {
                let d = gps::distance((f.lon, f.lat), (lon, lat));
                let far = if d < 1852.0 { format!("{d:.0} m") } else { format!("{:.2} nm", d / 1852.0) };
                label(y, "From you");
                p.text(pos2(l, y + 24.0), Align2::LEFT_CENTER, format!("{:03.0}°  ·  {far}", gps::bearing((f.lon, f.lat), (lon, lat)).round() % 360.0), FontId::proportional(18.0), ink);
            }
            grab
        });
        self.sheet_drag(&grab.inner, now, rests);
        self.name_edit = edit;
        if let (Some(n), Some(pin)) = (renamed, self.pin.as_mut()) {
            pin.1 = Some(n);
        }
        if let Some((from, to)) = chosen {
            if let Some(m) = from {
                tools.set_end(false, m);
            }
            if let Some(m) = to {
                tools.set_end(true, m);
            }
            close = true;
        }
        if close {
            self.close_sheet(now);
        }
    }

    /// In place of the panel: a search field, and below it the saved
    /// places nearest first or, while typing, the places that match, with
    /// how far and which way. Tapping one shows it on the chart with its
    /// sheet.
    #[allow(clippy::too_many_arguments)]
    fn saved_list(&mut self, ctx: &egui::Context, v: &mut View, tools: &mut Tools, fix: Option<Fix>, vp: Vec2, top: f32, ins: Insets, rests: [f32; 3]) {
        let now = ctx.input(|i| i.time);
        // Scrolled by dragging only when pulled up; otherwise a drag moves
        // the sheet.
        let scroll = self.sheet_level == 2 && !self.sheet.busy();
        let rect = Rect::from_min_max(pos2(0.0, top), pos2(vp.x, vp.y));
        self.hits.push(rect);
        let night = *v.night;
        let (bg, ink, card, dim) = if night {
            (NAVY, Color32::WHITE, NAVY_LIGHT, LABEL)
        } else {
            (Color32::from_rgb(246, 244, 238), NAVY, Color32::WHITE, Color32::from_rgb(90, 104, 120))
        };
        // Distances from the own position, else from the middle of the view.
        let from = match fix {
            Some(f) => (f.lon, f.lat),
            None => {
                let (lat, lon) = v.latlon(v.cam.center);
                (lon, lat)
            }
        };
        let searching = !self.query.trim().is_empty();
        if self.query != self.found_for {
            self.found = tools.find(v, &self.query, 30);
            self.found_for = self.query.clone();
        }
        // (name, what it is, where, zoom, saved index).
        let mut rows: Vec<(String, &str, [f64; 2], f64, Option<usize>)> = if searching {
            self.found.iter().map(|(n, k, w, z)| (n.clone(), *k, *w, *z, None)).collect()
        } else {
            tools.saved().iter().enumerate().map(|(i, b)| (b.name.clone(), "", crate::lonlat_to_world(v.scene, b.lon, b.lat), 0.0, Some(i))).collect()
        };
        let far = |w: [f64; 2]| {
            let (lat, lon) = v.latlon(w);
            (gps::distance(from, (lon, lat)), gps::bearing(from, (lon, lat)))
        };
        if !searching {
            rows.sort_by(|a, b| far(a.2).0.total_cmp(&far(b.2).0));
        }
        let field_id = Id::new("msearch");
        let focus = std::mem::take(&mut self.focus_query);
        let typed_return = std::mem::take(&mut self.typed_return);
        let mut open: Option<usize> = None;
        let mut close = false;
        let mut pull_up = false;
        let query = &mut self.query;
        let grab = egui::Area::new(Id::new("mlist")).fixed_pos(rect.min).constrain(false).order(Order::Tooltip).show(ctx, |ui| {
            let (rect, grab) = ui.allocate_exact_size(rect.size(), Sense::click_and_drag());
            let p = &ui.painter().clone();
            p.rect_filled(rect.with_max_y(rect.max.y + 200.0), CornerRadius { nw: 14, ne: 14, sw: 0, se: 0 }, bg);
            let h = rect.center_top() + vec2(0.0, 8.0);
            p.line_segment([h - vec2(16.0, 0.0), h + vec2(16.0, 0.0)], Stroke::new(3.0f32, dim.gamma_multiply(0.6)));
            let (l, r) = (rect.left() + ins.left + 18.0, rect.right() - ins.right - 18.0);

            // The search field, and close.
            let fr = Rect::from_min_max(pos2(l, top + 22.0), pos2(r - 40.0, top + 66.0));
            p.rect_filled(fr, CornerRadius::same(12), card);
            magnifier(p, pos2(fr.left() + 20.0, fr.center().y), 7.0, Stroke::new(2.0f32, dim));
            let clear_r = Rect::from_center_size(pos2(fr.right() - 20.0, fr.center().y), Vec2::splat(36.0));
            let te = egui::TextEdit::singleline(query)
                .id(field_id)
                .hint_text(egui::RichText::new("Search places or a position").color(dim))
                .font(FontId::proportional(17.0))
                .text_color(ink)
                .frame(false)
                .margin(vec2(0.0, 12.0))
                .desired_width(fr.width() - 80.0);
            let tr = Rect::from_min_max(pos2(fr.left() + 38.0, fr.top()), pos2(clear_r.left(), fr.bottom()));
            let field = ui.put(tr, te);
            if focus {
                field.request_focus();
            }
            pull_up |= field.gained_focus();
            if !query.is_empty() {
                p.circle_filled(clear_r.center(), 9.0, dim.gamma_multiply(0.5));
                let (c, s) = (clear_r.center(), Stroke::new(1.6f32, card));
                p.line_segment([c - vec2(3.5, 3.5), c + vec2(3.5, 3.5)], s);
                p.line_segment([c + vec2(-3.5, 3.5), c + vec2(3.5, -3.5)], s);
                if ui.interact(clear_r, Id::new("msearchclear"), Sense::click()).clicked() {
                    query.clear();
                    field.request_focus();
                }
            }
            let cx = Rect::from_center_size(pos2(r - 12.0, fr.center().y), Vec2::splat(40.0));
            let (c, s) = (cx.center(), Stroke::new(2.2f32, ink));
            p.line_segment([c - vec2(8.0, 8.0), c + vec2(8.0, 8.0)], s);
            p.line_segment([c + vec2(-8.0, 8.0), c + vec2(8.0, -8.0)], s);
            close = ui.interact(cx, Id::new("mlistx"), Sense::click()).clicked();
            // Return takes the first match.
            if typed_return && field.has_focus() {
                field.surrender_focus();
                if searching && !rows.is_empty() {
                    open = Some(0);
                }
            }

            let heading = if searching { "Results" } else { "Saved places" };
            p.text(pos2(l, top + 88.0), Align2::LEFT_CENTER, heading, FontId::proportional(14.0), dim);
            let body = Rect::from_min_max(pos2(l - 8.0, top + LIST_HEAD - 4.0), pos2(r + 8.0, rect.bottom() - ins.bottom));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body));
            if rows.is_empty() {
                let none = if searching { "No matches on this chart." } else { "None yet. Long-press the chart and tap Save." };
                child.label(egui::RichText::new(none).color(dim).size(15.0));
                return grab;
            }
            egui::ScrollArea::vertical().auto_shrink(false).drag_to_scroll(scroll).show(&mut child, |ui| {
                for (k, (name, kind, w, _, saved)) in rows.iter().enumerate() {
                    let (row, resp) = ui.allocate_exact_size(vec2(body.width(), LIST_ROW), Sense::click());
                    let p = ui.painter();
                    if resp.is_pointer_button_down_on() {
                        p.rect_filled(row, CornerRadius::same(8), dim.gamma_multiply(0.15));
                    }
                    let ic = pos2(row.left() + 18.0, row.center().y);
                    if saved.is_some() {
                        star(p, ic, 8.0, Color32::from_rgb(240, 170, 0), Stroke::NONE);
                    } else {
                        p.circle_filled(ic, 5.0, ROUTE);
                    }
                    let clip = p.with_clip_rect(row.with_max_x(row.right() - 96.0));
                    let ng = p.layout_no_wrap(name.clone(), FontId::proportional(17.0), ink);
                    if kind.is_empty() {
                        clip.galley(pos2(row.left() + 38.0, row.center().y - ng.size().y / 2.0), ng, ink);
                    } else {
                        clip.galley(pos2(row.left() + 38.0, row.center().y - 2.0 - ng.size().y), ng, ink);
                        clip.text(pos2(row.left() + 38.0, row.center().y + 10.0), Align2::LEFT_CENTER, *kind, FontId::proportional(13.0), dim);
                    }
                    let (d, brg) = far(*w);
                    let dist = if d < 1852.0 { format!("{:.0} m", d) } else { format!("{:.1} nm", d / 1852.0) };
                    p.text(pos2(row.right() - 8.0, row.center().y - 9.0), Align2::RIGHT_CENTER, dist, FontId::proportional(15.0), ink);
                    p.text(pos2(row.right() - 8.0, row.center().y + 10.0), Align2::RIGHT_CENTER, format!("{:03.0}°", brg.round() % 360.0), FontId::proportional(13.0), dim);
                    p.line_segment([pos2(row.left() + 38.0, row.bottom()), pos2(row.right(), row.bottom())], Stroke::new(0.5f32, dim.gamma_multiply(0.4)));
                    if resp.clicked() {
                        open = Some(k);
                    }
                }
            });
            grab
        });
        self.sheet_drag(&grab.inner, now, rests);
        // Typing pulls the sheet up, clear of the keyboard; pulled down,
        // the keyboard goes.
        if pull_up && self.sheet_level < 2 {
            self.sheet_level = 2;
            self.sheet.animate_from(self.sheet.h, now);
        } else if self.sheet_level < 2 {
            ctx.memory_mut(|m| m.surrender_focus(field_id));
        }
        if let Some(k) = open {
            let (name, _, w, z, _) = rows.swap_remove(k);
            if z > 0.0 {
                v.fly_to(w, z);
            } else {
                v.cam.center = w;
            }
            self.follow = false;
            self.pin = Some((w, Some(name)));
            self.list = false;
            ctx.memory_mut(|m| m.surrender_focus(field_id));
        }
        if close {
            self.query.clear();
            ctx.memory_mut(|m| m.surrender_focus(field_id));
            self.close_sheet(now);
        }
    }

    fn button(&mut self, ctx: &egui::Context, id: &str, at: Pos2, icon: impl FnOnce(&egui::Painter, Rect)) -> bool {
        let r = egui::Area::new(Id::new(("mbtn", id))).fixed_pos(at).order(Order::Foreground).show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(Vec2::splat(BUTTON), Sense::click());
            let p = ui.painter();
            let fill = if resp.is_pointer_button_down_on() { NAVY_LIGHT } else { NAVY };
            p.rect_filled(rect, CornerRadius::same(9), fill);
            icon(p, rect);
            resp.clicked()
        });
        self.hits.push(r.response.rect.expand(4.0));
        r.inner
    }

    /// The dashboard: speed and course, and while navigating the trip, and
    /// with a route the distance left and arrival time. Swiped up and down
    /// between minimised (white), part and full screen.
    #[allow(clippy::too_many_arguments)]
    fn panel(&mut self, ctx: &egui::Context, v: &View, tools: &Tools, fix: Option<Fix>, vp: Vec2, top: f32, ins: Insets, route: Option<RouteNow>, speed: f64) {
        // Laid out as the size it is nearest to while moving.
        let layout = [Dash::Min, Dash::Part, Dash::Full]
            .into_iter()
            .min_by(|&a, &b| (dash_height(a, vp, ins) - self.drawer.h).abs().total_cmp(&(dash_height(b, vp, ins) - self.drawer.h).abs()))
            .unwrap();
        let rect = Rect::from_min_max(pos2(0.0, top), pos2(vp.x, vp.y));
        self.hits.push(rect);
        let dash = layout;
        let sog = fix.and_then(|f| f.speed).map(|s| format!("{:.1}", s * 3600.0 / 1852.0)).unwrap_or_else(|| "–".into());
        let cog = fix.and_then(|f| f.course).map(|c| format!("{:.0}°", c.round() % 360.0)).unwrap_or_else(|| "–".into());
        let now = fix.map_or(self.last_fix, |f| f.time);
        let left = route.map(|r| r.prog.map_or(r.distance_m, |p| p.remaining_m));
        let eta_s = route.map(|r| match (r.prog, fix) {
            (Some(p), Some(_)) => p.remaining_m / speed,
            _ => r.secs,
        });
        // Not kept on screen by egui: it would do that with last frame's
        // size and shift the panel up while it grows or shrinks.
        egui::Area::new(Id::new("mpanel")).fixed_pos(rect.min).constrain(false).order(Order::Middle).show(ctx, |ui| {
            let (rect, drag) = ui.allocate_exact_size(rect.size(), Sense::click_and_drag());
            let p = ui.painter();
            let white = dash == Dash::Min;
            let (fill, ink, dim) = if white && !*v.night {
                (Color32::WHITE, NAVY, Color32::from_rgb(110, 122, 136))
            } else {
                (NAVY, Color32::WHITE, LABEL)
            };
            let corner = if dash == Dash::Full { 0 } else { 14 };
            // A little past the bottom edge, so nothing shows below it.
            p.rect_filled(rect.with_max_y(rect.max.y + 200.0), CornerRadius { nw: corner, ne: corner, sw: 0, se: 0 }, fill);
            if dash != Dash::Full {
                let h = rect.center_top() + vec2(0.0, 8.0);
                p.line_segment([h - vec2(16.0, 0.0), h + vec2(16.0, 0.0)], Stroke::new(3.0f32, dim.gamma_multiply(0.6)));
            }
            let inner = Rect::from_min_max(rect.min + vec2(ins.left, 0.0), pos2(rect.max.x - ins.right, rect.max.y - ins.bottom));
            let (lx, rx) = (inner.left() + inner.width() * 0.22, inner.left() + inner.width() * 0.78);
            let big = |p: &egui::Painter, at: Pos2, s: &str, size: f32, c: Color32| {
                p.text(at, Align2::CENTER_CENTER, s, FontId::proportional(size), c);
            };
            let mut play = None;
            match dash {
                Dash::Min => {
                    for (x, label, value) in [(lx, "KNOTS", &sog), (rx, "COURSE", &cog)] {
                        big(p, pos2(x, top + 18.0), label, 11.5, dim);
                        big(p, pos2(x, top + 42.0), value, 26.0, ink);
                    }
                    let c = pos2(inner.center().x, top + 24.0);
                    p.add(Shape::line(vec![c + vec2(-14.0, 4.0), c + vec2(0.0, -3.0), c + vec2(14.0, 4.0)], Stroke::new(2.5f32, dim)));
                    big(p, pos2(c.x, top + 42.0), "EXPAND", 12.5, dim);
                }
                Dash::Part => {
                    let (foot_l, foot_r) = match (&self.trip, left, eta_s) {
                        (Some(t), Some(_), Some(e)) => (format!("TRIP: {:.1} nm", t.metres / 1852.0), format!("ETA: {}", gps::clock(now + e))),
                        (Some(t), None, _) => (format!("TRIP: {:.1} nm", t.metres / 1852.0), format!("TIME: {}", duration(now - t.start))),
                        (None, Some(l), Some(e)) => (format!("LEFT: {:.1} nm", l / 1852.0), format!("ETA: {}", gps::clock(now + e))),
                        _ => (String::new(), String::new()),
                    };
                    for (x, label, value, foot) in [(lx, "KNOTS", &sog, foot_l), (rx, "COURSE", &cog, foot_r)] {
                        big(p, pos2(x, top + 26.0), label, 12.5, LABEL);
                        big(p, pos2(x, top + 58.0), value, 34.0, Color32::WHITE);
                        big(p, pos2(x, top + 92.0), &foot, 12.5, Color32::WHITE);
                    }
                    play = Some((pos2(inner.center().x, top + 58.0), None));
                }
                Dash::Full => {
                    // Under the status bar once open, right under the top
                    // while it is being pulled up.
                    let y0 = inner.top().max(ins.top) + 12.0;
                    // Position and route.
                    let half = (inner.width() - 3.0 * 18.0) / 2.0;
                    let chip_l = Rect::from_min_size(pos2(inner.left() + 18.0, y0), vec2(half, 52.0));
                    let chip_r = Rect::from_min_size(pos2(chip_l.right() + 18.0, y0), vec2(half, 52.0));
                    for c in [chip_l, chip_r] {
                        p.rect_filled(c, CornerRadius::same(8), NAVY_LIGHT.gamma_multiply(0.7));
                    }
                    let (a, b) = fix.map_or(("No position".to_string(), String::new()), |f| gps::dm(f.lon, f.lat));
                    p.text(chip_l.left_center() + vec2(12.0, -9.0), Align2::LEFT_CENTER, a, FontId::proportional(14.0), Color32::WHITE);
                    p.text(chip_l.left_center() + vec2(12.0, 10.0), Align2::LEFT_CENTER, b, FontId::proportional(14.0), Color32::WHITE);
                    let dest = tools.dest_name().filter(|_| route.is_some());
                    p.text(chip_r.left_center() + vec2(12.0, -9.0), Align2::LEFT_CENTER, "Route", FontId::proportional(13.0), LABEL);
                    let name = p.layout_no_wrap(dest.map_or("None – long-press the chart".into(), |d| format!("\u{201c}{d}\u{201d}")), FontId::proportional(14.0), Color32::WHITE);
                    p.with_clip_rect(chip_r.shrink(6.0)).galley(chip_r.left_center() + vec2(12.0, 1.0), name, Color32::WHITE);

                    let (lx, rx) = (inner.left() + inner.width() * 0.27, inner.left() + inner.width() * 0.73);
                    for (x, label, value) in [(lx, "KNOTS (SOG)", &sog), (rx, "COURSE (COG)", &cog)] {
                        big(p, pos2(x, y0 + 86.0), label, 15.0, LABEL);
                        big(p, pos2(x, y0 + 134.0), value, 56.0, Color32::WHITE);
                    }
                    let ly = y0 + 182.0;
                    p.line_segment([pos2(inner.left() + 18.0, ly), pos2(inner.right() - 18.0, ly)], Stroke::new(1.0f32, LABEL.gamma_multiply(0.5)));

                    let cx = inner.center().x;
                    let mut y = ly + 36.0;
                    let row = |y: &mut f32, label: &str, note: Option<&str>, value: String, sub: Option<String>| {
                        big(p, pos2(cx, *y), label, 15.0, LABEL);
                        if let Some(n) = note {
                            *y += 18.0;
                            big(p, pos2(cx, *y), n, 12.5, LABEL);
                        }
                        big(p, pos2(cx, *y + 36.0), &value, 32.0, Color32::WHITE);
                        *y += 90.0;
                        if let Some(s) = sub {
                            big(p, pos2(cx, *y - 16.0), &s, 18.0, Color32::WHITE);
                            *y += 22.0;
                        }
                    };
                    if let Some(t) = &self.trip {
                        row(&mut y, "TRIP", None, format!("{:.1} nm", t.metres / 1852.0), None);
                        if route.is_none() {
                            row(&mut y, "TIME", None, duration(now - t.start), Some(format!("since {}", gps::clock(t.start))));
                        }
                    }
                    if let (Some(l), Some(e)) = (left, eta_s) {
                        row(&mut y, "DISTANCE LEFT", None, format!("{:.1} nm", l / 1852.0), None);
                        row(&mut y, "ETA", Some("Based on current speed"), duration(e), Some(gps::clock(now + e)));
                    }
                    let by = inner.bottom() - 62.0;
                    let caption = if self.trip.is_some() { "STOP NAVIGATING" } else { "START NAVIGATING" };
                    play = Some((pos2(cx, by), Some((pos2(cx, by + 44.0), caption))));
                }
            }

            // Start/stop navigating.
            if let Some((c, caption)) = play {
                let br = Rect::from_center_size(c, Vec2::splat(54.0));
                let resp = ui.interact(br, Id::new("mtrip"), Sense::click());
                p.circle_filled(c, 27.0, if resp.is_pointer_button_down_on() { NAVY_LIGHT.gamma_multiply(1.3) } else { NAVY_LIGHT });
                let s = Stroke::new(2.2f32, YELLOW);
                if self.trip.is_some() {
                    p.rect_stroke(Rect::from_center_size(c, Vec2::splat(18.0)), CornerRadius::same(3), s, StrokeKind::Middle);
                } else {
                    let pts = vec![c + vec2(-6.0, -10.0), c + vec2(11.0, 0.0), c + vec2(-6.0, 10.0)];
                    p.add(Shape::closed_line(pts, s));
                }
                if let Some((at, text)) = caption {
                    big(p, at, text, 13.0, LABEL);
                }
                if resp.clicked() {
                    self.toggle_trip(fix);
                }
            }

            // Swipe up for more, down for less; a tap on the minimised one
            // opens it.
            let now = ui.input(|i| i.time);
            let sizes = [Dash::Min, Dash::Part, Dash::Full];
            if let Some(i) = self.drawer.drag(&drag, now, &sizes.map(|d| dash_height(d, vp, ins))) {
                self.dash = sizes[i];
            } else if drag.clicked() && self.dash == Dash::Min {
                self.dash = Dash::Part;
                self.drawer.animate_from(self.drawer.h, now);
            }
        });
    }
}

/// A magnifying glass: its lens centred at `c`.
fn magnifier(p: &egui::Painter, c: Pos2, r: f32, s: Stroke) {
    p.circle_stroke(c, r, s);
    let d = Vec2::splat(std::f32::consts::FRAC_1_SQRT_2);
    p.line_segment([c + d * r, c + d * (r * 1.9)], Stroke::new(s.width * 1.2, s.color));
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// The route's waypoints as dots, and each leg's course beside it where
/// there is room; legs passed (up to `seg`) in grey.
fn waypoints(p: &egui::Painter, v: &View, path: &[[f64; 2]], seg: Option<usize>, ink: Color32) {
    let pts: Vec<Pos2> = path.iter().map(|&w| v.project(w)).collect();
    let halo = if ink == NAVY { Color32::from_white_alpha(230) } else { Color32::from_black_alpha(200) };
    for (i, w) in pts.windows(2).enumerate() {
        let (a, b) = (w[0], w[1]);
        if (b - a).length() < 70.0 {
            continue;
        }
        let ((lat1, lon1), (lat2, lon2)) = (v.latlon(path[i]), v.latlon(path[i + 1]));
        let brg = gps::bearing((lon1, lat1), (lon2, lat2));
        let m = a + (b - a) * 0.5;
        // Beside the line, on the side away from the turn.
        let n = (b - a).normalized().rot90() * 14.0;
        let at = m + if n.x < 0.0 { -n } else { n };
        let col = if seg.is_some_and(|s| i < s) { PASSED } else { ROUTE };
        let t = format!("{:03.0}°", brg.round() % 360.0);
        for d in [vec2(-1.0, 0.0), vec2(1.0, 0.0), vec2(0.0, -1.0), vec2(0.0, 1.0)] {
            p.text(at + d, Align2::LEFT_CENTER, &t, FontId::proportional(11.0), halo);
        }
        p.text(at, Align2::LEFT_CENTER, t, FontId::proportional(11.0), col);
    }
    for (i, &c) in pts.iter().enumerate() {
        let col = if seg.is_some_and(|s| i <= s) { PASSED } else { ROUTE };
        p.circle(c, 4.5, col, Stroke::new(1.5f32, Color32::WHITE));
    }
}

/// The safe zone on screen: its triangles, those touching the view.
fn zone_mesh(v: &View, z: &SafeZone, col: Color32) -> Shape {
    let mut mesh = egui::Mesh::default();
    let view = Rect::from_min_size(Pos2::ZERO, vec2(v.vp[0] as f32, v.vp[1] as f32)).expand(4.0);
    for t in z.tris.chunks_exact(3) {
        let p = [v.project(t[0]), v.project(t[1]), v.project(t[2])];
        if !view.intersects(Rect::from_points(&p)) {
            continue;
        }
        let i = mesh.vertices.len() as u32;
        for q in p {
            mesh.colored_vertex(q, col);
        }
        mesh.add_triangle(i, i + 1, i + 2);
    }
    Shape::mesh(mesh)
}

/// Everything within `r` of the polyline, as one mesh of row spans (so
/// overlapping legs and corners are not drawn twice), for rows on screen
/// (`0..h`).
fn band(pts: &[Pos2], r: f32, h: f32, col: Color32) -> Shape {
    const STEP: f32 = 0.5;
    let mut mesh = egui::Mesh::default();
    let (lo, hi) = pts.iter().fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.y), b.max(p.y)));
    let (y0, y1) = ((lo - r).max(0.0), (hi + r).min(h));
    let mut spans: Vec<(f32, f32)> = Vec::new();
    let mut y = (y0 / STEP).floor() * STEP;
    while y < y1 {
        let yc = y + STEP / 2.0;
        spans.clear();
        for w in pts.windows(2) {
            if let Some(s) = capsule_row(w[0], w[1], r, yc) {
                spans.push(s);
            }
        }
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut cur: Option<(f32, f32)> = None;
        for &(a, b) in spans.iter().chain(std::iter::once(&(f32::MAX, f32::MAX))) {
            match cur {
                Some((ca, cb)) if a <= cb => cur = Some((ca, cb.max(b))),
                _ => {
                    if let Some((ca, cb)) = cur {
                        mesh.add_colored_rect(Rect::from_min_max(pos2(ca, y), pos2(cb, y + STEP)), col);
                    }
                    cur = Some((a, b));
                }
            }
        }
        y += STEP;
    }
    Shape::mesh(mesh)
}

/// Where row `y` crosses the points within `r` of segment a–b (convex, so
/// one span): the two end discs and the rectangle between them.
fn capsule_row(a: Pos2, b: Pos2, r: f32, y: f32) -> Option<(f32, f32)> {
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for c in [a, b] {
        let dy = y - c.y;
        if dy.abs() <= r {
            let dx = (r * r - dy * dy).sqrt();
            lo = lo.min(c.x - dx);
            hi = hi.max(c.x + dx);
        }
    }
    let d = b - a;
    if d.length() > 0.0 {
        let n = d.normalized().rot90() * r;
        let quad = [a + n, b + n, b - n, a - n];
        for i in 0..4 {
            let (p, q) = (quad[i], quad[(i + 1) % 4]);
            if (p.y - y) * (q.y - y) <= 0.0 && p.y != q.y {
                let x = p.x + (q.x - p.x) * (y - p.y) / (q.y - p.y);
                lo = lo.min(x);
                hi = hi.max(x);
            }
        }
    }
    (lo <= hi).then_some((lo, hi))
}

/// An arrow pointing up turned by `angle` (radians, clockwise).
fn arrow(p: &egui::Painter, c: Pos2, r: f32, angle: f32, col: Color32) {
    let rot = egui::emath::Rot2::from_angle(angle);
    let pt = |x: f32, y: f32| c + rot * vec2(x, y);
    let s = Stroke::new(3.0f32, col);
    p.line_segment([pt(0.0, r), pt(0.0, -r + 2.0)], s);
    p.add(Shape::convex_polygon(vec![pt(0.0, -r - 1.0), pt(8.0, -r + 9.0), pt(-8.0, -r + 9.0)], col, Stroke::NONE));
}

/// A dropped pin with its tip at `at`.
fn pin(p: &egui::Painter, at: Pos2) {
    let c = at - vec2(0.0, 24.0);
    p.circle_filled(at, 3.0, Color32::from_black_alpha(60));
    p.add(Shape::convex_polygon(vec![at, c + vec2(-11.0, 7.0), c + vec2(11.0, 7.0)], OWN, Stroke::NONE));
    p.circle(c, 14.0, OWN, Stroke::new(2.0f32, Color32::WHITE));
    p.circle_filled(c, 6.5, Color32::WHITE);
    p.circle_filled(c, 3.5, OWN);
}

/// "12 min", "1 h 05 min".
fn duration(s: f64) -> String {
    let m = (s / 60.0).floor().max(0.0) as u64;
    if m < 60 { format!("{m} min") } else { format!("{} h {:02} min", m / 60, m % 60) }
}

/// Screen position of a point given in degrees.
fn screen(v: &View, lon: f64, lat: f64) -> Pos2 {
    let w = crate::lonlat_to_world(v.scene, lon, lat);
    pos2(
        ((w[0] - v.cam.center[0]) * v.cam.scale + v.vp[0] / 2.0) as f32,
        ((w[1] - v.cam.center[1]) * v.cam.scale + v.vp[1] / 2.0) as f32,
    )
}

/// Points per metre on screen at a position.
fn px_per_m(v: &View, lon: f64, lat: f64) -> f32 {
    let (lo2, la2) = gps::offset(lon, lat, 90.0, 1000.0);
    (screen(v, lo2, la2) - screen(v, lon, lat)).length() / 1000.0
}

fn metres_text(m: f64) -> String {
    if m >= 1000.0 { format!("{} km", m / 1000.0) } else { format!("{m:.0} m") }
}

/// The ship, its accuracy circle, and the course line ahead marked at
/// round distances and at a round number of minutes.
fn own_ship(p: &egui::Painter, v: &View, f: Fix, ink: Color32) {
    let at = screen(v, f.lon, f.lat);
    let k = px_per_m(v, f.lon, f.lat);
    let acc = f.accuracy as f32 * k;
    if acc > 12.0 {
        p.circle(at, acc, OWN.gamma_multiply(0.10), Stroke::new(1.0f32, OWN.gamma_multiply(0.5)));
    }
    let Some(course) = f.course else {
        p.circle(at, 8.0, OWN, Stroke::new(2.0f32, Color32::WHITE));
        return;
    };
    let a = (course as f32).to_radians();
    let dir = vec2(a.sin(), -a.cos());
    let side = vec2(-dir.y, dir.x);
    let reach = v.vp[0].hypot(v.vp[1]) as f32 * 1.5;
    p.line_segment([at, at + dir * reach], Stroke::new(1.5f32, ink));

    // Distance marks: three round distances at least 45 points apart.
    let font = FontId::proportional(13.0);
    let mut shown = 0;
    let mut last = 0.0;
    for m in [10.0, 25.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0, 20000.0, 50000.0] {
        let d = m as f32 * k;
        if d < 45.0 || d - last < 40.0 {
            continue;
        }
        last = d;
        let q = at + dir * d;
        p.circle_filled(q, 3.5, ink);
        p.text(q - side * 10.0, Align2::RIGHT_CENTER, metres_text(m), font.clone(), ink);
        shown += 1;
        if shown == 3 {
            break;
        }
    }
    // Where the ship will be in a round number of minutes.
    if let Some(speed) = f.speed.filter(|&s| s > 0.3) {
        for min in [1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0] {
            let d = (speed * min * 60.0) as f32 * k;
            if d >= 120.0 {
                let q = at + dir * d;
                p.line_segment([q - side * 6.0, q + side * 6.0], Stroke::new(2.0f32, ink));
                p.text(q + side * 12.0, Align2::LEFT_CENTER, format!("{min:.0} min"), font.clone(), ink);
                break;
            }
        }
    }

    // A hull pointing along the course.
    let rot = |x: f32, y: f32| at + side * x + dir * -y;
    let hull = vec![rot(0.0, -16.0), rot(7.0, -4.0), rot(6.5, 11.0), rot(-6.5, 11.0), rot(-7.0, -4.0)];
    p.add(Shape::convex_polygon(hull, NAVY, Stroke::new(1.8f32, Color32::WHITE)));
    p.circle_filled(at, 2.2, Color32::WHITE);
}

/// "0 —— 100 m" at a round length near 80 points.
fn scale_bar(p: &egui::Painter, v: &View, at: Pos2, ink: Color32) {
    let c = v.cam.center;
    let (lon, lat) = v.scene.to_lonlat(c);
    let k = px_per_m(v, lon, lat) as f64;
    if !(k > 0.0) {
        return;
    }
    let Some(&m) = [5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0, 20000.0, 50000.0, 100000.0]
        .iter()
        .find(|&&m| m * k >= 70.0)
    else {
        return;
    };
    let len = (m * k) as f32;
    let s = Stroke::new(1.5f32, ink);
    p.line_segment([at, at + vec2(len, 0.0)], Stroke::new(2.5f32, ink));
    p.line_segment([at, at - vec2(0.0, 5.0)], s);
    p.line_segment([at + vec2(len, 0.0), at + vec2(len, -5.0)], s);
    let font = FontId::proportional(12.0);
    p.text(at - vec2(0.0, 7.0), Align2::CENTER_BOTTOM, "0", font.clone(), ink);
    p.text(at + vec2(len, -7.0), Align2::CENTER_BOTTOM, metres_text(m), font, ink);
}

fn sun(p: &egui::Painter, r: Rect) {
    let c = r.center();
    let s = Stroke::new(1.8f32, Color32::WHITE);
    p.circle_stroke(c, 5.0, s);
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::FRAC_PI_4;
        let d = vec2(a.cos(), a.sin());
        p.line_segment([c + d * 8.5, c + d * 11.5], s);
    }
}

fn moon(p: &egui::Painter, r: Rect) {
    let c = r.center();
    p.circle_filled(c, 9.0, Color32::WHITE);
    p.circle_filled(c + vec2(4.5, -3.5), 8.0, NAVY);
}

/// The navigation arrow; filled while following.
fn locate(p: &egui::Painter, r: Rect, on: bool) {
    let c = r.center() + vec2(-1.0, 1.0);
    let (tip, a, notch, b) = (c + vec2(10.0, -10.0), c + vec2(-10.0, -1.0), c + vec2(-1.0, 1.0), c + vec2(1.0, 10.0));
    if on {
        p.add(Shape::convex_polygon(vec![tip, a, notch], Color32::WHITE, Stroke::NONE));
        p.add(Shape::convex_polygon(vec![tip, notch, b], Color32::WHITE, Stroke::NONE));
    }
    p.add(Shape::closed_line(vec![tip, a, notch, b], Stroke::new(1.8f32, Color32::WHITE)));
}
