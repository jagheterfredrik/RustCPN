//! Maps-app style touch gestures on the chart, as a small state machine
//! fed with finger down / move / up events and their times (seconds). It
//! tells the chart what to do; panning, pinching and twisting stay with the
//! caller (`Action::Pass`).
//!
//! - A tap (a finger down and up within `LONG_PRESS` without moving): held
//!   back `DOUBLE_TAP` in case a second one follows, then `SingleTap`.
//! - Two taps within `DOUBLE_TAP` and `NEAR` of each other: `DoubleTap`
//!   (zoom in), about the first.
//! - A tap, then a second touch that moves instead of lifting: `DragZoom`
//!   while it moves (down zooms in, up out, a level per `DRAG_LEVEL` px).
//! - Two fingers down and up within `TWO_TAP` without moving: `TwoFingerTap`
//!   (zoom out), about their midpoint.
//! - A finger held still for `LONG_PRESS`: `LongPress`. A second touch of a
//!   tap-drag never becomes one.
//!
//! Locked (the phone's touch lock), nothing is recognised.

/// The most time from a tap's lift to the next touch for a double tap, and
/// so how long a single tap waits.
pub const DOUBLE_TAP: f64 = 0.25;
/// The most distance (logical px) between the two taps of a double tap.
pub const NEAR: f64 = 30.0;
/// How far (logical px) a finger may move and still tap or press.
pub const SLOP: f64 = 10.0;
/// How long a finger must rest to count as a long press (UIKit uses 0.5 s).
pub const LONG_PRESS: f64 = 0.45;
/// The most time from the first finger down to the last up for a two-finger tap.
pub const TWO_TAP: f64 = 0.3;
/// How far (logical px) each finger of a two-finger tap may move.
pub const TWO_SLOP: f64 = 20.0;
/// Logical px of tap-drag for one zoom level.
pub const DRAG_LEVEL: f64 = 150.0;

/// What the chart should do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    /// Pan / pinch / twist with the fingers as usual.
    Pass,
    /// Leave the chart be (a second touch that may still lift for a double tap).
    Hold,
    SingleTap([f64; 2]),
    /// Zoom in a level about the point.
    DoubleTap([f64; 2]),
    /// Zoom by `factor` about `anchor` (tap-drag).
    DragZoom {
        factor: f64,
        anchor: [f64; 2],
    },
    /// Zoom out a level about the point.
    TwoFingerTap([f64; 2]),
    LongPress([f64; 2]),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Idle,
    /// One finger down: `second` if it came soon after a tap near it.
    One {
        id: u64,
        t0: f64,
        at: [f64; 2],
        moved: bool,
        second: bool,
        anchor: [f64; 2],
    },
    /// The second touch of a tap-drag, zooming.
    DragZoom {
        id: u64,
        anchor: [f64; 2],
        y: f64,
    },
    /// Two fingers that may yet be a two-finger tap; `up` lifted so far.
    Two {
        t0: f64,
        f: [(u64, [f64; 2]); 2],
        up: [bool; 2],
        moved: bool,
    },
    /// Panning, pinching or after a long press: no gesture until every
    /// finger is up.
    Busy,
}

#[derive(Debug, Clone)]
pub struct Recognizer {
    state: State,
    /// A tap waiting to see if a second follows: lift time and where.
    tap: Option<(f64, [f64; 2])>,
    /// Fingers down (that this recogniser knows of).
    down: Vec<u64>,
    locked: bool,
}

impl Default for Recognizer {
    fn default() -> Self {
        Self { state: State::Idle, tap: None, down: Vec::new(), locked: false }
    }
}

fn dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

impl Recognizer {
    /// Locks or unlocks: locked, everything under way is dropped and no
    /// gesture is recognised.
    pub fn set_locked(&mut self, on: bool) {
        if on && !self.locked {
            *self = Self::default();
        }
        self.locked = on;
    }

    /// A finger zooming the chart (no pan, glide or unfollow from it).
    #[cfg(test)]
    fn zooming(&self) -> bool {
        matches!(self.state, State::DragZoom { .. })
    }

