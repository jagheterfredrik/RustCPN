//! The phone layout: map buttons down the right edge, speed and course in a
//! panel at the bottom with a button to start and stop a trip, the own ship
//! with a course line marked in distance and time, and a scale bar.
//!
//! Routes: a long press on the chart drops a pin and swaps the panel for a
//! sheet with its distance and time from the own position, and buttons to
//! route there or from there. The route shows with a card for its
//! length and time; with a position fix the panel gives the distance to go
//! and the ETA, and a dashed line leads to the next turn.
//!
//! On a wide screen (tablet, large window; `WIDE_MIN_W`) the panel and
//! sheets dock in a column at the left instead (`show_wide`): under way it
//! is the dashboard at full height; otherwise search and saved places, or a
//! dropped pin, above a short dashboard.

use egui::{Align2, Color32, CornerRadius, FontId, Id, Order, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Vec2, pos2, vec2};

use crate::debug::debug;
use crate::draw::{house, star};
use crate::gps::{self, Fix};
use crate::start::{Here, Start, StartUi, default_start};
use crate::state::{Bookmark, Marker, RouteView, SafeZone, Tools, View};
use crate::units::{self, M_PER_NM, fmt_distance, fmt_duration};

/// The start of a route from the own position.
const MY_POSITION: &str = "My position";

const NAVY: Color32 = Color32::from_rgb(14, 41, 66);
const NAVY_LIGHT: Color32 = Color32::from_rgb(45, 72, 98);
const YELLOW: Color32 = Color32::from_rgb(255, 212, 0);
const LABEL: Color32 = Color32::from_rgb(168, 186, 204);
const OWN: Color32 = Color32::from_rgb(30, 90, 235);
/// The route ahead, and the part already passed.
const ROUTE: Color32 = Color32::from_rgb(35, 90, 235);
const PASSED: Color32 = Color32::from_rgb(150, 156, 164);
/// Leading zeros of a reading on the navy card, muted.
const HINT: Color32 = Color32::from_rgb(84, 108, 132);
/// A reading from a lost position: greyed, its zeros and outline dimmer.
const STALE_INK: Color32 = Color32::from_rgb(128, 140, 152);
const STALE_HINT: Color32 = Color32::from_rgb(72, 90, 108);
const BUTTON: f32 = 44.0;
const GAP: f32 = 12.0;
const MARGIN: f32 = 14.0;
/// Height of the bottom panel above the home indicator.
const PANEL: f32 = 84.0;
/// How far the panel's text may reach into the home indicator inset.
const INSET_TUCK: f32 = 10.0;
/// The saved list: its title and each row.
const LIST_HEAD: f32 = 104.0;
const LIST_ROW: f32 = 56.0;
/// Time the dashboard takes to settle on a size after a swipe.
const SETTLE_S: f64 = 0.3;
/// Text size of chart objects listed in the pin sheet.
const INFO_SIZE: f32 = 16.0;
/// A fix older than this (seconds) counts as lost.
const STALE_S: f64 = 10.0;
/// A fix less accurate than this (metres) counts as weak.
const WEAK_M: f64 = 25.0;
/// Below this speed (m/s, about 1 kn) course over ground is noise: the last
/// course at speed is held.
const SLOW_MS: f64 = 0.5;
const AMBER: Color32 = Color32::from_rgb(230, 126, 34);
const RED: Color32 = Color32::from_rgb(214, 48, 49);

/// The dashboard's height for a size, home indicator included.
fn dash_height(d: Dash, vp: Vec2, ins: Insets) -> f32 {
    match d {
        Dash::Part => PANEL + (ins.bottom - INSET_TUCK).max(0.0),
        Dash::Full => vp.y,
    }
}

/// The dropped-pin sheet's height above the home indicator.
const SHEET: f32 = 236.0;

/// A screen at least this wide and tall (points) gets the wide layout: a
/// column docked at the left instead of a panel and sheets at the bottom.
/// The height check keeps short, wide windows (desktop `--mobile`) on the
/// phone layout; phones themselves only run upright (ios/Info.plist).
const WIDE_MIN_W: f32 = 700.0;
const WIDE_MIN_H: f32 = 600.0;

/// Height of the compact dashboard card shown with the column away.
const MINI_H: f32 = 70.0;

/// The wide layout's column: its width, system inset at the left included.
fn column_w(vp: Vec2, ins: Insets) -> f32 {
    ins.left + (vp.x * 0.3).clamp(300.0, 360.0)
}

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
    Part,
    Full,
}

struct Trip {
    /// Start, seconds since 1970.
    start: f64,
    metres: f64,
    last: Option<(f64, f64)>,
}

/// The locate button: free, following the own ship, or following with
/// the chart locked against touches (against a sleeve or spray).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Locate {
    Free,
    Follow,
    Locked,
}

/// How long the locate button is held to lock or unlock the chart (seconds).
const HOLD_S: f64 = 0.5;
/// How long a hint by the locate button shows (seconds).
const HINT_S: f64 = 1.5;

impl Locate {
    /// A tap: free → following; following stays (a hint says how to lock);
    /// locked stays locked. The hint to show, if any.
    pub fn tap(self) -> (Locate, Option<&'static str>) {
        match self {
            Locate::Free => (Locate::Follow, None),
            Locate::Follow => (Locate::Follow, Some("Hold to lock")),
            Locate::Locked => (Locate::Locked, Some("Hold to unlock")),
        }
    }

    /// A press held `HOLD_S`: following ⇄ locked (locking needs a
    /// position). Whether it changed (give a haptic), and a hint.
    pub fn hold(self, fix: bool) -> (Locate, bool, Option<&'static str>) {
        match self {
            Locate::Follow if fix => (Locate::Locked, true, None),
            Locate::Follow => (Locate::Follow, false, Some("No GPS position")),
            Locate::Locked => (Locate::Follow, true, None),
            Locate::Free => (Locate::Free, false, Some("Tap to follow first")),
        }
    }

    pub fn following(self) -> bool {
        self != Locate::Free
    }

    /// The chart ignores pans, pinches, twists, taps and long presses.
    pub fn chart_locked(self) -> bool {
        self == Locate::Locked
    }
}

