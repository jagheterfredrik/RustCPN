//! Chart orientation: north up, course up, or leg up (course up while
//! following a route). The rotation changes calmly so the chart never swims:
//! leg up turns once per waypoint passed, in one eased turn of about a
//! second; course up follows the course over ground averaged over ~15 s,
//! only once it is more than ~15° from the chart's, at most ~10°/s, and not
//! at all below a knot. Nothing turns while a finger is on the chart.
//!
//! The mode only acts while the chart follows the ship: browsing away, the
//! chart holds its rotation, and two fingers may turn it by hand (see
//! `Twist`); following again turns back to the mode in one eased turn.

/// The orientation the user picked.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Mode {
    #[default]
    North,
    /// Course up; leg up while navigating a route.
    Course,
}

impl Mode {
    pub fn key(self) -> &'static str {
        match self {
            Mode::North => "north",
            Mode::Course => "course",
        }
    }
    pub fn parse(s: &str) -> Option<Mode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "north" | "north-up" | "n" => Some(Mode::North),
            "course" | "course-up" | "leg" | "leg-up" | "c" => Some(Mode::Course),
            _ => None,
        }
    }
}

/// Course over ground is averaged over this long (s).
pub const AVG_S: f64 = 15.0;
/// Course up turns only once the averaged course is this far off (°).
pub const DEAD_BAND: f64 = 15.0;
/// Fastest course-up turn (°/s), and how quickly it gets up to speed and
/// slows down again (°/s²).
pub const MAX_RATE: f64 = 10.0;
pub const ACCEL: f64 = 10.0;
/// A leg-up turn (and turning back to the mode on following again) takes
/// this long (s).
pub const QUICK_S: f64 = 1.0;
/// The compass's turn to north takes this long (s).
pub const TO_NORTH_S: f64 = 0.35;
/// Below this speed (m/s, 1 kn) the course is not believed.
pub const MIN_SPEED: f64 = crate::units::kn_to_ms(1.0);
/// A twist turns the chart only once it adds up to this much (°), so a
/// pinch doesn't turn it by accident.
pub const TWIST_START: f64 = 15.0;
/// While twisting, the chart sticks at north within this many degrees of it.
pub const DETENT_DEG: f64 = 3.0;
/// Let go this close to north (°), the chart eases onto north in `SNAP_S` s.
pub const SNAP_DEG: f64 = 5.0;
pub const SNAP_S: f64 = 0.15;
/// The chart counts as north up this close to north (°).
pub const AT_NORTH: f64 = 0.5;

/// `b - a` the short way round, in -180..180.
pub fn diff(a: f64, b: f64) -> f64 {
    (b - a + 540.0).rem_euclid(360.0) - 180.0
}