    /// When `poll` next has something to do (a tap to deliver, a press).
    pub fn deadline(&self) -> Option<f64> {
        let press = match self.state {
            State::One { t0, moved: false, second: false, .. } => Some(t0 + LONG_PRESS),
            _ => None,
        };
        let tap = self.tap.map(|(t, _)| t + DOUBLE_TAP);
        match (press, tap) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Time passes: a waiting tap that saw no second is a single tap; a
    /// finger held still long enough is a long press.
    pub fn poll(&mut self, t: f64) -> Option<Action> {
        if self.locked {
            return None;
        }
        if let Some((_, at)) = self.tap.filter(|(t0, _)| t - t0 >= DOUBLE_TAP) {
            self.tap = None;
            return Some(Action::SingleTap(at));
        }
        if let State::One { t0, at, moved: false, second: false, .. } = self.state
            && t - t0 >= LONG_PRESS
        {
            self.state = State::Busy;
            return Some(Action::LongPress(at));
        }
        None
    }

    /// Finger `id` went down at `p`. Returns a waiting tap that this touch
    /// shows to be single (too far from it, or too late).
    pub fn down(&mut self, id: u64, p: [f64; 2], t: f64) -> Option<Action> {
        if self.locked || self.down.contains(&id) {
            return None;
        }
        self.down.push(id);
        let mut out = None;
        self.state = match self.state {
            State::Idle => {
                let near = self.tap.take().and_then(|(t0, at)| {
                    if t - t0 <= DOUBLE_TAP && dist(at, p) <= NEAR {
                        Some(at)
                    } else {
                        out = Some(Action::SingleTap(at));
                        None
                    }
                });
                State::One { id, t0: t, at: p, moved: false, second: near.is_some(), anchor: near.unwrap_or(p) }
            }
            State::One { id: a, t0, at, moved: false, second: false, .. } if t - t0 <= TWO_TAP => {
                State::Two { t0, f: [(a, at), (id, p)], up: [false; 2], moved: false }
            }
            _ => State::Busy,
        };
        out
    }

    /// Finger `id` moved to `p`.
    pub fn moved(&mut self, id: u64, p: [f64; 2], _t: f64) -> Action {
        if self.locked || !self.down.contains(&id) {
            return Action::Hold;
        }
        match &mut self.state {
            State::One { id: a, at, moved, second, anchor, .. } if *a == id => {
                if dist(*at, p) <= SLOP && !*moved {
                    // A second touch may still lift for a double tap.
                    return if *second { Action::Hold } else { Action::Pass };
                }
                if *second {
                    let (anchor, y0) = (*anchor, at[1]);
                    self.state = State::DragZoom { id, anchor, y: p[1] };
                    return Action::DragZoom { factor: zoom_factor(p[1] - y0), anchor };
                }
                *moved = true;
                self.state = State::Busy;
                Action::Pass
            }
            State::DragZoom { id: a, anchor, y } if *a == id => {
                let factor = zoom_factor(p[1] - *y);
                *y = p[1];
                Action::DragZoom { factor, anchor: *anchor }
            }
            State::Two { f, moved, .. } => {
                if f.iter().any(|&(i, at)| i == id && dist(at, p) > TWO_SLOP) {
                    *moved = true;
                    self.state = State::Busy;
                }
                Action::Pass
            }
            // After a long press (the phone layout takes the finger off the
            // chart; elsewhere it pans on) and while panning or pinching.
            _ => Action::Pass,
        }
    }

    /// Finger `id` lifted (`cancelled`: the system took it away).
    pub fn up(&mut self, id: u64, t: f64, cancelled: bool) -> Option<Action> {
        if self.locked || !self.down.contains(&id) {
            return None;
        }
        self.down.retain(|&i| i != id);
        if cancelled {
            self.state = if self.down.is_empty() { State::Idle } else { State::Busy };
            return None;
        }
        let mut out = None;
        self.state = match self.state {
            State::One { t0, at, moved: false, second, anchor, .. } => {
                if second {
                    // A slow second touch is neither a double tap nor a press.
                    if t - t0 < LONG_PRESS {
                        out = Some(Action::DoubleTap(anchor));
                    }
                } else if t - t0 < LONG_PRESS {
                    self.tap = Some((t, at));
                } else {
                    out = Some(Action::LongPress(at));
                }
                State::Idle
            }
            State::Two { t0, f, mut up, moved: false } => {
                if let Some(k) = f.iter().position(|&(i, _)| i == id) {
                    up[k] = true;
                }
                if t - t0 > TWO_TAP {
                    State::Busy
                } else if up == [true; 2] {
                    let (a, b) = (f[0].1, f[1].1);
                    out = Some(Action::TwoFingerTap([(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]));
                    State::Idle
                } else {
                    State::Two { t0, f, up, moved: false }
                }
            }
            s => s,
        };
        if self.down.is_empty() {
            self.state = State::Idle;
        }
        out
    }
}

/// The zoom factor for a tap-drag of `dy` logical px (down is positive and
/// zooms in).
pub fn zoom_factor(dy: f64) -> f64 {
    2f64.powf(dy / DRAG_LEVEL)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tap(r: &mut Recognizer, id: u64, p: [f64; 2], t: f64) -> (Option<Action>, Option<Action>) {
        (r.down(id, p, t), r.up(id, t + 0.08, false))
    }

    #[test]
    fn single_tap_waits_for_the_double_tap_window() {
        let mut r = Recognizer::default();
        assert_eq!(tap(&mut r, 1, [100.0, 100.0], 0.0), (None, None));
        assert_eq!(r.poll(0.2), None, "still in the double-tap window");
        assert_eq!(r.deadline(), Some(0.08 + DOUBLE_TAP));
        assert_eq!(r.poll(0.08 + DOUBLE_TAP), Some(Action::SingleTap([100.0, 100.0])));
        assert_eq!(r.poll(1.0), None, "delivered once");
    }

    #[test]
    fn two_quick_near_taps_are_a_double_tap_not_two_single_taps() {
        let mut r = Recognizer::default();
        tap(&mut r, 1, [100.0, 100.0], 0.0);
        assert_eq!(tap(&mut r, 2, [115.0, 110.0], 0.2), (None, Some(Action::DoubleTap([100.0, 100.0]))));
        assert_eq!(r.poll(2.0), None, "the first tap never lands");
    }

    #[test]
    fn far_or_late_second_tap_makes_two_single_taps() {
        let mut r = Recognizer::default();
        tap(&mut r, 1, [100.0, 100.0], 0.0);
        // Far: the first is delivered at once, the second waits.
        assert_eq!(tap(&mut r, 2, [100.0 + NEAR + 5.0, 100.0], 0.15).0, Some(Action::SingleTap([100.0, 100.0])));
        assert_eq!(r.poll(1.0), Some(Action::SingleTap([135.0, 100.0])));
        // Late (the poll hadn't run yet): also two.
        tap(&mut r, 3, [10.0, 10.0], 2.0);
        assert_eq!(tap(&mut r, 4, [10.0, 10.0], 2.08 + DOUBLE_TAP + 0.01).0, Some(Action::SingleTap([10.0, 10.0])));
    }

    #[test]
    fn tap_drag_zooms_down_in_up_out_a_level_per_150_px() {
        let mut r = Recognizer::default();
        tap(&mut r, 1, [200.0, 300.0], 0.0);
        assert_eq!(r.down(2, [205.0, 300.0], 0.15), None);
        assert_eq!(r.moved(2, [205.0, 305.0], 0.17), Action::Hold, "within the slop it may still be a double tap");
        let Action::DragZoom { factor, anchor } = r.moved(2, [205.0, 375.0], 0.2) else { panic!("not zooming") };
        assert_eq!(anchor, [200.0, 300.0], "about the first tap");
        assert!((factor - 2f64.powf(0.5)).abs() < 1e-9, "75 px down: half a level in, got {factor}");
        assert!(r.zooming());
        let Action::DragZoom { factor, .. } = r.moved(2, [205.0, 225.0], 0.3) else { panic!() };
        assert!((factor - 0.5).abs() < 1e-9, "150 px up: a level out, got {factor}");
        assert_eq!(r.up(2, 0.5, false), None, "no tap, no double tap at the end");
        assert!(!r.zooming());
        assert_eq!(r.poll(5.0), None);
    }

    #[test]
    fn plain_drag_pans_and_long_press_never_becomes_drag_zoom() {
        let mut r = Recognizer::default();
        r.down(1, [50.0, 50.0], 0.0);
        assert_eq!(r.moved(1, [50.0, 120.0], 0.1), Action::Pass, "no tap before it: a pan");
        assert_eq!(r.up(1, 0.2, false), None);
        assert_eq!(r.poll(1.0), None, "a pan is no tap");

        r.down(2, [50.0, 50.0], 2.0);
        assert_eq!(r.poll(2.2), None);
        assert_eq!(r.deadline(), Some(2.0 + LONG_PRESS));
        assert_eq!(r.poll(2.0 + LONG_PRESS), Some(Action::LongPress([50.0, 50.0])));
        assert!(!matches!(r.moved(2, [50.0, 200.0], 2.6), Action::DragZoom { .. }));
        assert_eq!(r.up(2, 2.7, false), None);
        // A quick touch right after a long press is a plain touch.
        r.down(3, [50.0, 52.0], 2.8);
        assert_eq!(r.moved(3, [50.0, 150.0], 2.9), Action::Pass);
    }

    #[test]
    fn second_touch_of_a_tap_drag_is_never_a_long_press() {
        let mut r = Recognizer::default();
        tap(&mut r, 1, [10.0, 10.0], 0.0);
        r.down(2, [10.0, 10.0], 0.1);
        assert_eq!(r.poll(1.0), None);
        assert_eq!(r.up(2, 1.1, false), None, "held too long for a double tap");
    }

    #[test]
    fn two_finger_tap_versus_pinch() {
        let mut r = Recognizer::default();
        r.down(1, [100.0, 100.0], 0.0);
        r.down(2, [200.0, 100.0], 0.05);
        assert_eq!(r.moved(1, [103.0, 100.0], 0.1), Action::Pass);
        assert_eq!(r.up(1, 0.15, false), None);
        assert_eq!(r.up(2, 0.2, false), Some(Action::TwoFingerTap([150.0, 100.0])));
        assert_eq!(r.poll(1.0), None, "no single tap from it");

        // A pinch: the fingers move apart.
        r.down(1, [100.0, 100.0], 2.0);
        r.down(2, [200.0, 100.0], 2.05);
        r.moved(2, [260.0, 100.0], 2.1);
        r.up(1, 2.15, false);
        assert_eq!(r.up(2, 2.2, false), None);
        // Too slow.
        r.down(1, [100.0, 100.0], 3.0);
        r.down(2, [200.0, 100.0], 3.05);
        r.up(1, 3.2, false);
        assert_eq!(r.up(2, 3.0 + TWO_TAP + 0.05, false), None);
        assert_eq!(r.poll(9.0), None);
    }

    #[test]
    fn locked_recognises_nothing() {
        let mut r = Recognizer::default();
        tap(&mut r, 1, [10.0, 10.0], 0.0);
        r.set_locked(true);
        assert_eq!(r.poll(1.0), None, "the waiting tap is dropped");
        assert_eq!(tap(&mut r, 2, [10.0, 10.0], 2.0), (None, None));
        assert_eq!(tap(&mut r, 3, [10.0, 10.0], 2.1), (None, None));
        r.down(4, [10.0, 10.0], 3.0);
        assert_eq!(r.moved(4, [10.0, 100.0], 3.1), Action::Hold);
        assert_eq!(r.poll(5.0), None, "no long press");
        r.set_locked(false);
        r.down(5, [10.0, 10.0], 6.0);
        assert_eq!(r.up(5, 6.05, false), None);
        assert_eq!(r.poll(7.0), Some(Action::SingleTap([10.0, 10.0])));
    }

    #[test]
    fn cancelled_touch_is_no_tap() {
        let mut r = Recognizer::default();
        r.down(1, [10.0, 10.0], 0.0);
        assert_eq!(r.up(1, 0.05, true), None);
        assert_eq!(r.poll(1.0), None);
    }
}