pub struct Mobile {
    /// Keep the own ship in view as it moves; locked against touches.
    pub locate: Locate,
    /// A short hint by the locate button and when it was shown.
    hint: Option<(&'static str, f64)>,
    /// The label flashed beside the compass ("North up", "Course up").
    compass_hint: Option<(&'static str, f64)>,
    /// The locate button's hold has unlocked: its click is not a tap.
    held: bool,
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
    /// The last waypoint reached, for the route (key) it was reached on.
    reached: Option<(u64, usize)>,
    /// The chart objects at the pin, for the pin it was found for, and the
    /// height they take in the sheet.
    pin_info: Option<([f64; 2], Vec<crate::identify::Info>)>,
    pin_extra: f32,
    /// How much taller than one line the pin's name is (it wraps to two).
    title_extra: f32,
    /// At the destination (told once).
    arrived: bool,
    /// The last course over ground at speed, held while slow.
    held_course: Option<f64>,
    /// A GPS warning is showing (its age wants a frame each second).
    gps_alert: bool,
    /// While navigating a route: the bearing of the leg being sailed (leg
    /// up turns the chart to it).
    pub leg: Option<f64>,
    /// Choosing where a route starts (`route_card`).
    start: StartUi,
    /// This frame uses the wide layout (tablet, large window): the column
    /// at the left holds what the phone shows in the panel and sheets.
    wide: bool,
    /// The column is sliding in or out.
    col_moving: bool,
    /// Off iOS: previewing a phone or tablet (`--mobile`), with its screen
    /// insets; else a desktop window, which has none.
    pub preview: bool,
    /// A desktop window's see-through title bar (a Mac's): the UI keeps
    /// below it, the chart runs up under it.
    pub title_bar: f32,
    /// The title bar's frosting (0 to 1), fading in with the pointer in it.
    glass: f32,
    /// The pin shown last frame, to bring the column back for a new one.
    last_pin: Option<[f64; 2]>,
    /// Where the pin opened from the search list is: that pin has a back
    /// button to the list (and slides in over it, docked) in place of close.
    list_pin: Option<[f64; 2]>,
    /// Ships from AIS, as of the store's generation; where each drawn one is
    /// on screen (index into them); the one open in the pin sheet and where;
    /// and the hint beside the AIS button.
    ships: (u64, Vec<crate::ais::Ship>),
    ships_drawn: Vec<(Pos2, usize)>,
    ship_sel: Option<(u32, [f64; 2])>,
    ais_status: crate::ais::Status,
    ais_hint: Option<(&'static str, f64)>,
    /// Docked: sliding back from such a pin to the list.
    going_back: bool,
    /// Docked: the column's rect, to clip pages sliding across it.
    clip: Option<Rect>,
    /// The column is sliding away with a pin or the list on it: they are
    /// cleared once it is gone, so it keeps what it showed meanwhile.
    clear_when_hidden: bool,
    /// A place picked in the list to move the chart to (where, the zoom),
    /// and the move under way.
    fly_target: Option<([f64; 2], f64)>,
    fly: Option<Fly>,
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

/// The chart flying to a place picked in the list, as Google Earth does:
/// out, across and in along the smoothest path for the eye (van Wijk and
/// Nuij's, as d3's `interpolateZoom`), eased, taking longer the farther it
/// goes (`fly_target` asks, `step_fly` moves it each frame).
struct Fly {
    /// The world point at the chart's middle and the zoom at the start.
    from: [f64; 2],
    z0: f64,
    to: [f64; 2],
    /// The view's width in world units at the start and the end.
    w0: f64,
    w1: f64,
    /// The path: its length (`s`), and its shape (`r0`; None when it only
    /// zooms in place).
    s: f64,
    r0: Option<f64>,
    start: f64,
    secs: f64,
}

/// How much a fly zooms out to travel (van Wijk's ρ; √2 as d3 and
/// Google Earth feel).
const FLY_RHO: f64 = std::f64::consts::SQRT_2;

impl Fly {
    fn new(from: [f64; 2], z0: f64, to: [f64; 2], w0: f64, w1: f64, start: f64) -> Fly {
        let (rho, rho2) = (FLY_RHO, FLY_RHO * FLY_RHO);
        let d = (to[0] - from[0]).hypot(to[1] - from[1]);
        let (s, r0) = if d < 1e-9 * w0.max(w1) {
            ((w1 / w0).ln().abs() / rho, None)
        } else {
            let b0 = (w1 * w1 - w0 * w0 + rho2 * rho2 * d * d) / (2.0 * w0 * rho2 * d);
            let b1 = (w1 * w1 - w0 * w0 - rho2 * rho2 * d * d) / (2.0 * w1 * rho2 * d);
            let r0 = ((b0 * b0 + 1.0).sqrt() - b0).ln();
            let r1 = ((b1 * b1 + 1.0).sqrt() - b1).ln();
            ((r1 - r0) / rho, Some(r0))
        };
        // About a second per unit of path (d3's pace), within limits.
        let secs = (s * 0.8).clamp(0.8, 4.0);
        Fly { from, z0, to, w0, w1, s, r0, start, secs }
    }

    /// The middle point and the view's width at `t` (0 to 1) along the path.
    fn at(&self, t: f64) -> ([f64; 2], f64) {
        let rho = FLY_RHO;
        let s = t * self.s;
        match self.r0 {
            None => {
                let w = if self.s == 0.0 { self.w1 } else { self.w0 * (self.w1 / self.w0).powf(t) };
                (self.to, w)
            }
            Some(r0) => {
                let d = (self.to[0] - self.from[0]).hypot(self.to[1] - self.from[1]);
                let u = self.w0 / (rho * rho * d) * (r0.cosh() * (rho * s + r0).tanh() - r0.sinh());
                let p = [self.from[0] + u * (self.to[0] - self.from[0]), self.from[1] + u * (self.to[1] - self.from[1])];
                (p, self.w0 * r0.cosh() / (rho * s + r0).cosh())
            }
        }
    }
}

/// One frame of the phone layout: the screen (points), the system insets,
/// the time, the position (steadied), its age and whether that is too old
/// to trust, the speed for arrival times (m/s) and the chart's rotation (°).
#[derive(Clone, Copy)]
struct Frame {
    vp: Vec2,
    ins: Insets,
    now: f64,
    fix: Option<Fix>,
    age: Option<f64>,
    lost: bool,
    speed: f64,
    rot: f64,
    /// The chart's left edge: the inset on a phone, the column's right edge
    /// in the wide layout.
    left: f32,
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
    /// Which side of it: 1 to starboard (right of the way ahead), -1 to port.
    side: f64,
    leg: Option<Leg>,
}

/// The ship's place on `path` (world units): the nearest point on it, the
/// turn after that, and the length from there to the end, as a share of the
/// whole length (so it converts with the route's own metres). Only segments
/// from waypoint `from` on are looked at: those before it are behind the
/// ship, even where the route comes back close to them.
/// Has point `p` passed waypoint `i` of `path`? True once it is beyond the
/// line through the waypoint that halves the turn there (for the last
/// waypoint, or a full U-turn, the line square to the leg coming in).
fn passed(path: &[[f64; 2]], i: usize, p: [f64; 2]) -> bool {
    if i == 0 || i >= path.len() {
        return false;
    }
    let unit = |a: [f64; 2], b: [f64; 2]| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let l = dx.hypot(dy);
        if l > 0.0 { [dx / l, dy / l] } else { [0.0, 0.0] }
    };
    let w = path[i];
    let u = unit(path[i - 1], w);
    let mut n = u;
    if let Some(&b) = path.get(i + 1) {
        let o = unit(w, b);
        let sum = [u[0] + o[0], u[1] + o[1]];
        if sum[0].hypot(sum[1]) > 1e-6 {
            n = sum;
        }
    }
    (p[0] - w[0]) * n[0] + (p[1] - w[1]) * n[1] > 0.0
}

fn progress(path: &[[f64; 2]], p: [f64; 2], total_m: f64, from: usize) -> Option<Progress> {
    let len = |a: [f64; 2], b: [f64; 2]| (b[0] - a[0]).hypot(b[1] - a[1]);
    let total: f64 = path.windows(2).map(|w| len(w[0], w[1])).sum();
    if path.len() < 2 || total <= 0.0 {
        return None;
    }
    let from = from.min(path.len() - 2);
    let (mut best, mut best_d, mut best_q) = (from, f64::MAX, path[from]);
    for (i, w) in path.windows(2).enumerate().skip(from) {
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
    // World y grows southwards, so a positive cross product is to the right.
    let (a, b) = (path[best], path[best + 1]);
    let cross = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
    let side = if cross >= 0.0 { 1.0 } else { -1.0 };
    Some(Progress {
        seg: best,
        at: best_q,
        next: path[best + 1],
        remaining_m: rest / total * total_m,
        off_m: best_d / total * total_m,
        side,
        leg: None,
    })
}

impl Mobile {
    pub fn new() -> Mobile {
        // The safe zone is off for now: its fill reads as a depth area.
        let dbg = debug();
        // RUSTCPN_DEBUG_ZONE=M shows it at that width.
        let zone = dbg.zone;
        // RUSTCPN_NAVIGATING=1 starts navigating at once (screenshots).
        let trip = dbg.navigating.then_some(Trip { start: 0.0, metres: 0.0, last: None });
        // RUSTCPN_DEBUG_LOCKED=1 starts with the chart locked (screenshots).
        // RUSTCPN_DEBUG_FREE=1 starts not following (screenshots).
        let locate = if dbg.locked {
            Locate::Locked
        } else if dbg.free {
            Locate::Free
        } else {
            Locate::Follow
        };
        Mobile {
            locate,
            hint: None,
            compass_hint: None,
            held: false,
            trip,
            last_fix: f64::NAN,
            zoomed: false,
            hits: Vec::new(),
            night: None,
            pin: None,
            list: dbg.saved,
            tap: None,
            dash: Dash::Part,
            drawer: Drawer::default(),
            sheet: Drawer::default(),
            sheet_level: 0,
            sheet_kind: 0,
            name_edit: None,
            query: dbg.query.clone().unwrap_or_default(),
            found_for: String::new(),
            found: Vec::new(),
            focus_query: false,
            typed_return: false,
            bar_open: true,
            wp: None,
            zone,
            outside: false,
            zone_cells: None,
            reached: None,
            pin_info: None,
            pin_extra: 0.0,
            title_extra: 0.0,
            arrived: false,
            held_course: None,
            gps_alert: false,
            leg: None,
            start: StartUi { picker: dbg.start_picker, ..Default::default() },
            wide: false,
            col_moving: false,
            preview: false,
            title_bar: 0.0,
            glass: 0.0,
            last_pin: None,
            list_pin: None,
            ships: (0, Vec::new()),
            ships_drawn: Vec::new(),
            ship_sel: None,
            ais_status: crate::ais::Status::Off,
            ais_hint: None,
            going_back: false,
            clip: None,
            clear_when_hidden: false,
            fly_target: None,
            fly: None,
        }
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

    /// Outside the safe zone: the warning pulses; or a hint is fading
    /// (wants a frame now and then).
    pub fn pulsing(&self) -> bool {
        self.outside || self.hint.is_some() || self.compass_hint.is_some() || self.ais_hint.is_some()
    }

    /// Following the own ship (locked or not).
    pub fn following(&self) -> bool {
        self.locate.following()
    }

    /// The chart is locked against touches.
    pub fn locked(&self) -> bool {
        self.locate.chart_locked()
    }

    /// The chart moved by hand: no longer following (not while locked).
    pub fn unfollow(&mut self) {
        // A hand on the chart stops a move to a place too.
        self.fly = None;
        self.fly_target = None;
        if !self.locked() {
            self.locate = Locate::Free;
        }
    }

    /// The dashboard or a sheet is settling after a swipe (wants frames).
    pub fn animating(&self) -> bool {
        self.drawer.settle.is_some() || self.sheet.settle.is_some() || self.col_moving || (self.glass > 0.0 && self.glass < 1.0) || self.fly.is_some() || self.fly_target.is_some()
    }

    /// A GPS warning is up: its "… ago" wants redrawing each second.
    pub fn gps_alert(&self) -> bool {
        self.gps_alert
    }

    /// The fix with its course steadied: below about a knot the course over
    /// ground swings at random, so the last course at speed is kept.
    fn steady(&mut self, mut f: Fix) -> Fix {
        if f.speed.is_some_and(|s| s >= SLOW_MS) && f.course.is_some() {
            self.held_course = f.course;
        } else if f.speed.is_some_and(|s| s < SLOW_MS) {
            f.course = self.held_course;
        }
        f
    }

    /// A small coloured note at `at` (top left of it); its rect.
    fn notice(&mut self, ctx: &egui::Context, id: &str, at: Pos2, text: &str, fill: Color32) -> Rect {
        let r = egui::Area::new(Id::new(id)).fixed_pos(at).order(Order::Foreground).show(ctx, |ui| {
            egui::Frame::new().fill(fill).corner_radius(14).inner_margin(egui::Margin::symmetric(12, 6)).show(ui, |ui| {
                ui.label(egui::RichText::new(text).color(Color32::WHITE).size(14.0).strong());
            });
        });
        self.hits.push(r.response.rect.expand(2.0));
        r.response.rect
    }

    /// Return on the keyboard: done typing.
    pub fn typed_return(&mut self) {
        self.typed_return = true;
    }

    /// A long press on the chart at `world`: drops a pin there.
    pub fn long_press(&mut self, world: [f64; 2]) {
        if self.locked() {
            return;
        }
        // Picking the route's start (from the route card).
        if self.start.picking {
            self.start.picked = Some(world);
            return;
        }
        self.list = false;
        self.pin = Some((world, None));
    }

    /// A short tap on the chart: opens a saved place under it, or closes
    /// the sheet.
    pub fn tap(&mut self, screen: [f64; 2]) {
        if self.locked() {
            return;
        }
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
        // The compass choice (and day/night) are kept like the panel's settings.
        tools.save_settings(ctx, *v.night);
        let fix = fix.map(|f| self.steady(f));
        // How good the position is: lost (too old), weak, or fine.
        let age = fix.map(|f| (gps::now() - f.time).max(0.0));
        let lost = age.is_some_and(|a| a > STALE_S);
        if self.night != Some(*v.night) {
            crate::draw::apply_theme(ctx, *v.night);
            self.night = Some(*v.night);
        }
        self.hits.clear();
        let vp = vec2(v.vp[0] as f32, v.vp[1] as f32);
        let now = ctx.input(|i| i.time);
        // Speed for arrival times: over ground when under way, else the
        // planning speed.
        let speed = fix.and_then(|f| f.speed).filter(|&s| s > 0.5).unwrap_or(units::kn_to_ms(tools.speed_kn())).max(0.1);
        self.wide = vp.x >= WIDE_MIN_W && vp.y >= WIDE_MIN_H;
        // Off iOS the caller gives a phone's insets (notch, home bar). A
        // preview keeps them, lower for a wide one (an iPad's bars); a
        // desktop window has none.
        let ins = match (cfg!(target_os = "ios"), self.preview, self.wide) {
            (true, _, _) | (false, true, false) => ins,
            (false, true, true) => Insets { top: 24.0, bottom: 20.0, left: 0.0, right: 0.0 },
            (false, false, _) => Insets { top: self.title_bar, ..Insets::default() },
        };
        let left = if self.wide { column_w(vp, ins) } else { ins.left };
        let fr = Frame { vp, ins, now, fix, age, lost, speed, rot: v.rotation(), left };
        self.step_fly(ctx, v, fr);
        self.update_ships(v, tools, now);
        // With the pointer in the see-through title bar the chart under it
        // is frosted (drawn by the renderer).
        if debug().title_glass {
            (self.title_bar, self.glass) = (32.0, 1.0);
        } else if self.title_bar > 0.0 {
            let over = ctx.input(|i| i.pointer.hover_pos()).is_some_and(|p| p.y < self.title_bar);
            self.glass = ctx.animate_bool_with_time(Id::new("mtitleglass"), over, 0.2);
        }
        if self.wide {
            self.debug_fixtures(v, tools, fix);
            self.update_pin_info(ctx, v, vp, left - ins.left - 36.0);
            self.show_wide(ctx, v, tools, fr);
            return;
        }
        // The dashboard follows a dragging finger, then settles on a size.
        let target = dash_height(self.dash, vp, ins);
        let h = self.drawer.height(target, dash_height(Dash::Part, vp, ins), vp.y, now);
        // RUSTCPN_DEBUG_DASH_H=PX holds the dashboard at a height (screenshots).
        let h = debug().dash_h.unwrap_or(h);
        self.drawer.h = h;
        self.debug_fixtures(v, tools, fix);
        let kind = self.open_sheet(now, h);
        // The saved list: a row per place, up to half the screen.
        let list_h = (LIST_HEAD + LIST_ROW * tools.saved().len().max(1) as f32).min(vp.y * 0.5);
        // What is charted at the pin, listed in its sheet.
        self.update_pin_info(ctx, v, vp, vp.x - ins.left - ins.right - 36.0);
        let rests = self.sheet_rests(kind, list_h, vp, ins);
        let sheet_h = if kind == 0 { 0.0 } else { self.sheet.height(rests[self.sheet_level], 0.0, rests[2], now) };
        let full = kind == 0 && h >= vp.y - 0.5;
        let panel_top = if kind != 0 { (vp.y - sheet_h).min(vp.y - h) } else { vp.y - h };
        tools.route_col = ROUTE;

        if let Some(f) = fix {
            self.log_trip(f);
            if self.following() {
                self.follow(v, tools, f, fr, panel_top);
            }
        }

        let bg = ctx.layer_painter(egui::LayerId::background());
        let ink = if *v.night { Color32::from_rgb(200, 215, 230) } else { NAVY };
        self.paint_zone(&bg, v, tools, vp);
        tools.paint_overlay(ctx, v);
        self.ships_drawn = crate::ais::paint(&bg, v, &self.ships.1);
        let route = self.route_progress(&bg, v, tools, fix, ink);
        let below = |top: f32| Rect::from_min_max(pos2(0.0, top), pos2(vp.x, vp.y));
        if full {
            self.panel(ctx, tools, fr, below(panel_top), None, route);
            return;
        }
        if let Some(f) = fix {
            own_ship(&bg, v, f, ink, lost);
        }
        let x = vp.x - ins.right - MARGIN - BUTTON;
        let top = ins.top + MARGIN;
        self.chart_tap(v, tools, now);
        if let Some((w, _)) = self.pin {
            pin(&bg, v.project(w));
        }
        if panel_top > vp.y * 0.4 {
            scale_bar(&bg, v, pos2(ins.left + MARGIN, panel_top - 22.0), ink);
        }
        self.map_buttons(ctx, v, tools, fr, panel_top);

        let leg = route.and_then(|r| r.prog).and_then(|p| p.leg);
        match (leg.filter(|_| self.trip.is_some()), fix) {
            (Some(leg), Some(_)) => self.route_bar(ctx, tools, fr, pos2(ins.left + MARGIN, top), x - GAP - ins.left - MARGIN, leg),
            _ => self.route_card(ctx, v, tools, fix, pos2(ins.left + MARGIN, top), x - GAP - ins.left - MARGIN),
        }
        self.notices(ctx, fr, top, route);
        self.loading_note(ctx, tools, fr);
        self.paint_zone_exit(&bg, v, fix, route);
        self.paint_way_back(ctx, v, fr, route, panel_top, ink);
        // The dashboard stays below a sheet, to show as it slides away.
        self.panel(ctx, tools, fr, below(vp.y - h), None, route);
        let top = vp.y - sheet_h;
        if self.pin.is_some() {
            self.pin_sheet(ctx, v, tools, fr, below(top), rests);
        } else if self.list {
            self.saved_list(ctx, v, tools, fr, below(top), rests);
        }
    }

    /// The wide layout (tablet, large window): a column docked at the left,
    /// the chart beside it with the map buttons at its right edge. Under way
    /// the column is the dashboard at full height; otherwise it holds the
    /// search and saved places (or a dropped pin) above a short dashboard.
    fn show_wide(&mut self, ctx: &egui::Context, v: &mut View, tools: &mut Tools, fr: Frame) {
        let (vp, ins, now, fix) = (fr.vp, fr.ins, fr.now, fr.fix);
        // A new pin (long press, a tap on a place) brings the column back.
        let pin_at = self.pin.as_ref().map(|p| p.0);
        if pin_at.is_some() && pin_at != self.last_pin {
            tools.column_open = true;
            self.clear_when_hidden = false;
        }
        self.last_pin = pin_at;
        // The column slides out to the left; the chart takes its room.
        let full_w = fr.left;
        let t = ctx.animate_bool_with_time(Id::new("mcolumn"), tools.column_open, 0.25);
        let t = 1.0 - (1.0 - t).powi(3);
        self.col_moving = t > 0.0 && t < 1.0;
        if self.clear_when_hidden && (t == 0.0 || tools.column_open) {
            self.clear_when_hidden = false;
            self.pin = None;
            self.list = false;
        }
        // A place opened from the list slides in over it from the right,
        // and back.
        let from_list = self.from_list();
        let page = ctx.animate_bool_with_time(Id::new("mpage"), from_list && !self.going_back, 0.25);
        let page = 1.0 - (1.0 - page).powi(3);
        if self.going_back && (page == 0.0 || !from_list) {
            self.going_back = false;
            if from_list {
                self.pin = None;
                self.list = true;
            }
        }
        let from_list = self.from_list();
        self.col_moving |= page > 0.0 && page < 1.0;
        // Escape hides the column (what it shows goes once it is away).
        if tools.column_open && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            tools.column_open = false;
            self.clear_when_hidden = true;
        }
        let swipe = self.column_swipe(ctx, tools, full_w, vp);
        let fr = Frame { left: full_w * t + swipe, ..fr };
        // Docked: nothing slides. A pin shows over the list; the list is
        // there whenever not under way, else asked for with search.
        let kind = if self.pin.is_some() {
            1
        } else if self.list || self.trip.is_none() {
            2
        } else {
            0
        };
        if kind != self.sheet_kind {
            self.sheet_kind = kind;
            self.name_edit = None;
        }
        self.sheet_level = 2;
        self.sheet.grab = None;
        self.sheet.settle = None;
        tools.route_col = ROUTE;
        let chart_bottom = vp.y - ins.bottom;

        if let Some(f) = fix {
            self.log_trip(f);
            if self.following() {
                self.follow(v, tools, f, fr, chart_bottom);
            }
        }
        let bg = ctx.layer_painter(egui::LayerId::background());
        let ink = if *v.night { Color32::from_rgb(200, 215, 230) } else { NAVY };
        self.paint_zone(&bg, v, tools, vp);
        tools.paint_overlay(ctx, v);
        self.ships_drawn = crate::ais::paint(&bg, v, &self.ships.1);
        let route = self.route_progress(&bg, v, tools, fix, ink);
        if let Some(f) = fix {
            own_ship(&bg, v, f, ink, fr.lost);
        }
        self.chart_tap(v, tools, now);
        if let Some((w, _)) = self.pin {
            pin(&bg, v.project(w));
        }
        scale_bar(&bg, v, pos2(fr.left + MARGIN, chart_bottom - 22.0), ink);
        self.map_buttons(ctx, v, tools, fr, chart_bottom);

        let x = vp.x - ins.right - MARGIN - BUTTON;
        let top = ins.top + MARGIN;
        let (at, max_w) = (pos2(fr.left + MARGIN, top), x - GAP - fr.left - MARGIN);
        let leg = route.and_then(|r| r.prog).and_then(|p| p.leg);
        match (leg.filter(|_| self.trip.is_some()), fix) {
            (Some(leg), Some(_)) => self.route_bar(ctx, tools, fr, at, max_w, leg),
            _ => self.route_card(ctx, v, tools, fix, at, max_w),
        }
        self.notices(ctx, fr, top, route);
        self.loading_note(ctx, tools, fr);
        self.paint_zone_exit(&bg, v, fix, route);
        // With the compact card down there, the way-back button goes above it.
        let card = t == 0.0 && self.trip.is_some();
        self.paint_way_back(ctx, v, fr, route, if card { chart_bottom - MINI_H - 30.0 } else { chart_bottom }, ink);
        self.column_tab(ctx, tools, fr, chart_bottom);
        // Hidden under way: speed, course and what is left, in a card.
        if card {
            self.mini_dash(ctx, tools, fr, chart_bottom, route);
        }
        if t == 0.0 {
            return;
        }

        let column = Rect::from_min_max(pos2(fr.left - full_w, 0.0), pos2(fr.left, vp.y));
        if kind == 0 {
            self.panel(ctx, tools, fr, column, Some(Dash::Full), route);
            return;
        }
        let part = dash_height(Dash::Part, vp, ins);
        let sheet = column.with_max_y(vp.y - part);
        let rests = [0.0, sheet.height(), sheet.height()];
        if kind == 1 && from_list && page < 1.0 {
            // Both pages, clipped to the column: the list moving off a
            // little to the left, the place coming over it from the right.
            self.clip = Some(sheet);
            let w = sheet.width();
            self.saved_list(ctx, v, tools, fr, sheet.translate(vec2(-0.3 * w * page, 0.0)), rests);
            self.pin_sheet(ctx, v, tools, fr, sheet.translate(vec2(w * (1.0 - page), 0.0)), rests);
            ctx.move_to_top(egui::LayerId::new(Order::Tooltip, Id::new("mpin")));
            self.clip = None;
        } else if kind == 1 {
            self.pin_sheet(ctx, v, tools, fr, sheet, rests);
        } else {
            self.saved_list(ctx, v, tools, fr, sheet, rests);
        }
        self.panel(ctx, tools, fr, column.with_min_y(vp.y - part), Some(Dash::Part), route);
    }

    /// A finger swiping the open column to the left: how far it has moved
    /// it (0 or less); let go far enough, it slides away.
    fn column_swipe(&mut self, ctx: &egui::Context, tools: &mut Tools, full_w: f32, vp: Vec2) -> f32 {
        if !tools.column_open || self.col_moving {
            return 0.0;
        }
        let column = Rect::from_min_max(Pos2::ZERO, pos2(full_w, vp.y));
        let (origin, at, down, released) =
            ctx.input(|i| (i.pointer.press_origin(), i.pointer.interact_pos(), i.pointer.primary_down(), i.pointer.any_released()));
        let (Some(o), Some(p)) = (origin, at) else { return 0.0 };
        let d = p - o;
        // Mostly sideways and to the left, so a scroll of the list or a tap
        // stays what it is.
        if !column.contains(o) || d.x > -12.0 || d.x.abs() < 1.5 * d.y.abs() {
            return 0.0;
        }
        if down {
            return d.x.max(-full_w);
        }
        if released && d.x < -60.0 {
            tools.column_open = false;
        }
        0.0
    }

    /// The tab on the column's edge (or the screen's, with the column
    /// away): slides it out and back.
    fn column_tab(&mut self, ctx: &egui::Context, tools: &mut Tools, fr: Frame, chart_bottom: f32) {
        let size = vec2(26.0, 64.0);
        let at = pos2(fr.left, (fr.ins.top + chart_bottom) / 2.0 - size.y / 2.0);
        let open = tools.column_open;
        let r = egui::Area::new(Id::new("mcoltab")).fixed_pos(at).constrain(false).order(Order::Foreground).show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
            let p = ui.painter();
            let fill = if resp.is_pointer_button_down_on() { NAVY_LIGHT } else { NAVY };
            p.rect_filled(rect, CornerRadius { nw: 0, sw: 0, ne: 10, se: 10 }, fill);
            // A chevron the way it will go.
            let (c, d) = (rect.center(), if open { -1.0 } else { 1.0 });
            p.add(Shape::line(
                vec![c + vec2(-3.0 * d, -7.0), c + vec2(4.0 * d, 0.0), c + vec2(-3.0 * d, 7.0)],
                Stroke::new(2.2f32, Color32::WHITE),
            ));
            resp.clicked()
        });
        // A finger's width around it, the narrow tab is hard to hit.
        self.hits.push(r.response.rect.expand2(vec2(10.0, 4.0)));
        if r.inner {
            tools.column_open = !open;
        }
    }

    /// With the column away under way: speed and course, and the distance
    /// left and arrival (else the trip), in a card at the bottom left. A tap
    /// brings the column back.
    fn mini_dash(&mut self, ctx: &egui::Context, tools: &mut Tools, fr: Frame, chart_bottom: f32, route: Option<RouteNow>) {
        let fix = fr.fix;
        let (sog, cog) = (Reading::sog(fix), Reading::cog(fix));
        let now = fix.map_or(self.last_fix, |f| f.time);
        let foot = match (route, &self.trip) {
            (Some(r), _) => {
                let left = r.prog.map_or(r.distance_m, |p| p.remaining_m);
                let eta = match (r.prog, fix) {
                    (Some(p), Some(_)) => p.remaining_m / fr.speed,
                    _ => r.secs,
                };
                format!("{:.1} nm left · ETA {}", left / M_PER_NM, gps::clock(now + eta))
            }
            (None, Some(t)) => format!("Trip {:.1} nm · {}", t.metres / M_PER_NM, fmt_duration(now - t.start)),
            (None, None) => String::new(),
        };
        let size = vec2(214.0, MINI_H);
        // Clear of the scale bar and its labels.
        let at = pos2(fr.left + MARGIN, chart_bottom - 22.0 - 30.0 - size.y);
        let r = egui::Area::new(Id::new("mminidash")).fixed_pos(at).order(Order::Foreground).show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
            let p = ui.painter();
            p.rect_filled(rect, CornerRadius::same(12), if resp.is_pointer_button_down_on() { NAVY_LIGHT } else { NAVY });
            let (lx, rx) = (rect.left() + 16.0, rect.left() + 112.0);
            for (x, reading, unit) in [(lx, &sog, "kn"), (rx, &cog, "COG")] {
                let slot = reading.paint(p, pos2(x, rect.top() + 8.0), Align2::LEFT_TOP, 26.0, fr.lost);
                p.text(pos2(slot.right() + 5.0, rect.top() + 28.0), Align2::LEFT_BOTTOM, unit, FontId::proportional(12.5), LABEL);
            }
            p.text(pos2(lx, rect.bottom() - 15.0), Align2::LEFT_CENTER, foot, FontId::proportional(13.0), LABEL);
            resp.clicked()
        });
        self.hits.push(r.response.rect.expand(4.0));
        if r.inner {
            tools.column_open = true;
        }
    }