/// Ease in and out (smoothstep).
fn ease(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The leg from `a` to `b` (world units, y down) as a bearing (°).
pub fn bearing(a: [f64; 2], b: [f64; 2]) -> f64 {
    (b[0] - a[0]).atan2(a[1] - b[1]).to_degrees().rem_euclid(360.0)
}

/// One step of a rate-limited turn towards `d` degrees away at rate `w`
/// (°/s) over `dt` s: speeds up and slows down at `ACCEL`, never faster
/// than `MAX_RATE`, so it stops on the target. Returns (moved, new rate).
pub fn chase(d: f64, w: f64, dt: f64) -> (f64, f64) {
    let want = d.signum() * MAX_RATE.min((2.0 * ACCEL * d.abs()).sqrt());
    let w = w + (want - w).clamp(-ACCEL * dt, ACCEL * dt);
    let step = w * dt;
    // Don't overshoot.
    if step.abs() >= d.abs() { (d, 0.0) } else { (step, w) }
}

#[derive(Clone, Copy, Debug)]
struct Turn {
    from: f64,
    by: f64,
    t0: f64,
    secs: f64,
    /// Asked for by the user (to north): runs also while not following.
    user: bool,
}

/// What the rotation follows this frame.
#[derive(Clone, Copy, Default)]
pub struct Input {
    pub mode: Mode,
    /// Course (°) and speed (m/s) over ground, and the fix's time (s).
    pub course: Option<f64>,
    pub speed: Option<f64>,
    pub fix_time: f64,
    /// Bearing of the route leg being sailed, while navigating one.
    pub leg: Option<f64>,
    /// A finger (or the mouse) is moving the chart.
    pub busy: bool,
    /// The chart follows the ship; otherwise the rotation holds.
    pub follow: bool,
}

/// Turns the chart: `shown` is the bearing at the top of the screen (°).
#[derive(Default)]
pub struct Rotator {
    pub shown: f64,
    /// Where the turn under way (or the last) heads.
    target: f64,
    /// An eased turn of fixed length (leg up, a switch of mode).
    turn: Option<Turn>,
    /// Course up following the averaged course, and its rate (°/s).
    chasing: bool,
    rate: f64,
    /// Courses at speed over the last `AVG_S`: (fix time, unit vector east, north).
    window: std::collections::VecDeque<(f64, [f64; 2])>,
    last_fix: Option<f64>,
    /// Mode and leg last frame; a new mode still to be turned to.
    mode: Mode,
    leg: Option<f64>,
    fresh: bool,
    /// Not following last frame (following again turns back to the mode).
    away: bool,
    last_t: Option<f64>,
    /// The fingers' angle during a twist (the shown one sticks at north).
    hand: Option<f64>,
    /// Jump straight to the target (headless screenshots).
    pub snap: bool,
}

impl Rotator {
    /// A turn is under way (wants frames).
    pub fn turning(&self) -> bool {
        self.turn.is_some() || self.chasing
    }

    /// The course over ground averaged over the last `AVG_S` at speed (°).
    pub fn avg_course(&self) -> Option<f64> {
        let (e, n) = self.window.iter().fold((0.0, 0.0), |(e, n), (_, u)| (e + u[0], n + u[1]));
        (e != 0.0 || n != 0.0).then(|| e.atan2(n).to_degrees().rem_euclid(360.0))
    }

    fn start(&mut self, to: f64, secs: f64, now: f64, user: bool) {
        let by = diff(self.shown, to);
        self.target = to.rem_euclid(360.0);
        self.chasing = false;
        self.rate = 0.0;
        self.fresh = false;
        self.turn = (by.abs() > 0.05).then_some(Turn { from: self.shown, by, t0: now, secs, user });
    }

    /// Turns the chart by hand by `d`° (a twist), stopping any turn. The
    /// fingers' angle is kept apart from the one shown, which sticks at north
    /// within `DETENT_DEG` of it.
    pub fn turn_by(&mut self, d: f64) {
        self.turn = None;
        self.chasing = false;
        self.rate = 0.0;
        let raw = (self.hand.unwrap_or(self.shown) + d).rem_euclid(360.0);
        self.hand = Some(raw);
        self.shown = if diff(raw, 0.0).abs() < DETENT_DEG { 0.0 } else { raw };
        self.target = self.shown;
    }

    /// Back to north in one quick eased turn of `TO_NORTH_S` (the compass,
    /// which also picks north up: that is taken as already turned to).
    pub fn to_north(&mut self, now: f64) {
        self.start(0.0, TO_NORTH_S, now, true);
        self.mode = Mode::North;
    }

    /// A twist let go: onto north if within `SNAP_DEG` of it.
    pub fn release(&mut self, now: f64) {
        self.hand = None;
        if self.shown != 0.0 && diff(self.shown, 0.0).abs() < SNAP_DEG {
            self.start(0.0, SNAP_S, now, true);
        }
    }

    /// Advances to time `now` (s) and returns the rotation to show (°).
    pub fn update(&mut self, now: f64, i: &Input) -> f64 {
        let dt = self.last_t.map_or(0.0, |t| (now - t).clamp(0.0, 0.25));
        self.last_t = Some(now);
        // Each new fix's course goes into the average, while fast enough
        // to mean something (below that the average holds).
        if self.last_fix != Some(i.fix_time) {
            self.last_fix = Some(i.fix_time);
            if let (Some(c), true) = (i.course, i.speed.is_some_and(|s| s >= MIN_SPEED)) {
                self.window.push_back((i.fix_time, [c.to_radians().sin(), c.to_radians().cos()]));
                while self.window.front().is_some_and(|w| w.0 <= i.fix_time - AVG_S) {
                    self.window.pop_front();
                }
            }
        }
        if i.busy {
            // Hold still under the finger: a turn under way waits.
            if let Some(t) = self.turn.as_mut() {
                t.t0 += dt;
            }
            self.rate = 0.0;
            return self.shown;
        }
        self.fresh |= i.mode != self.mode;
        self.mode = i.mode;
        if !i.follow {
            // Browsing: the rotation holds; only a turn the user asked for
            // runs (the compass asks for north itself). A mode dropped to
            // north up because the chart stopped following doesn't turn it.
            self.away = true;
            self.chasing = false;
            self.rate = 0.0;
            if self.turn.is_some_and(|t| !t.user) {
                self.turn = None;
                self.target = self.shown;
            }
        } else {
            // Following again: back to the mode in one eased turn.
            self.fresh |= std::mem::take(&mut self.away);
            let leg = if i.mode == Mode::Course { i.leg } else { None };
            let new_leg = leg.is_some() && leg.map(|l| (l * 100.0).round()) != self.leg.map(|l| (l * 100.0).round());
            self.leg = leg;
            let avg = self.avg_course();
            match (i.mode, leg, avg) {
                (Mode::North, _, _) if self.fresh => self.start(0.0, QUICK_S, now, false),
                (Mode::Course, Some(l), _) if self.fresh || new_leg => self.start(l, QUICK_S, now, false),
                (Mode::Course, None, Some(c)) if self.fresh => self.start(c, QUICK_S, now, false),
                (Mode::Course, None, Some(c))
                    if self.turn.is_none()
                    // Outside the dead band: follow the average until on it.
                    && (self.chasing || diff(self.shown, c).abs() > DEAD_BAND) =>
                {
                    self.chasing = true;
                    self.target = c;
                }
                _ => {}
            }
        }
        if self.snap {
            self.turn = None;
            self.chasing = false;
            self.shown = self.target;
        }
        if let Some(t) = self.turn {
            let k = (now - t.t0) / t.secs;
            self.shown = (t.from + t.by * ease(k)).rem_euclid(360.0);
            if k >= 1.0 {
                self.turn = None;
                self.shown = self.target;
            }
        } else if self.chasing {
            let (step, w) = chase(diff(self.shown, self.target), self.rate, dt);
            self.shown = (self.shown + step).rem_euclid(360.0);
            self.rate = w;
            if w == 0.0 && diff(self.shown, self.target).abs() < 1e-6 {
                self.chasing = false;
            }
        }
        self.shown
    }
}

/// A two-finger twist: it turns the chart only once it adds up to
/// `TWIST_START`, then follows the fingers 1:1 from there (no jump).
#[derive(Default)]
pub struct Twist {
    total: f64,
    pub on: bool,
}

impl Twist {
    /// The fingers turned `d`°: how far to turn the chart, None before the
    /// twist counts (Some(0) the moment it starts).
    pub fn step(&mut self, d: f64) -> Option<f64> {
        if self.on {
            return Some(d);
        }
        self.total += d;
        self.on = self.total.abs() > TWIST_START;
        self.on.then_some(0.0)
    }
}

/// What a tap on the compass does.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Compass {
    /// Quick turn to north, and north up.
    North,
    /// Course up (leg up on a route); it waits until the chart follows the ship.
    Course,
}

/// A tap on the compass. `driving`: course up is turning the chart now
/// (course up, following the ship, with a fix). The chart off north (turned
/// by hand, course up, or course up on hold) goes north up; at north it
/// goes course up, unless course up is already driving (heading north),
/// which goes north up too.
pub fn compass(mode: Mode, driving: bool, rot: f64) -> Compass {
    if diff(rot, 0.0).abs() >= AT_NORTH || (mode == Mode::Course && driving) { Compass::North } else { Compass::Course }
}

/// How the compass's ring is drawn.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ring {
    /// North up.
    Outline,
    /// Course up (or leg up) turning the chart, following the ship.
    Solid,
    /// Course up on hold: not following, or no fix yet.
    Dashed,
}

/// The compass ring for the mode, `driving` as for `compass`.
pub fn ring(mode: Mode, driving: bool) -> Ring {
    match (mode, driving) {
        (Mode::North, _) => Ring::Outline,
        (Mode::Course, true) => Ring::Solid,
        (Mode::Course, false) => Ring::Dashed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn course(c: f64, kn: f64, t: f64) -> Input {
        Input { mode: Mode::Course, course: Some(c), speed: Some(kn * MIN_SPEED), fix_time: t, leg: None, busy: false, follow: true }
    }

    /// Runs `r` at 10 frames a second from `t0` to `t1` with a fix each
    /// second from `f`; the largest change between frames (°).
    fn run(r: &mut Rotator, t0: f64, t1: f64, f: impl Fn(f64) -> Input) -> f64 {
        let mut step = 0.0f64;
        let mut t = t0;
        while t <= t1 + 1e-9 {
            let before = r.shown;
            r.update(t, &f(t.floor()));
            step = step.max(diff(before, r.shown).abs());
            t += 0.1;
        }
        step
    }

    #[test]
    fn switching_to_course_up_turns_to_the_course() {
        let mut r = Rotator::default();
        run(&mut r, 0.0, 3.0, |t| course(60.0, 6.0, t));
        assert!((r.shown - 60.0).abs() < 0.01, "{}", r.shown);
    }

    #[test]
    fn small_course_changes_stay_in_the_dead_band() {
        let mut r = Rotator::default();
        run(&mut r, 0.0, 3.0, |t| course(60.0, 6.0, t));
        // Wandering ±12° for a minute: the chart doesn't move.
        let step = run(&mut r, 3.0, 63.0, |t| course(60.0 + 12.0 * (t * 0.7).sin(), 6.0, t));
        assert!(step < 1e-9, "turned {step}°");
        assert!((r.shown - 60.0).abs() < 1e-9);
    }

    #[test]
    fn a_real_course_change_turns_slowly_and_late() {
        let mut r = Rotator::default();
        run(&mut r, 0.0, 3.0, |t| course(0.0, 6.0, t));
        // Turned 90° to starboard: the average needs a few seconds to pass
        // the dead band, then the chart turns no faster than MAX_RATE.
        let step = run(&mut r, 3.0, 4.0, |t| course(90.0, 6.0, t));
        assert!(r.shown.abs() < 1e-9 && step < 1e-9, "turned at once: {}", r.shown);
        let step = run(&mut r, 4.0, 40.0, |t| course(90.0, 6.0, t));
        assert!(step <= MAX_RATE * 0.1 + 1e-6, "{step}° in a frame");
        // Once the average has caught up the chart is on the new course,
        // and stays there.
        assert!(diff(r.shown, 90.0).abs() < 0.01, "{}", r.shown);
        assert!(!r.turning());
        let step = run(&mut r, 40.0, 60.0, |t| course(90.0, 6.0, t));
        assert!(step < 1e-9);
    }

    #[test]
    fn freezes_when_slow() {
        let mut r = Rotator::default();
        run(&mut r, 0.0, 3.0, |t| course(60.0, 6.0, t));
        // Drifting at anchor: the course swings wildly, the chart holds.
        let step = run(&mut r, 3.0, 60.0, |t| course((t * 97.0) % 360.0, 0.5, t));
        assert!(step < 1e-9 && (r.shown - 60.0).abs() < 1e-9);
    }

    #[test]
    fn leg_up_turns_once_per_waypoint_in_about_a_second() {
        let mut r = Rotator::default();
        let leg = |l: f64| move |t: f64| Input { leg: Some(l), ..course(l + 20.0 * (t * 0.3).sin(), 6.0, t) };
        run(&mut r, 0.0, 2.0, leg(45.0));
        assert!((r.shown - 45.0).abs() < 1e-9);
        // Rock steady along the leg whatever the course does.
        let step = run(&mut r, 2.0, 30.0, leg(45.0));
        assert!(step < 1e-9);
        // Next leg: one turn, done within QUICK_S.
        run(&mut r, 30.0, 30.0 + QUICK_S + 0.1, leg(300.0));
        assert!((r.shown - 300.0).abs() < 1e-9, "{}", r.shown);
    }

    #[test]
    fn no_turn_while_busy() {
        let mut r = Rotator::default();
        let busy = |t: f64| Input { busy: true, ..course(60.0, 6.0, t) };
        run(&mut r, 0.0, 5.0, busy);
        assert_eq!(r.shown, 0.0);
        run(&mut r, 5.0, 7.0, |t| course(60.0, 6.0, t));
        assert!((r.shown - 60.0).abs() < 1e-9);
        // Back to north up.
        run(&mut r, 7.0, 9.0, |t| Input { mode: Mode::North, ..course(60.0, 6.0, t) });
        assert!(r.shown.abs() < 1e-9 || (r.shown - 360.0).abs() < 1e-9);
    }

    #[test]
    fn leg_bearing_from_world_units() {
        // World y grows southwards.
        assert!((bearing([0.0, 0.0], [0.0, -1.0]) - 0.0).abs() < 1e-9);
        assert!((bearing([0.0, 0.0], [1.0, 0.0]) - 90.0).abs() < 1e-9);
        assert!((bearing([0.0, 0.0], [0.0, 1.0]) - 180.0).abs() < 1e-9);
        assert!((bearing([0.0, 0.0], [-1.0, -1.0]) - 315.0).abs() < 1e-9);
    }

    #[test]
    fn chase_eases_in_and_out_under_the_rate_limit() {
        let (mut at, mut w, mut peak) = (0.0, 0.0, 0.0f64);
        let mut steps = Vec::new();
        for _ in 0..200 {
            let (s, nw) = chase(90.0 - at, w, 0.05);
            at += s;
            w = nw;
            peak = peak.max(w.abs());
            steps.push(s);
        }
        assert!((at - 90.0).abs() < 1e-9);
        assert!(peak <= MAX_RATE + 1e-9);
        // Starts and ends slowly.
        assert!(steps[0] < 0.05 && steps[0] > 0.0);
        let last = steps.iter().rposition(|&s| s > 0.0).unwrap();
        assert!(steps[last] < 0.1, "{}", steps[last]);
    }

    #[test]
    fn a_twist_starts_late_and_without_a_jump() {
        let mut t = Twist::default();
        // A pinch wobbling a few degrees either way never turns the chart.
        for k in 0..100 {
            assert_eq!(t.step(if k % 2 == 0 { 6.0 } else { -6.0 }), None);
        }
        let mut t = Twist::default();
        let mut r = Rotator { shown: 30.0, ..Default::default() };
        let mut turned = 0.0;
        for _ in 0..40 {
            let before = r.shown;
            if let Some(d) = t.step(1.0) {
                r.turn_by(d);
                turned += d;
            }
            // Never more than the fingers moved in a frame.
            assert!(diff(before, r.shown).abs() <= 1.0 + 1e-9);
        }
        // 15° to start, then 1:1 from there.
        assert!(t.on);
        assert!((turned - (40.0 - TWIST_START.floor() - 1.0)).abs() < 1e-9, "{turned}");
        assert!((r.shown - 30.0 - turned).abs() < 1e-9);
    }

    #[test]
    fn let_go_near_north_eases_onto_it() {
        let browse = |t: f64| Input { follow: false, ..course(60.0, 6.0, t) };
        let mut r = Rotator::default();
        r.turn_by(-3.5);
        r.release(0.0);
        run(&mut r, 0.0, SNAP_S + 0.1, browse);
        assert_eq!(r.shown, 0.0);
        // Further off it stays where it was let go.
        r.turn_by(12.0);
        r.release(1.0);
        run(&mut r, 1.0, 3.0, browse);
        assert!((r.shown - 12.0).abs() < 1e-9);
    }

    #[test]
    fn holds_the_rotation_while_not_following_and_resumes_after() {
        let mut r = Rotator::default();
        run(&mut r, 0.0, 3.0, |t| course(60.0, 6.0, t));
        assert!((r.shown - 60.0).abs() < 1e-9);
        // Panned away: the boat turns, the chart holds (no snap to north).
        let step = run(&mut r, 3.0, 60.0, |t| Input { follow: false, ..course(150.0, 6.0, t) });
        assert!(step < 1e-9 && (r.shown - 60.0).abs() < 1e-9, "{}", r.shown);
        assert!(!r.turning());
        // Following again: one eased turn of QUICK_S onto the course.
        let step = run(&mut r, 60.0, 60.0 + QUICK_S + 0.1, |t| course(150.0, 6.0, t));
        assert!((r.shown - 150.0).abs() < 1e-9, "{}", r.shown);
        assert!(step < 90.0 * 0.1 * 1.5 / QUICK_S + 1e-6, "{step}° in a frame");
        // Leg up resumes the same way, from a hand-turned chart.
        let leg = |t: f64| Input { leg: Some(300.0), ..course(290.0, 6.0, t) };
        run(&mut r, 62.0, 64.0, leg);
        r.turn_by(40.0);
        run(&mut r, 64.0, 70.0, |t| Input { follow: false, ..leg(t) });
        assert!((r.shown - 340.0).abs() < 1e-9);
        run(&mut r, 70.0, 70.0 + QUICK_S + 0.1, leg);
        assert!((r.shown - 300.0).abs() < 1e-9, "{}", r.shown);
    }

    #[test]
    fn a_turn_under_way_stops_when_browsing_and_dropping_to_north_up_holds() {
        let mut r = Rotator::default();
        run(&mut r, 0.0, 0.5, |t| course(90.0, 6.0, t));
        let mid = r.shown;
        assert!(mid > 1.0 && mid < 89.0, "{mid}");
        run(&mut r, 0.5, 3.0, |t| Input { follow: false, ..course(90.0, 6.0, t) });
        assert!((r.shown - mid).abs() < 1e-9);
        // Dropping to north up while browsing holds the angle too.
        run(&mut r, 3.0, 5.0, |t| Input { follow: false, mode: Mode::North, ..course(90.0, 6.0, t) });
        assert!((r.shown - mid).abs() < 1e-9);
        // The compass's ease to north runs while browsing too.
        r.turn_by(80.0);
        r.to_north(5.0);
        run(&mut r, 5.0, 5.0 + TO_NORTH_S + 0.1, |t| Input { follow: false, ..course(90.0, 6.0, t) });
        assert_eq!(r.shown, 0.0);
        // Following again in north up: back to north in one eased turn.
        r.turn_by(50.0);
        run(&mut r, 6.0, 6.0 + QUICK_S + 0.1, |t| Input { mode: Mode::North, ..course(90.0, 6.0, t) });
        assert_eq!(r.shown, 0.0);
    }

    #[test]
    fn compass_taps() {
        use Compass as C;
        // Off north: north up, whatever the mode or following.
        assert_eq!(compass(Mode::Course, true, 70.0), C::North);
        assert_eq!(compass(Mode::Course, false, 70.0), C::North);
        assert_eq!(compass(Mode::North, false, 359.0), C::North);
        assert_eq!(compass(Mode::North, true, 12.0), C::North);
        // At north: course up (and follow).
        assert_eq!(compass(Mode::North, false, 0.0), C::Course);
        assert_eq!(compass(Mode::North, true, 359.8), C::Course);
        // Course up on hold that happens to be at north: follow again.
        assert_eq!(compass(Mode::Course, false, 0.0), C::Course);
        // Course up driving, heading north: back to north up, not a no-op.
        assert_eq!(compass(Mode::Course, true, 0.0), C::North);
    }

    #[test]
    fn compass_rings() {
        assert_eq!(ring(Mode::North, false), Ring::Outline);
        assert_eq!(ring(Mode::North, true), Ring::Outline);
        assert_eq!(ring(Mode::Course, true), Ring::Solid);
        assert_eq!(ring(Mode::Course, false), Ring::Dashed);
    }

    #[test]
    fn the_compass_turns_to_north_quickly_and_eased() {
        assert!(TO_NORTH_S <= 0.35 && SNAP_S <= 0.15);
        // Course up, following, turned to 120°; the compass picks north up.
        let mut r = Rotator::default();
        run(&mut r, 0.0, 3.0, |t| course(120.0, 6.0, t));
        assert!((r.shown - 120.0).abs() < 1e-9);
        r.to_north(3.0);
        let north = |t: f64| Input { mode: Mode::North, ..course(120.0, 6.0, t) };
        // Eased: barely moved after the first 0.05 s.
        r.update(3.05, &north(3.0));
        assert!(diff(r.shown, 120.0).abs() < 120.0 * 0.1, "{}", r.shown);
        // Done within TO_NORTH_S, not the 1 s mode turn.
        let mut t = 3.05;
        while t < 3.0 + TO_NORTH_S {
            t = (t + 0.05).min(3.0 + TO_NORTH_S);
            r.update(t, &north(t.floor()));
        }
        assert_eq!(r.shown, 0.0);
        assert!(!r.turning());
        // And it stays there.
        run(&mut r, 3.4, 6.0, north);
        assert_eq!(r.shown, 0.0);
        // The same while browsing.
        r.turn_by(200.0);
        r.to_north(6.0);
        let away = |t: f64| Input { follow: false, ..north(t) };
        r.update(6.0, &away(6.0));
        r.update(6.0 + TO_NORTH_S, &away(6.0));
        assert_eq!(r.shown, 0.0);
    }

    #[test]
    fn a_twist_let_go_near_north_snaps_within_snap_s() {
        let browse = |t: f64| Input { follow: false, ..course(60.0, 6.0, t) };
        let mut r = Rotator::default();
        r.turn_by(4.0);
        r.release(0.0);
        r.update(0.0, &browse(0.0));
        r.update(SNAP_S, &browse(0.0));
        assert_eq!(r.shown, 0.0);
    }

    #[test]
    fn a_twist_sticks_at_north_within_the_detent() {
        let mut r = Rotator::default();
        r.turn_by(10.0);
        assert!((r.shown - 10.0).abs() < 1e-9);
        // Back past north: held at north inside the detent, either side.
        r.turn_by(-8.0);
        assert_eq!(r.shown, 0.0);
        r.turn_by(-4.0);
        assert_eq!(r.shown, 0.0, "fingers at -2° still show north");
        // Out the other side: follows the fingers again, no drift.
        r.turn_by(-2.0);
        assert!((r.shown - 356.0).abs() < 1e-9, "{}", r.shown);
        // Let go at north: no snap turn needed.
        r.turn_by(3.0);
        r.release(0.0);
        assert_eq!(r.shown, 0.0);
        assert!(r.turn.is_none());
    }
}