    /// Screenshot fixtures: a pin, or a route planned as *Route here* does.
    fn debug_fixtures(&mut self, v: &View, tools: &mut Tools, fix: Option<Fix>) {
        static DEBUG_COLUMN: std::sync::Once = std::sync::Once::new();
        DEBUG_COLUMN.call_once(|| {
            if debug().column_hidden {
                tools.column_open = false;
            }
        });
        // RUSTCPN_DEBUG_PIN=LON,LAT drops a pin there at the start (screenshots).
        static DEBUG_PIN: std::sync::Once = std::sync::Once::new();
        DEBUG_PIN.call_once(|| {
            if let Some([lon, lat]) = debug().pin {
                let w = crate::lonlat_to_world(v.scene, lon, lat);
                self.pin = Some((w, None));
                self.list = false;
                if debug().pin_from_list {
                    self.list_pin = Some(w);
                }
            }
        });
        // RUSTCPN_DEBUG_ROUTE_TO=LON,LAT routes there as the pin sheet's
        // "Route here" does, choosing the start, and plans it at once;
        // RUSTCPN_DEBUG_START_PICKER=1 opens the list of starts (screenshots).
        static DEBUG_ROUTE: std::sync::Once = std::sync::Once::new();
        DEBUG_ROUTE.call_once(|| {
            if let Some([lon, lat]) = debug().route_to {
                let w = crate::lonlat_to_world(v.scene, lon, lat);
                let name = capitalise(&tools.name_for(v, w));
                let picker = self.start.picker;
                tools.sync = true;
                self.route_to(v, tools, fix, Marker { name, world: w });
                tools.sync = false;
                self.start.picker = picker;
            }
        });
    }

    /// Opens or closes the pin sheet / saved list as `pin` and `list` say.
    /// Returns which sheet is open (0 none, 1 pin, 2 list).
    fn open_sheet(&mut self, now: f64, h: f32) -> u8 {
        // A sheet swiped or closed away is gone once it has slid off.
        if self.sheet_kind != 0 && self.sheet_level == 0 && !self.sheet.busy() {
            self.pin = None;
            self.list = false;
        }
        // A sheet just opened slides up from the bottom (or from where the
        // other one was).
        let kind = if self.pin.is_some() {
            1
        } else if self.list {
            2
        } else {
            0
        };
        if kind != self.sheet_kind {
            if kind != 0 {
                let from = if self.sheet_kind == 0 { 0.0 } else { self.sheet.h };
                // RUSTCPN_DEBUG_SHEET=2 opens it pulled up (screenshots).
                self.sheet_level = debug().sheet.unwrap_or(1).min(2);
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
        kind
    }

    /// The chart objects at the pin, and the room they take in its sheet.
    /// `width` is the room for its text in the sheet.
    fn update_pin_info(&mut self, ctx: &egui::Context, v: &View, vp: Vec2, width: f32) {
        match self.pin {
            Some((w, _)) => {
                if self.pin_info.as_ref().map(|p| p.0) != Some(w) {
                    let ship = self.ship_sel.filter(|(_, sw)| *sw == w);
                    let ship = ship.and_then(|(m, _)| self.ships.1.iter().find(|s| s.mmsi == m));
                    let infos = match ship {
                        Some(s) => vec![s.info(w)],
                        None => {
                            let hits = v.scene.source.features_at(w, 16.0 / v.cam.scale);
                            crate::identify::describe_hits(&hits, Some(v.symbols))
                        }
                    };
                    self.pin_info = Some((w, infos));
                }
                let infos = &self.pin_info.as_ref().expect("set just above").1;
                let indent = infos.iter().any(|i| i.icon.is_some());
                let h: f32 = infos.iter().map(|i| crate::identify::info_height(ctx, width, i, INFO_SIZE, indent) + 12.0).sum();
                // Docked the list scrolls with the rest, so it is shown whole.
                let cap = if self.wide { f32::INFINITY } else { vp.y * 0.32 };
                self.pin_extra = if infos.is_empty() { 0.0 } else { (h + 8.0).min(cap) };
            }
            None => self.pin_info = None,
        }
    }

    /// Adds a new fix to the trip's distance.
    fn log_trip(&mut self, f: Fix) {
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
    }

    /// Keeps the ship in view while following.
    fn follow(&mut self, v: &mut View, tools: &Tools, f: Fix, fr: Frame, panel_top: f32) {
        let (vp, ins) = (fr.vp, fr.ins);
        if !self.zoomed {
            self.zoomed = true;
            if v.cam.zoom() < 13.0 {
                v.cam.set_zoom(14.0);
            }
        }
        // The ship low in the chart area when moving, so the course
        // ahead shows; in the middle when not. Course up (where
        // ahead is up) it is always in the lower third.
        let w = crate::lonlat_to_world(v.scene, f.lon, f.lat);
        let (top, bottom) = (ins.top, panel_top.max(vp.y * 0.45));
        let y = if tools.orient != crate::orient::Mode::North {
            top + (bottom - top) * 0.76
        } else if f.course.is_some() {
            top + (bottom - top) * 0.72
        } else {
            (top + bottom) / 2.0
        };
        // Across the chart: beside the column in the wide layout.
        let x = if self.wide { (fr.left as f64 + v.vp[0]) / 2.0 } else { v.vp[0] / 2.0 };
        v.place(w, [x, y as f64]);
    }

    /// Finds (once per route and width) and paints the safe zone.
    fn paint_zone(&mut self, bg: &egui::Painter, v: &View, tools: &Tools, vp: Vec2) {
        // The safe zone under the route: deep enough water the set width
        // either side, found once per route and width.
        let key = match (self.zone, tools.route_view()) {
            (Some(half), RouteView::Done { path, distance_m, .. }) => Some((half.to_bits(), distance_m.to_bits(), path.len())),
            _ => None,
        };
        match (key, self.zone) {
            (Some(k), Some(half)) => {
                if self.zone_cells.as_ref().map(|z| z.0) != Some(k) {
                    self.zone_cells = tools.safe_zone(half).map(|z| (k, z));
                }
            }
            _ => self.zone_cells = None,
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
    }

    /// Where the ship is along the route, the waypoints reached, and the
    /// safe-zone check; paints the passed part and the line to the next
    /// turn. None without a route.
    fn route_progress(&mut self, bg: &egui::Painter, v: &View, tools: &Tools, fix: Option<Fix>, ink: Color32) -> Option<RouteNow> {
        // Along the route: the part passed in grey, a dashed line to the next
        // turn, and how far and which way that is.
        self.leg = None;
        match tools.route_view() {
            RouteView::Done { path, distance_m, sail_s, wait_s } => {
                // Waypoints reached so far on this route.
                let key = distance_m.to_bits() ^ (path.len() as u64).rotate_left(48);
                if self.reached.map(|r| r.0) != Some(key) {
                    self.reached = Some((key, 0));
                    self.arrived = false;
                }
                let from = self.reached.map_or(0, |r| r.1);
                let mut prog = fix.and_then(|f| progress(path, crate::lonlat_to_world(v.scene, f.lon, f.lat), distance_m, from));
                // Not under way and far off a route planned from elsewhere (at
                // home): the whole route is still to go.
                if self.trip.is_none() && prog.is_some_and(|p| p.off_m > M_PER_NM) {
                    prog = None;
                }
                if let (Some(f), Some(pr), true) = (fix, prog.as_ref(), self.trip.is_some()) {
                    // While navigating, a waypoint is reached once passed
                    // (the ship is beside a later leg) or come within the
                    // arrival circle: wider at speed and with a poor fix.
                    let arrive = (f.speed.unwrap_or(0.0) * 15.0).clamp(30.0, 150.0).max(f.accuracy);
                    let near = |i: usize| {
                        let (lat, lon) = v.latlon(path[i]);
                        gps::distance((f.lon, f.lat), (lon, lat)) < arrive
                    };
                    let here = crate::lonlat_to_world(v.scene, f.lon, f.lat);
                    // Or passed: across the line that halves the turn there,
                    // so a wide pass or an overshoot at a sharp turn never
                    // sends the ship back (within half a mile of it).
                    let past = |i: usize| {
                        let (lat, lon) = v.latlon(path[i]);
                        gps::distance((f.lon, f.lat), (lon, lat)) < 926.0 && passed(path, i, here)
                    };
                    let mut r = from.max(pr.seg);
                    while r + 1 < path.len() && (near(r + 1) || past(r + 1)) {
                        r += 1;
                    }
                    if r + 1 == path.len() && !self.arrived {
                        self.arrived = true;
                        gps::haptic();
                    }
                    self.reached = Some((key, r));
                    // Measured along the legs still ahead from now on.
                    if r > from {
                        prog = progress(path, here, distance_m, r.min(path.len() - 2));
                    }
                }
                let reached = self.reached.map_or(0, |r| r.1);
                if let (Some(f), Some(pr)) = (fix, prog.as_mut()) {
                    let mut passed: Vec<Pos2> = path[..=pr.seg].iter().map(|&w| v.project(w)).collect();
                    passed.push(v.project(pr.at));
                    bg.add(Shape::line(passed, Stroke::new(3.0f32, PASSED)));
                    bg.extend(Shape::dashed_line(&[screen(v, f.lon, f.lat), v.project(pr.next)], Stroke::new(2.0f32, ROUTE), 8.0, 6.0));
                    // The waypoint picked in the bar while still ahead.
                    if self.wp.is_some_and(|i| i <= pr.seg || i >= path.len()) {
                        self.wp = None;
                    }
                    // The next waypoint not yet reached.
                    let next = (pr.seg + 1).max(reached + 1).min(path.len() - 1);
                    let index = self.wp.unwrap_or(next);
                    if self.trip.is_some() {
                        self.leg = Some(crate::orient::bearing(path[next - 1], path[next]));
                    }
                    if index != pr.seg + 1 {
                        bg.extend(Shape::dashed_line(
                            &[screen(v, f.lon, f.lat), v.project(path[index])],
                            Stroke::new(1.5f32, ROUTE.gamma_multiply(0.6)),
                            4.0,
                            6.0,
                        ));
                    }
                    let (lat, lon) = v.latlon(path[index]);
                    pr.leg = Some(Leg {
                        index,
                        count: path.len() - 1,
                        bearing: gps::bearing((f.lon, f.lat), (lon, lat)),
                        metres: gps::distance((f.lon, f.lat), (lon, lat)),
                    });
                }
                waypoints(bg, v, path, prog.map(|p| p.seg), ink);
                // Leaving the safe zone: a tap from the phone, and a warning
                // while outside.
                // Only while navigating.
                let out = self.trip.is_some()
                    && match (&self.zone_cells, fix) {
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
        }
    }

    /// A tap on the chart: picks a start, or opens a saved place or a
    /// charted object, or closes the sheet.
    fn chart_tap(&mut self, v: &View, tools: &Tools, now: f64) {
        // While choosing the start: a tap closes the list or picks it.
        if self.start.picker && self.tap.take().is_some() {
            self.start.picker = false;
        }
        if let Some(t) = self.tap.filter(|_| self.start.picking) {
            self.start.picked = Some(v.cam.screen_to_world([t.x as f64, t.y as f64], v.vp));
            self.tap = None;
        }
        // A tap on a ship opens it: ships move, so they go before what is charted.
        if let Some(i) = self.tap.and_then(|t| crate::ais::hit(&self.ships_drawn, t)) {
            self.tap = None;
            self.open_ship(v, i);
        }
        // A tap on a saved place's star opens it; elsewhere closes sheets.
        if let Some(t) = self.tap.take() {
            let hit = tools
                .saved()
                .iter()
                .map(|b| (b, crate::lonlat_to_world(v.scene, b.lon, b.lat)))
                .find(|(_, w)| (v.project(*w) - t).length() < 22.0);
            // Else a buoy, light, rock or other charted point under it.
            let object = || {
                let w = v.cam.screen_to_world([t.x as f64, t.y as f64], v.vp);
                let hits = v.scene.source.features_at(w, 22.0 / v.cam.scale);
                crate::identify::describe_hits(&hits, Some(v.symbols)).into_iter().find(|i| i.point)
            };
            match hit {
                Some((b, w)) => {
                    self.pin = Some((w, Some(b.name.clone())));
                    self.list = false;
                }
                None => match object() {
                    Some(i) => {
                        self.pin = Some((i.at, Some(i.name.clone().unwrap_or(i.title.clone()))));
                        self.list = false;
                    }
                    None => self.close_sheet(now),
                },
            }
        }
    }

    /// Takes in what AIS has heard since the last frame. An open ship's pin
    /// moves along with it.
    fn update_ships(&mut self, v: &View, tools: &Tools, now: f64) {
        use crate::ais::Status;
        let status = tools.ais.status();
        if status != self.ais_status {
            self.ais_status = status;
            self.ais_hint = match status {
                Status::Searching => Some(("Listening for ships", now)),
                Status::NoDongle => Some(("No AIS receiver found", now)),
                Status::Stopped => Some(("AIS receiver stopped", now)),
                Status::Off | Status::Receiving => None,
            };
        }
        let generation = tools.ais.generation();
        if generation == self.ships.0 {
            return;
        }
        self.ships = (generation, tools.ais.ships());
        if let Some(m) = debug().ship.filter(|_| self.ship_sel.is_none())
            && let Some(i) = self.ships.1.iter().position(|s| s.mmsi == m)
        {
            self.open_ship(v, i);
        }
        let Some((mmsi, old)) = self.ship_sel else { return };
        if self.pin.as_ref().map(|p| p.0) != Some(old) {
            self.ship_sel = None;
            return;
        }
        // Rebuilt with what is new, also when it has not moved.
        self.pin_info = None;
        if let Some(s) = self.ships.1.iter().find(|s| s.mmsi == mmsi) {
            let w = crate::lonlat_to_world(v.scene, s.lon, s.lat);
            self.pin = Some((w, Some(s.title())));
            self.ship_sel = Some((mmsi, w));
            // Moved, not dropped anew: a hidden column stays hidden.
            if self.last_pin == Some(old) {
                self.last_pin = Some(w);
            }
        }
    }

    /// Opens ship `i` in the pin sheet.
    fn open_ship(&mut self, v: &View, i: usize) {
        let s = &self.ships.1[i];
        let w = crate::lonlat_to_world(v.scene, s.lon, s.lat);
        self.pin = Some((w, Some(s.title())));
        self.ship_sel = Some((s.mmsi, w));
        self.pin_info = None;
        self.list = false;
    }

    /// The round buttons at the right edge.
    fn map_buttons(&mut self, ctx: &egui::Context, v: &mut View, tools: &mut Tools, fr: Frame, panel_top: f32) {
        let x = fr.vp.x - fr.ins.right - MARGIN - BUTTON;
        let top = fr.ins.top + MARGIN;
        let now = fr.now;
        // Buttons: day/night and search at the top, follow and zoom above the panel.
        let night = *v.night;
        if self.button(ctx, "night", pos2(x, top), |p, r| if night { sun(p, r) } else { moon(p, r) }) {
            *v.night = !*v.night;
        }
        // Open, not sliding away.
        let list_open = if self.wide { self.sheet_kind == 2 && tools.column_open } else { self.list && self.sheet_level > 0 };
        let saved_pos = pos2(x, top + BUTTON + GAP);
        if self.button(ctx, "saved", saved_pos, |p, r| {
            magnifier(p, r.center() - vec2(2.0, 2.0), 8.5, Stroke::new(2.2f32, if list_open { YELLOW } else { Color32::WHITE }));
        }) {
            if self.wide && tools.column_open {
                // The column out: away, keeping what it shows until gone.
                tools.column_open = false;
                self.clear_when_hidden = true;
            } else if self.wide {
                // The column away: back, with the search.
                tools.column_open = true;
                self.pin = None;
                self.list = true;
                self.focus_query = true;
            } else if list_open {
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
        // The compass: where north is, the mode in its ring. Off north a tap
        // turns to north up; at north it picks course up (leg up on a route)
        // and follows the ship.
        // A desktop window has no GPS: no locate button, and the compass
        // only while the chart is turned, to bring north up again.
        let desktop = !cfg!(target_os = "ios") && !self.preview;
        // Ships from AIS, where a receiver can be plugged in. Off until asked
        // for: the dongle uses power all the time it listens.
        let ais_pos = pos2(x, saved_pos.y + BUTTON + GAP);
        if desktop {
            let on = self.ais_status.on();
            if self.button(ctx, "ais", ais_pos, |p, r| crate::ais::icon(p, r, if on { YELLOW } else { Color32::WHITE })) {
                if on {
                    tools.ais.stop();
                } else {
                    tools.start_ais(crate::ais::Source::Dongle);
                }
            }
            if !hint_label(ctx, "mais_hint", pos2(ais_pos.x - GAP, ais_pos.y + BUTTON / 2.0), self.ais_hint, now) {
                self.ais_hint = None;
            }
        }
        let compass_pos = if desktop { ais_pos + vec2(0.0, BUTTON + GAP) } else { ais_pos };
        if !desktop || v.rotation() != 0.0 {
            self.compass_button(ctx, compass_pos, tools, fr, v.rotation());
        }
        let bottom = panel_top - MARGIN - BUTTON;
        // While the dashboard is pulled up there may be no room for the
        // lower buttons below the upper ones.
        let room = bottom - 2.0 * (BUTTON + 8.0) - GAP >= compass_pos.y + BUTTON + GAP;
        if room
            && self.button(ctx, "minus", pos2(x, bottom), |p, r| {
                p.line_segment([r.center() - vec2(9.0, 0.0), r.center() + vec2(9.0, 0.0)], Stroke::new(2.0f32, Color32::WHITE));
            })
        {
            tools.zoom_now -= 1.0;
        }
        if room
            && self.button(ctx, "plus", pos2(x, bottom - BUTTON - 8.0), |p, r| {
                let s = Stroke::new(2.0f32, Color32::WHITE);
                p.line_segment([r.center() - vec2(9.0, 0.0), r.center() + vec2(9.0, 0.0)], s);
                p.line_segment([r.center() - vec2(0.0, 9.0), r.center() + vec2(0.0, 9.0)], s);
            })
        {
            tools.zoom_now += 1.0;
        }
        if !desktop {
            let at = pos2(x, bottom - 2.0 * (BUTTON + 8.0) - GAP);
            self.locate_button(ctx, fr, at, room);
        }
    }

    /// Locate: tap free → following; hold to lock and to unlock. With a
    /// hint beside it, fading out.
    fn locate_button(&mut self, ctx: &egui::Context, fr: Frame, at: Pos2, room: bool) {
        let (now, fix, lost) = (fr.now, fr.fix, fr.lost);
        let state = self.locate;
        if room {
            let resp = self.button_resp(ctx, "follow", at, |p, r| locate(p, r, state));
            let down_for = ctx.input(|i| i.pointer.press_start_time()).map(|t| now - t).filter(|_| resp.is_pointer_button_down_on());
            if let Some(d) = down_for.filter(|_| !self.held) {
                if d >= HOLD_S {
                    let (s, changed, hint) = self.locate.hold(fix.is_some() && !lost);
                    (self.locate, self.held) = (s, true);
                    self.hint = hint.map(|h| (h, now));
                    if changed {
                        gps::haptic();
                    }
                } else {
                    ctx.request_repaint_after(std::time::Duration::from_secs_f64(HOLD_S - d));
                }
            }
            if resp.clicked() && !self.held {
                let (s, hint) = self.locate.tap();
                self.locate = s;
                self.hint = hint.map(|h| (h, now));
            }
            if down_for.is_none() {
                self.held = false;
            }
        }
        // The hint beside the locate button, fading out.
        if !room || !hint_label(ctx, "mhint", pos2(at.x - GAP, at.y + BUTTON / 2.0), self.hint, now) {
            self.hint = None;
        }
    }

    /// Notices under the route bar, only when something is wrong: off the
    /// route, and a weak or lost position.
    fn notices(&mut self, ctx: &egui::Context, fr: Frame, top: f32, route: Option<RouteNow>) {
        let (fix, age, lost) = (fr.fix, fr.age, fr.lost);
        // Notices under the route bar, only when something is wrong: off
        // the route, and a weak or lost position.
        let mut ny = top + 60.0;
        let off = route.and_then(|r| r.prog).filter(|_| self.trip.is_some() && !lost && !self.arrived);
        if let (Some(p), Some(f)) = (off, fix)
            && p.off_m > (2.0 * f.accuracy).max(25.0)
        {
            let side = if p.side > 0.0 { "right" } else { "left" };
            let text = format!("{} {side} of route", metres_text((p.off_m / 5.0).round() * 5.0));
            let col = if p.off_m > 100.0 { RED } else { AMBER };
            ny = self.notice(ctx, "mxte", pos2(fr.left + MARGIN, ny), &text, col).bottom() + 8.0;
        }
        self.gps_alert = false;
        let gps_text = match (fix, age) {
            (Some(_), Some(a)) if lost => Some((format!("GPS lost · last fix {} ago", fmt_duration(a)), RED)),
            (Some(f), _) if f.accuracy > WEAK_M => Some((format!("Weak GPS · ±{}", metres_text((f.accuracy / 5.0).round() * 5.0)), AMBER)),
            (None, _) if self.trip.is_some() => Some(("No GPS position".to_string(), RED)),
            _ => None,
        };
        if let Some((text, col)) = gps_text {
            self.gps_alert = true;
            self.notice(ctx, "mgps", pos2(fr.left + MARGIN, ny), &text, col);
        }
    }

    /// While another chart or style loads (the C key on a computer): a
    /// note at the top of the chart, under the route card's row.
    fn loading_note(&mut self, ctx: &egui::Context, tools: &Tools, fr: Frame) {
        if !tools.loading() {
            return;
        }
        let what = if tools.chart_loading.is_some() { "Loading chart…" } else { "Loading style…" };
        let x = (fr.left + fr.vp.x) / 2.0 - 60.0;
        self.notice(ctx, "mloading", pos2(x, fr.ins.top + MARGIN + BUTTON + GAP), what, NAVY_LIGHT);
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }

    /// Holding this course leaves the zone: the course line red and dashed
    /// up to where it does.
    fn paint_zone_exit(&self, bg: &egui::Painter, v: &View, fix: Option<Fix>, route: Option<RouteNow>) {
        // Holding this course leaves the zone: the course line red and
        // dashed up to where it does.
        if let (Some(f), Some((_, zc)), true) = (fix, &self.zone_cells, self.trip.is_some() && route.is_some())
            && let Some(course) = f.course
        {
            let start = crate::lonlat_to_world(v.scene, f.lon, f.lat);
            let a = course.to_radians();
            // World units per metre here, from one metre east.
            let (lo2, la2) = gps::offset(f.lon, f.lat, 90.0, 1.0);
            let wpm = {
                let e = crate::lonlat_to_world(v.scene, lo2, la2);
                (e[0] - start[0]).hypot(e[1] - start[1])
            };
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

    /// Outside the zone: a pulsing button bottom left, its arrow the way
    /// back to the route.
    fn paint_way_back(&self, ctx: &egui::Context, v: &View, fr: Frame, route: Option<RouteNow>, panel_top: f32, ink: Color32) {
        let fix = fr.fix;
        // Outside the zone: a pulsing button bottom left, its arrow the way
        // back to the route.
        if let (true, Some(r), Some(f)) = (self.outside, route, fix)
            && let Some(p) = r.prog
        {
            let (lat, lon) = v.latlon(p.at);
            let back = gps::bearing((f.lon, f.lat), (lon, lat));
            let turn = (back - f.course.unwrap_or(0.0) + 540.0).rem_euclid(360.0) - 180.0;
            let c = pos2(fr.left + MARGIN + 26.0, panel_top - 22.0 - 30.0 - 26.0);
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

    /// The heights a sheet rests at: closed, normal, pulled up.
    fn sheet_rests(&self, kind: u8, list_h: f32, vp: Vec2, ins: Insets) -> [f32; 3] {
        let normal = if kind == 1 { SHEET + self.title_extra + self.pin_extra } else { list_h } + ins.bottom;
        [0.0, normal, (vp.y - ins.top - 8.0).max(normal)]
    }

    /// Moves the chart along a fly to a place: the place ends at the
    /// middle of the chart (beside the column, docked).
    fn step_fly(&mut self, ctx: &egui::Context, v: &mut View, fr: Frame) {
        let vp = fr.vp;
        let at = [((if self.wide { fr.left } else { 0.0 } + vp.x) / 2.0) as f64, (vp.y / 2.0) as f64];
        // The chart's width (points) beside the column.
        let chart_w = (vp.x - if self.wide { fr.left } else { 0.0 }).max(1.0) as f64;
        if let Some((to, z1)) = self.fly_target.take() {
            let from = v.cam.screen_to_world(at, v.vp);
            let z0 = v.cam.zoom();
            let w0 = chart_w / v.cam.scale;
            let w1 = w0 / 2f64.powf(z1 - z0);
            self.fly = Some(Fly::new(from, z0, to, w0, w1, fr.now));
        }
        let Some(f) = &self.fly else { return };
        let k = ((fr.now - f.start) / f.secs).clamp(0.0, 1.0);
        // Eased in and out (smootherstep) so it sets off and lands softly.
        let e = k * k * k * (k * (6.0 * k - 15.0) + 10.0);
        let (p, w) = f.at(e);
        v.cam.set_zoom(f.z0 + (f.w0 / w).log2());
        v.place(p, at);
        if k >= 1.0 {
            self.fly = None;
        } else {
            ctx.request_repaint();
        }
    }

    /// The title bar's frosting now (0 to 1).
    pub fn glass(&self) -> f32 {
        self.glass
    }

    /// Whether the pointer at `y` (points) is in the see-through title bar.
    pub fn in_title_bar(&self, y: f64) -> bool {
        y < self.title_bar as f64
    }

    /// The pin was opened from the search list.
    fn from_list(&self) -> bool {
        self.list_pin.is_some() && self.pin.as_ref().map(|p| p.0) == self.list_pin
    }

    /// Slides the open sheet away.
    fn close_sheet(&mut self, now: f64) {
        // Docked: gone at once (the list shows again when not under way).
        if self.wide {
            self.pin = None;
            self.list = false;
        } else if self.sheet_kind != 0 {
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
    fn route_bar(&mut self, ctx: &egui::Context, tools: &Tools, fr: Frame, at: Pos2, max_w: f32, leg: Leg) {
        let Some(f) = fr.fix else { return };
        let (speed, rot) = (fr.speed, fr.rot);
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
            // on the chart as it is turned.
            let angle = turn.unwrap_or(leg.bearing - rot) as f32;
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
                p.add(Shape::line(
                    vec![c + vec2(-3.0 * d, -7.0), c + vec2(4.0 * d, 0.0), c + vec2(-3.0 * d, 7.0)],
                    Stroke::new(2.0f32, Color32::WHITE),
                ));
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
            p.text(
                pos2((tile.right() + block.right()) / 2.0, block.center().y),
                Align2::CENTER_CENTER,
                deg,
                FontId::proportional(20.0),
                Color32::WHITE,
            );

            let x0 = block.right() + 10.0;
            let label = if self.arrived {
                let home = tools.end_markers().1.is_some_and(|b| tools.is_home(b.world));
                if home { "Welcome home" } else { "Arrived" }.to_string()
            } else if leg.index == leg.count {
                "To destination".to_string()
            } else {
                format!("To WP {} of {}", leg.index, leg.count)
            };
            p.text(pos2(x0, rect.top() + 17.0), Align2::LEFT_CENTER, label, FontId::proportional(13.5), Color32::WHITE);
            let info =
                format!("{:03.0}° · {:.1} nm · {}", leg.bearing.round() % 360.0, leg.metres / M_PER_NM, fmt_duration(leg.metres / speed));
            p.text(pos2(x0, rect.top() + 36.0), Align2::LEFT_CENTER, info, FontId::proportional(13.0), LABEL);
            if side(rect.right() - 62.0, "next", true) && leg.index < leg.count {
                self.wp = Some(leg.index + 1);
            }
            let cx = Rect::from_center_size(pos2(rect.right() - 18.0, rect.center().y), vec2(32.0, h));
            cross(p, cx.center(), 6.0, Stroke::new(2.0f32, Color32::WHITE));
            if ui.interact(cx, Id::new("mbarx"), Sense::click()).clicked() {
                self.bar_open = false;
            }
        });
        self.hits.push(r.response.rect.expand(4.0));
    }

    /// Routes to `m`: from the start already chosen if that is a place (not
    /// the own position); else from the start `default_start` picks (the
    /// own position under way or away from home, home, the last start used
    /// or the saved place nearest `m`, offering the own position instead);
    /// else asks.
    fn route_to(&mut self, v: &View, tools: &mut Tools, fix: Option<Fix>, m: Marker) {
        self.start.picker = false;
        self.start.picking = false;
        if tools.end_markers().0.is_some_and(|a| a.name != MY_POSITION) {
            tools.set_end(true, m);
            return;
        }
        let mine = fix.map(|f| crate::lonlat_to_world(v.scene, f.lon, f.lat));
        let (dlat, dlon) = v.latlon(m.world);
        let from = |w: [f64; 2]| {
            let (lat, lon) = v.latlon(w);
            gps::distance((lon, lat), (dlon, dlat))
        };
        let last = tools.last_start();
        let saved: Vec<f64> = tools.saved().iter().map(|b| gps::distance((b.lon, b.lat), (dlon, dlat))).collect();
        let home = tools.home().map(|i| &tools.saved()[i]);
        let here = fix.zip(mine).map(|(f, w)| Here {
            moving: self.trip.is_some() || f.speed.is_some_and(|s| s >= crate::start::MOVING_MS),
            water: tools.near_water(w, 150.0),
            to_dest: from(w),
            to_home: home.map(|b| gps::distance((f.lon, f.lat), (b.lon, b.lat))),
            at_last: last.as_ref().is_some_and(|l| {
                let (lat, lon) = v.latlon(l.world);
                gps::distance((f.lon, f.lat), (lon, lat)) <= crate::start::AT_LAST_M
            }),
        });
        let choice =
            default_start(here, home.map(|b| gps::distance((b.lon, b.lat), (dlon, dlat))), last.as_ref().map(|l| from(l.world)), &saved);
        self.start.auto = mine.is_some() && choice != Start::Mine;
        let a = match choice {
            Start::Mine => mine.map(|w| Marker { name: MY_POSITION.into(), world: w }),
            Start::Home => home.map(|b| home_marker(v, b)),
            Start::Last => last,
            Start::Saved(i) => {
                tools.saved().get(i).map(|b| Marker { name: b.name.clone(), world: crate::lonlat_to_world(v.scene, b.lon, b.lat) })
            }
            Start::Ask => None,
        };
        match a {
            Some(a) => {
                if !matches!(choice, Start::Mine | Start::Home) {
                    tools.remember_start(&a);
                }
                tools.set_route(a, m);
            }
            None => {
                tools.clear_start();
                tools.set_end(true, m);
            }
        }
    }

    /// Sets the route's start as chosen by hand. The own position is
    /// remembered as the last start under the nearest place's name, so the
    /// next route planned from here starts here too.
    fn choose_start(&mut self, v: &View, tools: &mut Tools, m: Marker) {
        let mine = m.name == MY_POSITION;
        if mine {
            tools.remember_start(&Marker { name: capitalise(&tools.name_for(v, m.world)), world: m.world });
        }
        let home = tools.is_home(m.world);
        tools.set_start(m, !mine && !home);
        self.start = StartUi::default();
    }

    /// Top left: the route's length and time with a button to clear it, or
    /// what to do next while it is being set up. Under it where the route
    /// starts, a tap away from a list of other starts.
    fn route_card(&mut self, ctx: &egui::Context, v: &View, tools: &mut Tools, fix: Option<Fix>, at: Pos2, max_w: f32) {
        // A start picked on the chart.
        if let Some(w) = self.start.picked.take() {
            let name = tools.saved_at(v, w).map_or_else(|| capitalise(&tools.name_for(v, w)), |i| tools.saved()[i].name.clone());
            self.choose_start(v, tools, Marker { name, world: w });
        }
        let mine = fix.map(|f| Marker { name: MY_POSITION.into(), world: crate::lonlat_to_world(v.scene, f.lon, f.lat) });
        let done = matches!(tools.route_view(), RouteView::Done { .. });
        let Some(text) = self.card_text(tools) else { return };
        // Where it starts (while not under way).
        let from = self.trip.is_none().then(|| tools.end_markers().0.map_or("Choose".to_string(), |a| a.name.clone()));
        let offer_mine = self.start.auto && mine.is_some() && tools.end_markers().0.is_none_or(|a| a.name != MY_POSITION);
        let mut picker_toggled = false;
        let mut set: Option<Marker> = None;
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
                        p.add(Shape::convex_polygon(
                            vec![c + vec2(-4.0, -6.0), c + vec2(6.0, 0.0), c + vec2(-4.0, 6.0)],
                            YELLOW,
                            Stroke::NONE,
                        ));
                        p.text(
                            pos2(rect.left() + 25.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            "Start",
                            FontId::proportional(14.0),
                            Color32::WHITE,
                        );
                        if resp.clicked() {
                            self.toggle_trip(fix);
                            if !self.following() {
                                self.locate = Locate::Follow;
                            }
                            self.bar_open = true;
                        }
                    }
                    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
                    cross(ui.painter(), rect.center(), 6.0, Stroke::new(2.0f32, LABEL));
                    if resp.clicked() {
                        tools.clear_route();
                        self.start = StartUi::default();
                        // Clearing the route ends navigating it too.
                        if self.trip.is_some() {
                            self.toggle_trip(fix);
                        }
                    }
                });
                // "From: …" with a chevron: opens the list of starts.
                if let Some(name) = &from {
                    let font = FontId::proportional(14.0);
                    let g = ui.painter().layout(format!("From: {name}"), font, LABEL, max_w - 24.0 - 24.0);
                    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 20.0, g.size().y.max(18.0) + 6.0), Sense::click());
                    let p = ui.painter();
                    p.galley(pos2(rect.left(), rect.center().y - g.size().y / 2.0), g, LABEL);
                    let c = pos2(rect.right() - 7.0, rect.center().y);
                    let chev = if self.start.picker {
                        [c + vec2(-4.0, 2.0), c + vec2(0.0, -2.0), c + vec2(4.0, 2.0)]
                    } else {
                        [c + vec2(-4.0, -2.0), c + vec2(0.0, 2.0), c + vec2(4.0, -2.0)]
                    };
                    p.add(Shape::line(chev.to_vec(), Stroke::new(1.8f32, LABEL)));
                    if resp.clicked() {
                        picker_toggled = true;
                    }
                }
                // Chosen for the own position being ashore or far away.
                if offer_mine && from.is_some() {
                    let g = ui.painter().layout_no_wrap("Start from my position instead".into(), FontId::proportional(14.0), YELLOW);
                    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x, g.size().y + 6.0), Sense::click());
                    ui.painter().galley(pos2(rect.left(), rect.center().y - g.size().y / 2.0), g, YELLOW);
                    if resp.clicked() {
                        set = mine.clone();
                    }
                }
            });
        });
        let card = r.response.rect;
        self.hits.push(card.expand(4.0));
        if picker_toggled {
            self.start.picker = !self.start.picker;
        }
        // The list of starts.
        if self.start.picker
            && from.is_some()
            && let Some(m) = self.starts_list(ctx, v, tools, mine.as_ref(), card, max_w)
        {
            set = Some(m);
        }
        if let Some(m) = set {
            self.choose_start(v, tools, m);
        }
    }

    /// What the route card says, or None for no card.
    fn card_text(&self, tools: &Tools) -> Option<String> {
        Some(match (tools.route_view(), tools.ends()) {
            _ if self.start.picking => "Long-press where to start".into(),
            (RouteView::Done { distance_m, sail_s, wait_s, .. }, _) => {
                format!("{:.1} nm · {} ({:.0} kn)", distance_m / M_PER_NM, fmt_duration(sail_s + wait_s), tools.speed_kn())
            }
            (RouteView::Planning, _) => "Planning route…".into(),
            (RouteView::Failed(e), _) => format!("No route: {e}"),
            (RouteView::None, (true, false)) => "Long-press where to go".into(),
            (RouteView::None, (false, true)) => "Long-press where to start".into(),
            (RouteView::None, _) => return None,
        })
    }

    /// The list of starts under the route card: the own position, a point
    /// picked on the chart, and the saved places nearest the destination
    /// first. Returns the one tapped.
    fn starts_list(
        &mut self,
        ctx: &egui::Context,
        v: &View,
        tools: &Tools,
        mine: Option<&Marker>,
        card: Rect,
        max_w: f32,
    ) -> Option<Marker> {
        let mut set: Option<Marker> = None;
        let dest = tools.end_markers().1.map(|b| v.latlon(b.world));
        let d: Vec<f64> = tools.saved().iter().map(|b| dest.map_or(0.0, |(lat, lon)| gps::distance((b.lon, b.lat), (lon, lat)))).collect();
        let home = tools.home();
        let places: Vec<usize> = crate::start::by_distance(&d).into_iter().filter(|&i| Some(i) != home).take(5).collect();
        let w = card.width().max(250.0).min(max_w);
        const ROW: f32 = 40.0;
        let rows = mine.is_some() as usize + home.is_some() as usize + 1 + places.len();
        let pr = Rect::from_min_size(pos2(card.left(), card.bottom() + 6.0), vec2(w, ROW * rows as f32 + 8.0));
        egui::Area::new(Id::new("mstarts")).fixed_pos(pr.min).order(Order::Foreground).show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(pr.size(), Sense::hover());
            let p = ui.painter();
            p.rect_filled(rect, CornerRadius::same(9), NAVY);
            let mut y = rect.top() + 4.0;
            let mut row = |ui: &mut egui::Ui, k: usize, label: &str, right: Option<String>, icon: &dyn Fn(&egui::Painter, Pos2)| {
                let rr = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), ROW));
                let resp = ui.interact(rr, Id::new(("mstart", k)), Sense::click());
                let p = ui.painter();
                if resp.is_pointer_button_down_on() {
                    p.rect_filled(rr.shrink2(vec2(4.0, 0.0)), CornerRadius::same(6), NAVY_LIGHT);
                }
                if k > 0 {
                    p.line_segment(
                        [pos2(rr.left() + 40.0, rr.top()), pos2(rr.right() - 12.0, rr.top())],
                        Stroke::new(1.0f32, LABEL.gamma_multiply(0.3)),
                    );
                }
                icon(p, pos2(rr.left() + 22.0, rr.center().y));
                let rw = right.as_ref().map_or(0.0, |s| s.len() as f32 * 7.5 + 12.0);
                let g = p.layout_no_wrap(label.to_string(), FontId::proportional(15.0), Color32::WHITE);
                let clip = p.with_clip_rect(Rect::from_min_max(rr.min, pos2(rr.right() - 12.0 - rw, rr.bottom())));
                clip.galley(pos2(rr.left() + 40.0, rr.center().y - g.size().y / 2.0), g, Color32::WHITE);
                if let Some(s) = right {
                    p.text(pos2(rr.right() - 12.0, rr.center().y), Align2::RIGHT_CENTER, s, FontId::proportional(13.0), LABEL);
                }
                y += ROW;
                resp.clicked()
            };
            let mut k = 0;
            if let Some(m) = mine {
                if row(ui, k, MY_POSITION, None, &|p, c| {
                    p.circle_filled(c, 6.0, OWN);
                    p.circle_stroke(c, 6.0, Stroke::new(1.5f32, Color32::WHITE));
                }) {
                    set = Some(m.clone());
                }
                k += 1;
            }
            if let Some(i) = home {
                let m = home_marker(v, &tools.saved()[i]);
                let right = dest.map(|_| format!("{:.1} nm", d[i] / M_PER_NM));
                if row(ui, k, &m.name, right, &|p, c| house(p, c, 8.0, Color32::from_rgb(240, 170, 0), Stroke::NONE)) {
                    set = Some(m);
                }
                k += 1;
            }
            if row(ui, k, "Pick on chart", None, &|p, c| {
                let s = Stroke::new(1.6f32, Color32::WHITE);
                p.circle_stroke(c, 6.0, s);
                for d in [vec2(1.0, 0.0), vec2(-1.0, 0.0), vec2(0.0, 1.0), vec2(0.0, -1.0)] {
                    p.line_segment([c + d * 3.0, c + d * 9.0], s);
                }
            }) {
                self.start.picker = false;
                self.start.picking = true;
            }
            k += 1;
            for &i in &places {
                let b = &tools.saved()[i];
                let right = dest.map(|_| format!("{:.1} nm", d[i] / M_PER_NM));
                if row(ui, k, &b.name, right, &|p, c| star(p, c, 8.0, Color32::from_rgb(240, 170, 0), Stroke::NONE)) {
                    set = Some(Marker { name: b.name.clone(), world: crate::lonlat_to_world(v.scene, b.lon, b.lat) });
                }
                k += 1;
            }
        });
        self.hits.push(pr.expand(4.0));
        set
    }

    /// In place of the panel while a pin is dropped: its name, how far and
    /// how long from the own position, and buttons to route.
    fn pin_sheet(&mut self, ctx: &egui::Context, v: &mut View, tools: &mut Tools, fr: Frame, rect: Rect, rests: [f32; 3]) {
        let (now, fix, vp, ins) = (fr.now, fr.fix, fr.vp, fr.ins);
        let wide = self.wide;
        // Docked, the content starts under the status bar.
        let top = rect.top() + if wide { ins.top } else { 0.0 };
        // Pulled up past its normal height (always, docked): details, and a
        // saved place's name to edit.
        let more = wide || vp.y - top > rests[1] + 1.0;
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
        self.hits.push(rect);
        let night = *v.night;
        let mut close = false;
        // Route here (false) or start here (true).
        let mut chosen: Option<(bool, Marker)> = None;
        let mut title_extra = 0.0;
        let from_list = self.from_list();
        let mut back = false;
        let clip = self.clip;
        let grab = egui::Area::new(Id::new("mpin")).fixed_pos(rect.min).constrain(false).order(Order::Tooltip).show(ctx, |ui| {
            if let Some(c) = clip {
                ui.set_clip_rect(c);
            }
            let (rect, grab) = ui.allocate_exact_size(rect.size(), Sense::click_and_drag());
            let p = &ui.painter().clone();
            let sheet = Sheet::paint(p, rect, ins, night, wide);
            let Sheet { ink, dim, l, r, .. } = sheet;

            // Title, and back to the list (opened from it) or close.
            let title_l = if from_list { l + 30.0 } else { l };
            if from_list {
                let bx = Rect::from_center_size(pos2(l + 8.0, top + 36.0), Vec2::splat(40.0));
                let resp = ui.interact(bx, Id::new("mpinback"), Sense::click());
                let c = bx.center();
                p.add(Shape::line(vec![c + vec2(4.0, -9.0), c + vec2(-5.0, 0.0), c + vec2(4.0, 9.0)], Stroke::new(2.4f32, ink)));
                back = resp.clicked();
            } else {
                let cx = Rect::from_center_size(pos2(r - 14.0, top + 36.0), Vec2::splat(40.0));
                let resp = ui.interact(cx, Id::new("mpinx"), Sense::click());
                cross(p, cx.center(), 8.0, Stroke::new(2.2f32, ink));
                if resp.clicked() && self.wide {
                    // Closing it hides the column too, the pin staying on
                    // it until it has slid away.
                    tools.column_open = false;
                    self.clear_when_hidden = true;
                } else {
                    close |= resp.clicked();
                }
            }
            // The name on up to two lines (then …); a second line pushes
            // everything under it down.
            let font = FontId::proportional(24.0);
            let one = p.layout_no_wrap("Ag".into(), font.clone(), ink).size().y;
            let title_w = if from_list { r - title_l } else { r - l - 44.0 };
            let mut job = egui::text::LayoutJob::simple(name.clone(), font, ink, title_w);
            job.wrap.max_rows = 2;
            let title = p.layout_job(job);
            title_extra = (title.size().y - one).max(0.0);
            p.galley(pos2(title_l, top + 36.0 - one / 2.0), title, ink);
            let top = top + title_extra;

            // Distance and time from here, or the position without a fix.
            let cr = Rect::from_min_max(pos2(l, top + 66.0), pos2(r, top + 130.0));
            let speed_kn = fix.and_then(|f| f.speed).map(units::ms_to_kn).filter(|&k| k > 1.0).unwrap_or(tools.speed_kn());
            pin_facts(p, cr, sheet, fix, (lat, lon), speed_kn);

            // Route here: from the own position when on the water nearby,
            // else from a place (`route_to`). Start here: from the pin, to
            // the destination already set.
            let by = top + 146.0;
            let saved = tools.saved_at(v, w);
            let ([here, from, save], bh) = pin_buttons(ui, sheet, by, saved.is_some());
            let marker = || Marker { name: name.clone(), world: w };
            if here.clicked() {
                chosen = Some((false, marker()));
            }
            if from.clicked() {
                chosen = Some((true, marker()));
            }
            if save.clicked() {
                match saved {
                    Some(i) => tools.forget_place(i),
                    None => tools.save_place(v, Some(name.trim_start_matches("Near ").to_string()), w),
                }
                gps::haptic();
            }
            // Under the buttons: set as (or remove) the home port, saving
            // the place first.
            let is_home = saved.is_some_and(|i| tools.saved()[i].home);
            if home_row(ui, sheet, by + bh + 4.0, is_home) {
                match saved {
                    Some(i) => tools.set_home((!is_home).then_some(i)),
                    None => {
                        tools.save_place(v, Some(name.trim_start_matches("Near ").to_string()), w);
                        tools.set_home(tools.saved_at(v, w));
                    }
                }
                gps::haptic();
            }

            // What is charted here: the object tapped first, then others
            // nearby and the areas the pin lies in.
            let mut y = by + bh + 50.0;
            if wide {
                // Docked: everything under the buttons scrolls, the whole
                // list of what is charted here included.
                let body = Rect::from_min_max(pos2(rect.left(), y - 8.0), pos2(rect.right(), rect.bottom()));
                let name_h = if saved.is_some() { 82.0 } else { 40.0 };
                let content_h = 8.0 + self.pin_extra + 4.0 + name_h + 120.0 + 16.0;
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body));
                egui::ScrollArea::vertical().auto_shrink(false).show(&mut child, |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(body.width(), content_h), Sense::hover());
                    let p = ui.painter().clone();
                    let mut y = r.top() + 8.0;
                    if let Some((_, infos)) = &self.pin_info {
                        paint_infos(ctx, &p, v.symbols, infos, sheet, (y, self.pin_extra), rect.right());
                        y += self.pin_extra;
                    }
                    y += 4.0;
                    match saved {
                        Some(i) => {
                            renamed = name_field(ui, tools, sheet, y, i, &mut edit, typed_return);
                            y += 82.0;
                        }
                        None => {
                            p.text(pos2(l, y + 8.0), Align2::LEFT_CENTER, "Save the place to give it a name.", FontId::proportional(15.0), dim);
                            y += 40.0;
                        }
                    }
                    pin_position(&p, sheet, y, (lat, lon), fix);
                });
                return grab;
            }
            if let Some((_, infos)) = &self.pin_info {
                paint_infos(ctx, p, v.symbols, infos, sheet, (y, self.pin_extra), rect.right());
                y += self.pin_extra;
            }
            if !more {
                return grab;
            }
            // Pulled up: the name to edit near the top (clear of the
            // keyboard), then where it is.
            y += 4.0;
            match saved {
                Some(i) => {
                    renamed = name_field(ui, tools, sheet, y, i, &mut edit, typed_return);
                    y += 82.0;
                }
                None => {
                    p.text(pos2(l, y + 8.0), Align2::LEFT_CENTER, "Save the place to give it a name.", FontId::proportional(15.0), dim);
                    y += 40.0;
                }
            }
            pin_position(p, sheet, y, (lat, lon), fix);
            grab
        });
        if !wide {
            self.sheet_drag(&grab.inner, now, rests);
        }
        self.name_edit = edit;
        self.title_extra = title_extra;
        if let (Some(n), Some(pin)) = (renamed, self.pin.as_mut()) {
            pin.1 = Some(n);
        }
        if back {
            if self.wide {
                self.going_back = true;
            } else {
                self.pin = None;
                self.list = true;
            }
        }
        close |= chosen.is_some();
        match chosen {
            Some((false, m)) => self.route_to(v, tools, fix, m),
            Some((true, m)) => self.choose_start(v, tools, m),
            None => {}
        }
        if close {
            self.close_sheet(now);
        }
    }

    /// In place of the panel: a search field, and below it the saved
    /// places nearest first or, while typing, the places that match, with
    /// how far and which way. Tapping one shows it on the chart with its
    /// sheet.
    fn saved_list(&mut self, ctx: &egui::Context, v: &mut View, tools: &mut Tools, fr: Frame, rect: Rect, rests: [f32; 3]) {
        let (now, fix, ins) = (fr.now, fr.fix, fr.ins);
        let wide = self.wide;
        // Docked, the content starts under the status bar and ends above
        // the dashboard (not the home indicator).
        let top = rect.top() + if wide { ins.top } else { 0.0 };
        let bottom = rect.bottom() - if wide { 0.0 } else { ins.bottom };
        // Scrolled by dragging only when pulled up; otherwise a drag moves
        // the sheet.
        let scroll = self.sheet_level == 2 && !self.sheet.busy();
        self.hits.push(rect);
        let night = *v.night;
        // Distances from the own position, else from the middle of the view.
        let from = match fix {
            Some(f) => (f.lon, f.lat),
            None => {
                let (lat, lon) = v.latlon(v.cam.center);
                (lon, lat)
            }
        };
        let searching = !self.query.trim().is_empty();
        let far = |w: [f64; 2]| {
            let (lat, lon) = v.latlon(w);
            (gps::distance(from, (lon, lat)), gps::bearing(from, (lon, lat)))
        };
        let home = tools.home();
        let mut rows = self.list_rows(v, tools, &far);
        let mut go_home = false;
        let field_id = Id::new("msearch");
        let focus = std::mem::take(&mut self.focus_query);
        let typed_return = std::mem::take(&mut self.typed_return);
        let mut open: Option<usize> = None;
        let mut close = false;
        let mut pull_up = false;
        let trip_none = self.trip.is_none();
        let query = &mut self.query;
        let clip = self.clip;
        let grab = egui::Area::new(Id::new("mlist")).fixed_pos(rect.min).constrain(false).order(Order::Tooltip).show(ctx, |ui| {
            if let Some(c) = clip {
                ui.set_clip_rect(c);
            }
            let (rect, grab) = ui.allocate_exact_size(rect.size(), Sense::click_and_drag());
            let p = &ui.painter().clone();
            let sheet = Sheet::paint(p, rect, ins, night, wide);
            let Sheet { ink, dim, l, r, .. } = sheet;

            // The search field, and close (docked and not under way the
            // list stays: close just clears the search).
            // Docked and not under way with nothing typed, close would do
            // nothing: the field takes its room.
            let has_x = !(wide && trip_none && query.is_empty());
            let field_sheet = if has_x { sheet } else { Sheet { r: r + 40.0, ..sheet } };
            let field = search_field(ui, query, field_sheet, top, focus, field_id);
            pull_up |= field.gained_focus();
            if has_x {
                let cx = Rect::from_center_size(pos2(r - 12.0, field.rect.center().y), Vec2::splat(40.0));
                cross(p, cx.center(), 8.0, Stroke::new(2.2f32, ink));
                close = ui.interact(cx, Id::new("mlistx"), Sense::click()).clicked();
            }
            // Return takes the first match.
            if typed_return && field.has_focus() {
                field.surrender_focus();
                if searching && !rows.is_empty() {
                    open = Some(0);
                }
            }

            let heading = if searching { "Results" } else { "Saved places" };
            p.text(pos2(l, top + 88.0), Align2::LEFT_CENTER, heading, FontId::proportional(14.0), dim);
            // Go home: a route to the home port from here.
            if home.is_some() {
                let g = p.layout_no_wrap("Go home".into(), FontId::proportional(15.0), Color32::WHITE);
                let gr = Rect::from_min_max(pos2(r - g.size().x - 46.0, top + 73.0), pos2(r, top + 103.0));
                let resp = ui.interact(gr, Id::new("mgohome"), Sense::click());
                p.rect_filled(gr, CornerRadius::same(15), if resp.is_pointer_button_down_on() { NAVY_LIGHT } else { ROUTE });
                house(p, pos2(gr.left() + 18.0, gr.center().y), 7.0, Color32::WHITE, Stroke::NONE);
                p.galley(pos2(gr.left() + 32.0, gr.center().y - g.size().y / 2.0), g, Color32::WHITE);
                go_home = resp.clicked();
            }
            let body = Rect::from_min_max(pos2(l - 8.0, top + LIST_HEAD - 4.0), pos2(r + 8.0, bottom));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body));
            if rows.is_empty() {
                let none = if searching { "No matches on this chart." } else { "None yet. Long-press the chart and tap Save." };
                child.label(egui::RichText::new(none).color(dim).size(15.0));
                return grab;
            }
            egui::ScrollArea::vertical().auto_shrink(false).drag_to_scroll(scroll).show(&mut child, |ui| {
                for (k, (name, kind, w, _, saved)) in rows.iter().enumerate() {
                    let (row, resp) = ui.allocate_exact_size(vec2(body.width(), LIST_ROW), Sense::click());
                    if resp.is_pointer_button_down_on() {
                        ui.painter().rect_filled(row, CornerRadius::same(8), dim.gamma_multiply(0.15));
                    }
                    let icon = if saved.is_some() && *saved == home {
                        2
                    } else if saved.is_some() {
                        1
                    } else {
                        0
                    };
                    list_row(ui.painter(), row, sheet, (name, kind), icon, far(*w));
                    if resp.clicked() {
                        open = Some(k);
                    }
                }
            });
            grab
        });
        if !wide {
            self.sheet_drag(&grab.inner, now, rests);
        }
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
            // To the place's own zoom (a found place), else close enough
            // to see the harbour: z11, or nearer if already nearer.
            let cur = v.cam.zoom();
            let z = if z > 0.0 { cur.max(z) } else { cur.clamp(11.0, 14.0) };
            self.fly_target = Some((w, z));
            self.locate = Locate::Free;
            self.pin = Some((w, Some(name)));
            self.list_pin = Some(w);
            self.going_back = false;
            self.list = false;
            ctx.memory_mut(|m| m.surrender_focus(field_id));
        }
        if let Some(i) = home.filter(|_| go_home) {
            self.go_home(v, tools, fix, i);
            close = true;
        }
        if close {
            self.query.clear();
            ctx.memory_mut(|m| m.surrender_focus(field_id));
            self.close_sheet(now);
        }
    }

    /// The saved list's rows: the places matching the search, else the
    /// saved places nearest first, the home port at the top.
    fn list_rows(&mut self, v: &View, tools: &Tools, far: &dyn Fn([f64; 2]) -> (f64, f64)) -> Vec<ListRow> {
        let searching = !self.query.trim().is_empty();
        if self.query != self.found_for {
            self.found = tools.find(v, &self.query, 30);
            self.found_for = self.query.clone();
        }
        let mut rows: Vec<ListRow> = if searching {
            self.found.iter().map(|(n, k, w, z)| (n.clone(), *k, *w, *z, None)).collect()
        } else {
            tools
                .saved()
                .iter()
                .enumerate()
                .map(|(i, b)| (b.name.clone(), "", crate::lonlat_to_world(v.scene, b.lon, b.lat), 0.0, Some(i)))
                .collect()
        };
        let home = tools.home();
        if !searching {
            rows.sort_by(|a, b| far(a.2).0.total_cmp(&far(b.2).0));
            // The home port first.
            if let Some(k) = rows.iter().position(|r| r.4.is_some() && r.4 == home) {
                let r = rows.remove(k);
                rows.insert(0, r);
            }
        }
        rows
    }

    /// A route to saved place `i` (the home port): from the own position,
    /// else from the default start.
    fn go_home(&mut self, v: &View, tools: &mut Tools, fix: Option<Fix>, i: usize) {
        let b = &tools.saved()[i];
        let to = Marker { name: b.name.clone(), world: crate::lonlat_to_world(v.scene, b.lon, b.lat) };
        tools.clear_route();
        self.start = StartUi::default();
        match fix {
            Some(f) => tools.set_route(Marker { name: MY_POSITION.into(), world: crate::lonlat_to_world(v.scene, f.lon, f.lat) }, to),
            None => self.route_to(v, tools, fix, to),
        }
    }

    /// The compass button: its needle shows north, its ring the mode
    /// (outline north up, solid yellow course up turning the chart, dashed
    /// course up on hold). Works while locked; the lock stays.
    fn compass_button(&mut self, ctx: &egui::Context, at: Pos2, tools: &mut Tools, fr: Frame, rot: f64) {
        use crate::orient::{Compass, Mode};
        // Course up only while following: browsing drops it to north up
        // (the chart holds its angle until the compass or locate turns it).
        if !self.following() && tools.orient == Mode::Course {
            tools.orient = Mode::North;
        }
        let mode = tools.orient;
        let fix = fr.fix.is_some() && !fr.lost;
        let driving = mode == Mode::Course && self.following() && fix;
        let ring = crate::orient::ring(mode, driving);
        let r = egui::Area::new(Id::new(("mbtn", "compass"))).fixed_pos(at).order(Order::Foreground).show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(Vec2::splat(BUTTON), Sense::click());
            let p = ui.painter();
            let fill = if resp.is_pointer_button_down_on() { NAVY_LIGHT } else { NAVY };
            p.rect_filled(rect, CornerRadius::same(9), fill);
            crate::draw::compass(p, rect.center(), 15.0, rot, Color32::WHITE, LABEL, YELLOW, ring, fill);
            resp.clicked()
        });
        self.hits.push(r.response.rect.expand(4.0));
        if r.inner {
            let text = match crate::orient::compass(mode, driving, rot) {
                Compass::North => {
                    tools.orient = Mode::North;
                    tools.north_now = true;
                    crate::draw::compass_label(Mode::North, false)
                }
                // Course up only while following; never moves the chart.
                Compass::Course if !self.following() => "Follow your position first",
                Compass::Course => {
                    tools.orient = Mode::Course;
                    if fix { crate::draw::compass_label(Mode::Course, self.leg.is_some()) } else { "No GPS position" }
                }
            };
            self.compass_hint = Some((text, fr.now));
        }
        if !hint_label(ctx, "mcompass_hint", pos2(at.x - GAP, at.y + BUTTON / 2.0), self.compass_hint, fr.now) {
            self.compass_hint = None;
        }
    }

    fn button(&mut self, ctx: &egui::Context, id: &str, at: Pos2, icon: impl FnOnce(&egui::Painter, Rect)) -> bool {
        self.button_resp(ctx, id, at, icon).clicked()
    }

    fn button_resp(&mut self, ctx: &egui::Context, id: &str, at: Pos2, icon: impl FnOnce(&egui::Painter, Rect)) -> egui::Response {
        let r = egui::Area::new(Id::new(("mbtn", id))).fixed_pos(at).order(Order::Foreground).show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(Vec2::splat(BUTTON), Sense::click());
            let p = ui.painter();
            let fill = if resp.is_pointer_button_down_on() { NAVY_LIGHT } else { NAVY };
            p.rect_filled(rect, CornerRadius::same(9), fill);
            icon(p, rect);
            resp
        });
        self.hits.push(r.response.rect.expand(4.0));
        r.inner
    }

    /// The dashboard in `rect`: speed and course, and while navigating the
    /// trip, and with a route the distance left and arrival time. Swiped up
    /// and down between part and full screen; or `docked` in the wide
    /// layout's column at that size, square and not swiped.
    fn panel(&mut self, ctx: &egui::Context, tools: &Tools, fr: Frame, rect: Rect, docked: Option<Dash>, route: Option<RouteNow>) {
        let (fix, vp, ins, speed) = (fr.fix, fr.vp, fr.ins, fr.speed);
        let top = rect.top();
        // Laid out as the size it is nearest to while moving.
        let dash = docked.unwrap_or_else(|| {
            [Dash::Part, Dash::Full]
                .into_iter()
                .min_by(|&a, &b| (dash_height(a, vp, ins) - self.drawer.h).abs().total_cmp(&(dash_height(b, vp, ins) - self.drawer.h).abs()))
                .expect("two layouts to pick from")
        });
        self.hits.push(rect);
        let (sog, cog) = (Reading::sog(fix), Reading::cog(fix));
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
            let (fill, dim) = (NAVY, LABEL);
            let corner = if dash == Dash::Full || docked.is_some() { 0 } else { 14 };
            // A little past the bottom edge, so nothing shows below it.
            p.rect_filled(rect.with_max_y(rect.max.y + 200.0), CornerRadius { nw: corner, ne: corner, sw: 0, se: 0 }, fill);
            if dash != Dash::Full && docked.is_none() {
                let h = rect.center_top() + vec2(0.0, 8.0);
                p.line_segment([h - vec2(16.0, 0.0), h + vec2(16.0, 0.0)], Stroke::new(3.0f32, dim.gamma_multiply(0.6)));
            }
            // Docked, the column ends short of the right edge and its inset.
            let right = if docked.is_some() { 0.0 } else { ins.right };
            let inner = Rect::from_min_max(rect.min + vec2(ins.left, 0.0), pos2(rect.max.x - right, rect.max.y - ins.bottom));
            let (lx, rx) = (inner.left() + inner.width() * 0.22, inner.left() + inner.width() * 0.78);
            let big = |p: &egui::Painter, at: Pos2, s: &str, size: f32, c: Color32| {
                p.text(at, Align2::CENTER_CENTER, s, FontId::proportional(size), c);
            };

            let play = match dash {
                Dash::Part => {
                    let (foot_l, foot_r) = match (&self.trip, left, eta_s) {
                        (Some(t), Some(_), Some(e)) => {
                            (format!("TRIP: {:.1} nm", t.metres / M_PER_NM), format!("ETA: {}", gps::clock(now + e)))
                        }
                        (Some(t), None, _) => {
                            (format!("TRIP: {:.1} nm", t.metres / M_PER_NM), format!("TIME: {}", fmt_duration(now - t.start)))
                        }
                        (None, Some(l), Some(e)) => (format!("LEFT: {:.1} nm", l / M_PER_NM), format!("ETA: {}", gps::clock(now + e))),
                        _ => (String::new(), String::new()),
                    };
                    // Everything on the middle of the panel as it shows, home
                    // indicator inset included, a little down for the handle.
                    let cy = top + (dash_height(Dash::Part, vp, ins) + 6.0) / 2.0;
                    for (x, unit, value, foot) in [(lx, "kn", &sog, foot_l), (rx, "COG", &cog, foot_r)] {
                        value.paint_with_unit(p, pos2(x, cy - 11.0), 34.0, unit, fr.lost);
                        big(p, pos2(x, cy + 18.0), &foot, 12.5, Color32::WHITE);
                    }
                    Some((pos2(inner.center().x, cy), None))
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
                    // The last position, greyed like the readings once lost.
                    let ink = if fr.lost { STALE_INK } else { Color32::WHITE };
                    p.text(chip_l.left_center() + vec2(12.0, -9.0), Align2::LEFT_CENTER, a, FontId::proportional(14.0), ink);
                    p.text(chip_l.left_center() + vec2(12.0, 10.0), Align2::LEFT_CENTER, b, FontId::proportional(14.0), ink);
                    let dest = tools.dest_name().filter(|_| route.is_some());
                    p.text(chip_r.left_center() + vec2(12.0, -9.0), Align2::LEFT_CENTER, "Route", FontId::proportional(13.0), LABEL);
                    let name = p.layout_no_wrap(
                        dest.map_or("None – long-press the chart".into(), |d| format!("\u{201c}{d}\u{201d}")),
                        FontId::proportional(14.0),
                        Color32::WHITE,
                    );
                    p.with_clip_rect(chip_r.shrink(6.0)).galley(chip_r.left_center() + vec2(12.0, 1.0), name, Color32::WHITE);

                    let (lx, rx) = (inner.left() + inner.width() * 0.27, inner.left() + inner.width() * 0.73);
                    // Docked beside the chart it is spaced tighter than a
                    // phone's full-screen dashboard.
                    let tight = docked.is_some();
                    let (label_y, value_y, line_y) = if tight { (74.0, 114.0, 152.0) } else { (86.0, 134.0, 182.0) };
                    for (x, label, value) in [(lx, "KNOTS (SOG)", &sog), (rx, "COURSE (COG)", &cog)] {
                        big(p, pos2(x, y0 + label_y), label, 15.0, LABEL);
                        value.paint(p, pos2(x, y0 + value_y), Align2::CENTER_CENTER, 56.0, fr.lost);
                    }
                    let ly = y0 + line_y;
                    p.line_segment(
                        [pos2(inner.left() + 18.0, ly), pos2(inner.right() - 18.0, ly)],
                        Stroke::new(1.0f32, LABEL.gamma_multiply(0.5)),
                    );

                    let cx = inner.center().x;
                    let mut y = ly + if tight { 30.0 } else { 36.0 };
                    let (value_dy, row_h) = if tight { (30.0, 72.0) } else { (36.0, 90.0) };
                    let row = |y: &mut f32, label: &str, note: Option<&str>, value: String, sub: Option<String>| {
                        big(p, pos2(cx, *y), label, 15.0, LABEL);
                        if let Some(n) = note {
                            *y += 18.0;
                            big(p, pos2(cx, *y), n, 12.5, LABEL);
                        }
                        big(p, pos2(cx, *y + value_dy), &value, 32.0, Color32::WHITE);
                        *y += row_h;
                        if let Some(s) = sub {
                            big(p, pos2(cx, *y - 16.0), &s, 18.0, Color32::WHITE);
                            *y += 22.0;
                        }
                    };
                    if let Some(t) = &self.trip {
                        row(&mut y, "TRIP", None, format!("{:.1} nm", t.metres / M_PER_NM), None);
                        if route.is_none() {
                            row(&mut y, "TIME", None, fmt_duration(now - t.start), Some(format!("since {}", gps::clock(t.start))));
                        }
                    }
                    if let (Some(l), Some(e)) = (left, eta_s) {
                        row(&mut y, "DISTANCE LEFT", None, format!("{:.1} nm", l / M_PER_NM), None);
                        row(&mut y, "ETA", Some("Based on current speed"), fmt_duration(e), Some(gps::clock(now + e)));
                    }
                    let by = inner.bottom() - 62.0;
                    let caption = if self.trip.is_some() { "STOP NAVIGATING" } else { "START NAVIGATING" };
                    Some((pos2(cx, by), Some((pos2(cx, by + 44.0), caption))))
                }
            };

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

            // Swipe up for more, down for less.
            if docked.is_some() {
                return;
            }
            let now = ui.input(|i| i.time);
            let sizes = [Dash::Part, Dash::Full];
            if let Some(i) = self.drawer.drag(&drag, now, &sizes.map(|d| dash_height(d, vp, ins))) {
                self.dash = sizes[i];
            }
        });
    }
}

/// A magnifying glass: its lens centred at `c`.
/// A saved-list row: (name, what it is, where, zoom, saved index).
type ListRow = (String, &'static str, [f64; 2], f64, Option<usize>);

/// How a sheet (pin sheet, saved list) is drawn: its colours, and the left
/// and right edges of its content.
#[derive(Clone, Copy)]
struct Sheet {
    bg: Color32,
    ink: Color32,
    card: Color32,
    dim: Color32,
    l: f32,
    r: f32,
    night: bool,
}

impl Sheet {
    /// Paints a sheet's background in `rect` (a little past the bottom
    /// edge, so nothing shows below it) and its handle; `docked` in the
    /// wide layout's column: square, no handle, the inset only at the left.
    fn paint(p: &egui::Painter, rect: Rect, ins: Insets, night: bool, docked: bool) -> Sheet {
        let (bg, ink, card, dim) = if night {
            (NAVY, Color32::WHITE, NAVY_LIGHT, LABEL)
        } else {
            (Color32::from_rgb(246, 244, 238), NAVY, Color32::WHITE, Color32::from_rgb(90, 104, 120))
        };
        if docked {
            p.rect_filled(rect, CornerRadius::ZERO, bg);
            let (l, r) = (rect.left() + ins.left + 18.0, rect.right() - 18.0);
            return Sheet { bg, ink, card, dim, l, r, night };
        }
        p.rect_filled(rect.with_max_y(rect.max.y + 200.0), CornerRadius { nw: 14, ne: 14, sw: 0, se: 0 }, bg);
        let h = rect.center_top() + vec2(0.0, 8.0);
        p.line_segment([h - vec2(16.0, 0.0), h + vec2(16.0, 0.0)], Stroke::new(3.0f32, dim.gamma_multiply(0.6)));
        let (l, r) = (rect.left() + ins.left + 18.0, rect.right() - ins.right - 18.0);
        Sheet { bg, ink, card, dim, l, r, night }
    }
}

/// An × of half-size `k` at `c`.
fn cross(p: &egui::Painter, c: Pos2, k: f32, s: Stroke) {
    p.line_segment([c - vec2(k, k), c + vec2(k, k)], s);
    p.line_segment([c + vec2(-k, k), c + vec2(k, -k)], s);
}

/// The pin sheet's card: distance and time from the own position at
/// `speed_kn`, or the pin's position without a fix.
fn pin_facts(p: &egui::Painter, cr: Rect, s: Sheet, fix: Option<Fix>, (lat, lon): (f64, f64), speed_kn: f64) {
    let (ink, dim) = (s.ink, s.dim);
    p.rect_filled(cr, CornerRadius::same(12), s.card);
    let (a, b) = match fix {
        Some(f) => {
            let d = gps::distance((f.lon, f.lat), (lon, lat));
            (
                ("Distance".to_string(), format!("{:.1} nm", d / M_PER_NM)),
                (format!("{speed_kn:.0} kn"), fmt_duration(d / units::kn_to_ms(speed_kn))),
            )
        }
        None => (("Latitude".to_string(), format!("{lat:.4}°")), ("Longitude".to_string(), format!("{lon:.4}°"))),
    };
    let mid = cr.left() + cr.width() * 0.45;
    p.line_segment([pos2(mid, cr.top() + 12.0), pos2(mid, cr.bottom() - 12.0)], Stroke::new(1.0f32, dim.gamma_multiply(0.4)));
    for (x, (label, value)) in [(cr.left() + 16.0, a), (mid + 16.0, b)] {
        p.text(pos2(x, cr.top() + 20.0), Align2::LEFT_CENTER, label, FontId::proportional(14.0), dim);
        p.text(pos2(x, cr.top() + 44.0), Align2::LEFT_CENTER, value, FontId::proportional(24.0), ink);
    }
}

/// The pin sheet's buttons at `by`: Route here, Start here and Save (or
/// Saved), in a row, or where that is too narrow (the wide layout's column)
/// Route here above the other two. Returns their responses in that order,
/// and the height they take.
fn pin_buttons(ui: &egui::Ui, s: Sheet, by: f32, saved: bool) -> ([egui::Response; 3], f32) {
    let p = ui.painter();
    let Sheet { bg, ink, card, dim, l, r, night } = s;
    let gap = 8.0;
    let (here_r, from_r, save_r, h) = if r - l < 330.0 {
        let mid = (l + r) / 2.0;
        let y2 = by + 48.0 + gap;
        (
            Rect::from_min_max(pos2(l, by), pos2(r, by + 48.0)),
            Rect::from_min_max(pos2(l, y2), pos2(mid - gap / 2.0, y2 + 48.0)),
            Rect::from_min_max(pos2(mid + gap / 2.0, y2), pos2(r, y2 + 48.0)),
            2.0 * 48.0 + gap,
        )
    } else {
        let x1 = l + (r - l - 2.0 * gap) * 0.39;
        let x2 = x1 + gap + (r - l - 2.0 * gap) * 0.34;
        (
            Rect::from_min_max(pos2(l, by), pos2(x1, by + 48.0)),
            Rect::from_min_max(pos2(x1 + gap, by), pos2(x2, by + 48.0)),
            Rect::from_min_max(pos2(x2 + gap, by), pos2(r, by + 48.0)),
            48.0,
        )
    };
    let here = ui.interact(here_r, Id::new("mpinto"), Sense::click());
    let from = ui.interact(from_r, Id::new("mpinfrom"), Sense::click());
    let save = ui.interact(save_r, Id::new("mpinsave"), Sense::click());
    let fill = if night { Color32::from_rgb(6, 22, 38) } else { NAVY };
    p.rect_filled(here_r, CornerRadius::same(24), if here.is_pointer_button_down_on() { NAVY_LIGHT } else { fill });
    let pc = pos2(here_r.left() + 24.0, here_r.center().y);
    p.add(Shape::convex_polygon(vec![pc + vec2(-6.0, -9.0), pc + vec2(9.0, 0.0), pc + vec2(-6.0, 9.0)], YELLOW, Stroke::NONE));
    p.text(pos2(here_r.left() + 40.0, here_r.center().y), Align2::LEFT_CENTER, "Route here", FontId::proportional(16.0), Color32::WHITE);
    let outline = Stroke::new(1.0f32, dim.gamma_multiply(0.5));
    p.rect(from_r, CornerRadius::same(24), if from.is_pointer_button_down_on() { card } else { bg }, outline, StrokeKind::Inside);
    let fc = pos2(from_r.left() + 22.0, from_r.center().y);
    p.circle_stroke(fc, 7.0, Stroke::new(1.8f32, ink));
    p.circle_filled(fc, 3.0, ink);
    p.text(pos2(fc.x + 14.0, fc.y), Align2::LEFT_CENTER, "Start here", FontId::proportional(16.0), ink);
    // Save, or saved (tap again to forget it).
    p.rect(save_r, CornerRadius::same(24), if save.is_pointer_button_down_on() { card } else { bg }, outline, StrokeKind::Inside);
    let sc = pos2(save_r.left() + 22.0, save_r.center().y);
    let gold = Color32::from_rgb(240, 170, 0);
    star(p, sc, 9.0, if saved { gold } else { Color32::TRANSPARENT }, Stroke::new(1.8f32, if saved { gold } else { ink }));
    p.text(pos2(sc.x + 16.0, sc.y), Align2::LEFT_CENTER, if saved { "Saved" } else { "Save" }, FontId::proportional(16.0), ink);
    ([here, from, save], h)
}

/// Under the pin sheet's buttons: set as (or remove) the home port.
/// Returns true when tapped.
fn home_row(ui: &egui::Ui, s: Sheet, y: f32, is_home: bool) -> bool {
    let p = ui.painter();
    let (dim, l, gold) = (s.dim, s.l, Color32::from_rgb(240, 170, 0));
    let hg = p.layout_no_wrap(if is_home { "Remove home port" } else { "Set as home port" }.into(), FontId::proportional(15.0), dim);
    let hr = Rect::from_min_size(pos2(l, y), vec2(hg.size().x + 30.0, 30.0));
    let hc = pos2(hr.left() + 9.0, hr.center().y);
    house(p, hc, 7.0, if is_home { gold } else { Color32::TRANSPARENT }, Stroke::new(1.4f32, if is_home { gold } else { dim }));
    p.galley(pos2(hr.left() + 24.0, hr.center().y - hg.size().y / 2.0), hg, dim);
    ui.interact(hr, Id::new("mpinhome"), Sense::click()).clicked()
}

/// What is charted at the pin, from `y` down, clipped to `height` (the
/// screen is `width` wide).
fn paint_infos(
    ctx: &egui::Context,
    p: &egui::Painter,
    symbols: &mut crate::identify::Symbols,
    infos: &[crate::identify::Info],
    s: Sheet,
    (y, height): (f32, f32),
    width: f32,
) {
    let (l, r) = (s.l, s.r);
    let indent = infos.iter().any(|i| i.icon.is_some());
    let clip = p.with_clip_rect(Rect::from_min_max(pos2(0.0, y - 4.0), pos2(width, y + height - 4.0)));
    let mut iy = y;
    for (k, info) in infos.iter().enumerate() {
        if k > 0 {
            clip.line_segment([pos2(l, iy - 6.0), pos2(r, iy - 6.0)], Stroke::new(1.0f32, s.dim.gamma_multiply(0.3)));
        }
        iy += crate::identify::paint_info(ctx, &clip, symbols, pos2(l, iy), r - l, info, (s.ink, s.dim), s.night, INFO_SIZE, indent) + 12.0;
    }
}

/// The pulled-up pin sheet's name field for saved place `i`, at `y`.
/// Returns the new name when it was changed.
fn name_field(
    ui: &mut egui::Ui,
    tools: &mut Tools,
    s: Sheet,
    y: f32,
    i: usize,
    edit: &mut Option<(usize, String)>,
    typed_return: bool,
) -> Option<String> {
    let p = ui.painter().clone();
    p.text(pos2(s.l, y), Align2::LEFT_CENTER, "Name", FontId::proportional(14.0), s.dim);
    let buf = match edit {
        Some((k, buf)) if *k == i => buf,
        _ => &mut edit.insert((i, tools.saved()[i].name.clone())).1,
    };
    let fr = Rect::from_min_max(pos2(s.l, y + 14.0), pos2(s.r, y + 58.0));
    p.rect_filled(fr, CornerRadius::same(10), s.card);
    let te = egui::TextEdit::singleline(buf)
        .font(FontId::proportional(18.0))
        .text_color(s.ink)
        .frame(false)
        .margin(vec2(12.0, 11.0))
        .desired_width(fr.width());
    let resp = ui.put(fr, te);
    let mut renamed = None;
    if resp.changed() && !buf.trim().is_empty() {
        tools.rename_place(i, buf.trim().to_string());
        renamed = Some(buf.trim().to_string());
    }
    if typed_return && resp.has_focus() {
        resp.surrender_focus();
    }
    renamed
}

/// The pulled-up pin sheet's position, and bearing and distance from the
/// own position.
fn pin_position(p: &egui::Painter, s: Sheet, mut y: f32, (lat, lon): (f64, f64), fix: Option<Fix>) {
    let label = |y: f32, text: &str| {
        p.text(pos2(s.l, y), Align2::LEFT_CENTER, text, FontId::proportional(14.0), s.dim);
    };
    let (la, lo) = gps::dm(lon, lat);
    label(y, "Position");
    p.text(pos2(s.l, y + 24.0), Align2::LEFT_CENTER, format!("{la}  {lo}"), FontId::proportional(18.0), s.ink);
    y += 60.0;
    if let Some(f) = fix {
        let d = gps::distance((f.lon, f.lat), (lon, lat));
        let far = fmt_distance(d, 2);
        label(y, "From you");
        p.text(
            pos2(s.l, y + 24.0),
            Align2::LEFT_CENTER,
            format!("{:03.0}°  ·  {far}", gps::bearing((f.lon, f.lat), (lon, lat)).round() % 360.0),
            FontId::proportional(18.0),
            s.ink,
        );
    }
}

/// The saved list's search field at the sheet's top, with a clear button.
fn search_field(ui: &mut egui::Ui, query: &mut String, s: Sheet, top: f32, focus: bool, field_id: Id) -> egui::Response {
    let p = ui.painter().clone();
    let (ink, card, dim) = (s.ink, s.card, s.dim);
    let fr = Rect::from_min_max(pos2(s.l, top + 22.0), pos2(s.r - 40.0, top + 66.0));
    p.rect_filled(fr, CornerRadius::same(12), card);
    magnifier(&p, pos2(fr.left() + 20.0, fr.center().y), 7.0, Stroke::new(2.0f32, dim));
    let clear_r = Rect::from_center_size(pos2(fr.right() - 20.0, fr.center().y), Vec2::splat(36.0));
    let te = egui::TextEdit::singleline(query)
        .id(field_id)
        .hint_text(egui::RichText::new(if fr.width() < 320.0 { "Places or a position" } else { "Search places or a position" }).color(dim))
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
    if !query.is_empty() {
        p.circle_filled(clear_r.center(), 9.0, dim.gamma_multiply(0.5));
        cross(&p, clear_r.center(), 3.5, Stroke::new(1.6f32, card));
        if ui.interact(clear_r, Id::new("msearchclear"), Sense::click()).clicked() {
            query.clear();
            field.request_focus();
        }
    }
    field
}

/// One row of the saved list: an icon (0 a dot, 1 a star, 2 the home
/// port), the name and what it is, and (distance, bearing) at the right.
fn list_row(p: &egui::Painter, row: Rect, s: Sheet, (name, kind): (&str, &str), icon: u8, (d, brg): (f64, f64)) {
    let (ink, dim) = (s.ink, s.dim);
    let ic = pos2(row.left() + 18.0, row.center().y);
    match icon {
        2 => house(p, ic, 8.0, Color32::from_rgb(240, 170, 0), Stroke::NONE),
        1 => star(p, ic, 8.0, Color32::from_rgb(240, 170, 0), Stroke::NONE),
        _ => {
            p.circle_filled(ic, 5.0, ROUTE);
        }
    }
    let clip = p.with_clip_rect(row.with_max_x(row.right() - 116.0));
    let ng = p.layout_no_wrap(name.to_string(), FontId::proportional(17.0), ink);
    if kind.is_empty() {
        clip.galley(pos2(row.left() + 38.0, row.center().y - ng.size().y / 2.0), ng, ink);
    } else {
        clip.galley(pos2(row.left() + 38.0, row.center().y - 2.0 - ng.size().y), ng, ink);
        clip.text(pos2(row.left() + 38.0, row.center().y + 10.0), Align2::LEFT_CENTER, kind, FontId::proportional(13.0), dim);
    }
    let dist = fmt_distance(d, 1);
    p.text(pos2(row.right() - 28.0, row.center().y - 9.0), Align2::RIGHT_CENTER, dist, FontId::proportional(15.0), ink);
    // Opens the place's page.
    let c = pos2(row.right() - 10.0, row.center().y);
    p.add(Shape::line(vec![c + vec2(-3.0, -6.0), c + vec2(3.0, 0.0), c + vec2(-3.0, 6.0)], Stroke::new(1.8f32, dim)));
    p.text(
        pos2(row.right() - 28.0, row.center().y + 10.0),
        Align2::RIGHT_CENTER,
        format!("{:03.0}°", brg.round() % 360.0),
        FontId::proportional(13.0),
        dim,
    );
    p.line_segment([pos2(row.left() + 38.0, row.bottom()), pos2(row.right(), row.bottom())], Stroke::new(0.5f32, dim.gamma_multiply(0.4)));
}

fn magnifier(p: &egui::Painter, c: Pos2, r: f32, s: Stroke) {
    p.circle_stroke(c, r, s);
    let d = Vec2::splat(std::f32::consts::FRAC_1_SQRT_2);
    p.line_segment([c + d * r, c + d * (r * 1.9)], Stroke::new(s.width * 1.2, s.color));
}

/// The home port as a start.
fn home_marker(v: &View, b: &Bookmark) -> Marker {
    Marker { name: format!("Home ({})", b.name), world: crate::lonlat_to_world(v.scene, b.lon, b.lat) }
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
    for t in z.tris.as_chunks::<3>().0 {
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

/// Screen position of a point given in degrees.
fn screen(v: &View, lon: f64, lat: f64) -> Pos2 {
    v.project(crate::lonlat_to_world(v.scene, lon, lat))
}

/// Points per metre on screen at a position.
fn px_per_m(v: &View, lon: f64, lat: f64) -> f32 {
    let (lo2, la2) = gps::offset(lon, lat, 90.0, 1000.0);
    (screen(v, lo2, la2) - screen(v, lon, lat)).length() / 1000.0
}

fn metres_text(m: f64) -> String {
    if m >= 1000.0 { format!("{} km", m / 1000.0) } else { format!("{m:.0} m") }
}

/// A speed or course reading, drawn in a slot as wide as its widest value so
/// neither it nor what sits beside it moves as the digits change. A missing
/// value is a dash per digit, and a course's leading zeros are muted.
struct Reading {
    /// Leading zeros, drawn muted.
    muted: String,
    /// The rest of the value.
    bright: String,
    /// The widest value, which sets the slot.
    widest: &'static str,
}

impl Reading {
    /// Speed over ground in knots.
    fn sog(fix: Option<Fix>) -> Reading {
        let bright = fix.and_then(|f| f.speed).map_or("-.-".into(), |s| format!("{:.1}", units::ms_to_kn(s)));
        Reading { muted: String::new(), bright, widest: "00.0" }
    }

    /// Course over ground in three digits, its leading zeros muted.
    fn cog(fix: Option<Fix>) -> Reading {
        let Some(c) = fix.and_then(|f| f.course) else {
            return Reading { muted: String::new(), bright: "---°".into(), widest: "000°" };
        };
        let deg = format!("{:03}", (c.round() as i64).rem_euclid(360));
        // At least the last digit stays bright.
        let n = 2 - deg[..2].trim_start_matches('0').len();
        Reading { muted: deg[..n].into(), bright: format!("{}°", &deg[n..]), widest: "000°" }
    }

    /// Draws the reading with its slot placed at `at` by `align`, the value
    /// right-aligned in the slot, and returns the slot with room for the
    /// outline, lost or not, so what sits beside it doesn't move. With the
    /// position `lost` the value is greyed and outlined, so it doesn't read
    /// as current.
    fn paint(&self, p: &egui::Painter, at: Pos2, align: Align2, size: f32, lost: bool) -> Rect {
        let font = FontId::proportional(size);
        let (ink, hint) = if lost { (STALE_INK, STALE_HINT) } else { (Color32::WHITE, HINT) };
        let mut job = egui::text::LayoutJob::default();
        for (s, c) in [(&self.muted, hint), (&self.bright, ink)] {
            job.append(s, 0.0, egui::TextFormat::simple(font.clone(), c));
        }
        let g = p.fonts(|f| f.layout_job(job));
        let slot = align.anchor_size(at, vec2(self.slot_w(p, size), g.size().y));
        let outline = slot.expand2(vec2(size * 0.15, 0.0));
        if lost {
            p.rect_stroke(outline, CornerRadius::same(4), Stroke::new(1.0f32, STALE_HINT), StrokeKind::Inside);
        }
        p.galley(pos2(slot.right() - g.size().x, slot.top()), g, ink);
        outline
    }

    /// The slot's width at this font size.
    fn slot_w(&self, p: &egui::Painter, size: f32) -> f32 {
        p.layout_no_wrap(self.widest.into(), FontId::proportional(size), Color32::WHITE).size().x
    }

    /// Draws the reading with `unit` small and raised beside it, the two
    /// centred together on `at`.
    fn paint_with_unit(&self, p: &egui::Painter, at: Pos2, size: f32, unit: &str, lost: bool) {
        let font = FontId::proportional(size * 0.48);
        let gap = size * 0.15 + 5.0;
        let unit_w = p.layout_no_wrap(unit.into(), font.clone(), LABEL).size().x;
        let x0 = at.x - (self.slot_w(p, size) + gap + unit_w) / 2.0;
        let r = self.paint(p, pos2(x0, at.y), Align2::LEFT_CENTER, size, lost);
        p.text(pos2(r.right() + 5.0, r.top() + size * 0.77), Align2::LEFT_BOTTOM, unit, font, LABEL);
    }
}

/// The ship, its accuracy circle, and the course line ahead marked at
/// round distances and at a round number of minutes. With the position lost
/// it is grey, without a course line: where it was, not where it is.
fn own_ship(p: &egui::Painter, v: &View, f: Fix, ink: Color32, lost: bool) {
    let at = screen(v, f.lon, f.lat);
    let k = px_per_m(v, f.lon, f.lat);
    let acc = f.accuracy as f32 * k;
    let own = if lost { PASSED } else { OWN };
    if acc > 12.0 {
        p.circle(at, acc, own.gamma_multiply(0.10), Stroke::new(1.0f32, own.gamma_multiply(0.5)));
    }
    let Some(course) = f.course else {
        p.circle(at, 8.0, own, Stroke::new(2.0f32, Color32::WHITE));
        return;
    };
    let a = v.screen_angle(course);
    let dir = vec2(a.sin(), -a.cos());
    let side = vec2(-dir.y, dir.x);
    let rot = |x: f32, y: f32| at + side * x + dir * -y;
    let hull = vec![rot(0.0, -16.0), rot(7.0, -4.0), rot(6.5, 11.0), rot(-6.5, 11.0), rot(-7.0, -4.0)];
    // Lost, or too slow for the course to mean much: just the hull,
    // pointing the last way it went.
    if lost || f.speed.is_some_and(|s| s < SLOW_MS) {
        p.add(Shape::convex_polygon(hull, if lost { PASSED } else { NAVY }, Stroke::new(1.8f32, Color32::WHITE)));
        p.circle_filled(at, 2.2, Color32::WHITE);
        return;
    }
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
    let Some(m) = units::round_steps(5.0, 100_000.0).find(|&m| m * k >= 70.0) else {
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

/// The navigation arrow; filled while following, with a padlock while
/// the chart is locked.
fn locate(p: &egui::Painter, r: Rect, state: Locate) {
    let c = r.center() + vec2(-1.0, 1.0);
    let (tip, a, notch, b) = (c + vec2(10.0, -10.0), c + vec2(-10.0, -1.0), c + vec2(-1.0, 1.0), c + vec2(1.0, 10.0));
    if state.following() {
        p.add(Shape::convex_polygon(vec![tip, a, notch], Color32::WHITE, Stroke::NONE));
        p.add(Shape::convex_polygon(vec![tip, notch, b], Color32::WHITE, Stroke::NONE));
    }
    p.add(Shape::closed_line(vec![tip, a, notch, b], Stroke::new(1.8f32, Color32::WHITE)));
    if state.chart_locked() {
        // A yellow padlock in the lower right corner.
        let o = r.right_bottom() + vec2(-11.0, -11.0);
        p.circle_filled(o, 9.5, NAVY);
        let body = Rect::from_center_size(o + vec2(0.0, 2.0), vec2(11.0, 8.0));
        p.circle_stroke(o + vec2(0.0, -2.0), 3.3, Stroke::new(1.8f32, YELLOW));
        p.rect_filled(body, CornerRadius::same(2), YELLOW);
        p.circle_filled(body.center(), 1.3, NAVY);
    }
}

/// A short label (`text`, shown at `t0`) with its right end at `at`,
/// fading out after `HINT_S`; false once it is over (or there is none).
fn hint_label(ctx: &egui::Context, id: &str, at: Pos2, hint: Option<(&'static str, f64)>, now: f64) -> bool {
    let Some((text, t0)) = hint else { return false };
    let age = now - t0;
    if age > HINT_S {
        return false;
    }
    let fade = ((HINT_S - age) / 0.3).min(1.0) as f32;
    egui::Area::new(Id::new(id)).fixed_pos(at).pivot(Align2::RIGHT_CENTER).order(Order::Foreground).interactable(false).show(ctx, |ui| {
        ui.multiply_opacity(fade);
        egui::Frame::new().fill(NAVY).corner_radius(14).inner_margin(egui::Margin::symmetric(12, 6)).show(ui, |ui| {
            // One line, never wrapped: the area's width isn't known on its first frame.
            ui.add(egui::Label::new(egui::RichText::new(text).color(Color32::WHITE).size(14.0).strong()).extend());
        });
    });
    true
}

#[cfg(test)]
mod passing_tests {
    use super::*;

    // East along y = 0 to a waypoint at (100, 0), then a sharp turn back
    // to the south-west (135°), world units with y down.
    const PATH: [[f64; 2]; 3] = [[0.0, 0.0], [100.0, 0.0], [20.0, 60.0]];

    #[test]
    fn wide_pass_at_a_sharp_turn_counts_as_passed() {
        // Still short of the waypoint, well off to the north.
        assert!(!passed(&PATH, 1, [70.0, -40.0]));
        // Overshot past it, 20 south of the line: both legs are equally
        // near (the waypoint itself), which used to keep the old one.
        let p = [130.0, 20.0];
        assert!(passed(&PATH, 1, p));
        assert_eq!(progress(&PATH, p, 1000.0, 0).unwrap().seg, 0);
        // Measured from the passed waypoint, it looks ahead, not back.
        assert_eq!(progress(&PATH, p, 1000.0, 1).unwrap().seg, 1);
        // North-east of it, outside the turn, the way onto the next leg
        // does lead back past the waypoint: not passed yet.
        assert!(!passed(&PATH, 1, [130.0, -40.0]));
    }

    #[test]
    fn start_is_never_past_the_first_turn() {
        let start = PATH[0];
        assert!(!passed(&PATH, 1, start));
        // A full U-turn falls back to the line square to the leg.
        let back = [[0.0, 0.0], [100.0, 0.0], [0.0, 0.0]];
        assert!(!passed(&back, 1, [90.0, 5.0]));
        assert!(passed(&back, 1, [110.0, 5.0]));
    }

    #[test]
    fn far_from_the_start_picks_up_at_the_nearest_leg() {
        // A route planned from elsewhere: the boat is beside its third leg,
        // so navigation goes on from there (the waypoints before it count
        // as reached), not back to the start.
        let path = [[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [200.0, 100.0]];
        let pr = progress(&path, [150.0, 110.0], 300.0, 0).unwrap();
        assert_eq!(pr.seg, 2);
        assert!((pr.remaining_m - 50.0).abs() < 1e-9);
        assert!((pr.off_m - 10.0).abs() < 1e-9);
    }

    #[test]
    fn last_waypoint_is_passed_square_to_the_last_leg() {
        let two = [[0.0, 0.0], [100.0, 0.0]];
        assert!(!passed(&two, 1, [99.0, 30.0]));
        assert!(passed(&two, 1, [101.0, 30.0]));
    }
}

#[cfg(test)]
mod locate_tests {
    use super::Locate::{self, *};

    #[test]
    fn taps_follow_but_never_lock_or_unlock() {
        assert_eq!(Free.tap(), (Follow, None));
        assert_eq!(Follow.tap(), (Follow, Some("Hold to lock")));
        assert_eq!(Locked.tap(), (Locked, Some("Hold to unlock")));
    }

    #[test]
    fn hold_locks_and_unlocks() {
        assert_eq!(Follow.hold(true), (Locked, true, None));
        assert_eq!(Locked.hold(true), (Follow, true, None));
        assert_eq!(Locked.hold(false), (Follow, true, None), "unlocking needs no position");
    }

    #[test]
    fn no_lock_without_a_position_or_while_free() {
        assert_eq!(Follow.hold(false), (Follow, false, Some("No GPS position")));
        assert_eq!(Free.hold(true), (Free, false, Some("Tap to follow first")));
    }

    #[test]
    fn only_locked_blocks_the_chart_and_it_still_follows() {
        let blocks: Vec<bool> = [Free, Follow, Locked].iter().map(|s: &Locate| s.chart_locked()).collect();
        assert_eq!(blocks, [false, false, true]);
        assert!(Locked.following() && Follow.following() && !Free.following());
    }

    #[test]
    fn locked_chart_ignores_taps_long_presses_and_panning() {
        let mut m = super::Mobile::new();
        m.locate = Locked;
        m.long_press([1.0, 2.0]);
        m.tap([10.0, 20.0]);
        m.unfollow();
        assert!(m.pin.is_none() && m.tap.is_none() && m.locked());
        m.locate = Follow;
        m.unfollow();
        assert_eq!(m.locate, Free);
    }
}

#[cfg(test)]
mod fly_tests {
    use super::Fly;

    #[test]
    fn a_fly_starts_and_lands_where_asked_and_zooms_out_between() {
        let f = Fly::new([0.0, 0.0], 12.0, [1000.0, 500.0], 100.0, 50.0, 0.0);
        let (p, w) = f.at(0.0);
        assert!(p[0].abs() < 1e-6 && p[1].abs() < 1e-6 && (w - 100.0).abs() < 1e-6);
        let (p, w) = f.at(1.0);
        assert!((p[0] - 1000.0).abs() < 1e-3 && (p[1] - 500.0).abs() < 1e-3 && (w - 50.0).abs() < 1e-3, "{p:?} {w}");
        // Far apart: it pulls out well past either end's view.
        assert!(f.at(0.5).1 > 300.0);
        assert!((0.8..=4.0).contains(&f.secs));
    }

    #[test]
    fn a_fly_in_place_only_zooms() {
        let f = Fly::new([5.0, 5.0], 10.0, [5.0, 5.0], 80.0, 20.0, 0.0);
        let (p, w) = f.at(0.5);
        assert_eq!(p, [5.0, 5.0]);
        assert!((w - 40.0).abs() < 1e-6);
    }
}
