//! Ships around, heard over AIS with an RTL-SDR dongle: the receiver runs on
//! its own thread and keeps the latest of each ship, which the chart draws.
//!
//! Receive only, and only ships that send AIS and are in radio range show:
//! never a reason to keep less of a lookout.

mod dsp;
mod hdlc;
mod msg;
mod receiver;
#[cfg(test)]
mod tests;

use crate::gps;
use crate::units::kn_to_ms;
use egui::{Align2, Color32, FontId, Pos2, Rect, Shape, Stroke, vec2};
use receiver::{Receiver, SAMPLE_RATE};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A ship not heard for this long (seconds) is drawn faint: under way it
/// reports every few seconds, at rest every three minutes.
const OLD_MOVING_S: f64 = 120.0;
const OLD_STILL_S: f64 = 420.0;
/// Not heard for this long, it is dropped.
const GONE_S: f64 = 900.0;
/// Slower than this (knots) a ship counts as lying still.
const STILL_KN: f32 = 0.5;
/// The chart is redrawn for new messages at most this often.
const WAKE_EVERY: Duration = Duration::from_secs(1);

/// Tuner gain. The tuner's automatic gain hears fewer ships: it settles on
/// the noise between their short bursts.
#[cfg(not(target_os = "ios"))]
const GAIN_DB: f32 = 40.0;

/// Where the radio samples come from.
#[derive(Clone, Debug)]
pub enum Source {
    Dongle,
    /// Unsigned 8-bit I/Q at `SAMPLE_RATE` around `CENTRE_HZ`, played back
    /// at the speed it was recorded.
    Recording(PathBuf),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Off,
    /// Listening, nothing heard yet.
    Searching,
    Receiving,
    NoDongle,
    /// It stopped by itself (unplugged, or the recording's end).
    Stopped,
}

impl Status {
    pub fn on(self) -> bool {
        matches!(self, Status::Searching | Status::Receiving)
    }
}

/// The latest known of one station: a ship or a navigation mark.
#[derive(Clone, Debug, PartialEq)]
pub struct Ship {
    pub mmsi: u32,
    pub lon: f64,
    pub lat: f64,
    /// When the position was heard, seconds since 1970.
    pub heard: f64,
    pub known: msg::Report,
}

impl Ship {
    /// A buoy, beacon or other mark, real or virtual.
    fn mark(&self) -> bool {
        self.known.kind == 21
    }

    fn still(&self) -> bool {
        self.known.sog.is_none_or(|s| s < STILL_KN)
    }

    fn age(&self) -> f64 {
        (gps::now() - self.heard).max(0.0)
    }

    fn old(&self) -> bool {
        self.age() > if self.still() { OLD_STILL_S } else { OLD_MOVING_S }
    }

    /// Which way it points: its heading, else its course when under way.
    fn direction(&self) -> Option<f64> {
        let course = self.known.cog.filter(|_| !self.still());
        self.known.heading.map(f64::from).or(course.map(f64::from))
    }

    /// Its name, or its number while the name has not been heard.
    pub fn title(&self) -> String {
        self.known.name.clone().unwrap_or_else(|| format!("Ship {:09}", self.mmsi))
    }

    /// What the pin sheet says about it.
    pub fn info(&self, at: [f64; 2]) -> crate::identify::Info {
        let k = &self.known;
        let mut lines = Vec::new();
        if !self.mark() {
            if let Some(s) = k.sog {
                let course = k.cog.filter(|_| !self.still()).map_or(String::new(), |c| format!(", course {c:03.0}°"));
                lines.push(format!("Speed {s:.1} kn{course}"));
            }
            lines.extend(k.status.and_then(status_text).map(str::to_string));
            lines.extend(k.destination.as_ref().map(|d| format!("Destination: {d}")));
            lines.extend(k.size.map(|(l, w)| format!("Length {l} m, beam {w} m")));
            lines.extend(k.callsign.as_ref().map(|c| format!("Call sign {c}")));
        }
        lines.push(format!("MMSI {:09}", self.mmsi));
        lines.push(format!("Position heard {}", gps::clock(self.heard)));
        let title = if self.mark() { "Navigation mark (AIS)" } else { k.ship_type.map_or("Ship", type_text) };
        crate::identify::Info { title: title.into(), name: None, lines, class: String::new(), icon: None, at, point: true }
    }
}

fn status_text(s: u8) -> Option<&'static str> {
    Some(match s {
        0 => "Under way using engine",
        1 => "At anchor",
        2 => "Not under command",
        3 => "Restricted manoeuvrability",
        4 => "Constrained by draught",
        5 => "Moored",
        6 => "Aground",
        7 => "Fishing",
        8 => "Under way sailing",
        14 => "AIS-SART: distress signal",
        _ => return None,
    })
}

fn type_text(t: u8) -> &'static str {
    match t {
        30 => "Fishing vessel",
        31 | 32 | 52 => "Tug",
        33 => "Dredger",
        35 => "Military vessel",
        36 => "Sailing vessel",
        37 => "Pleasure craft",
        40..=49 => "High-speed craft",
        50 => "Pilot vessel",
        51 => "Search and rescue vessel",
        55 => "Law enforcement vessel",
        60..=69 => "Passenger ship",
        70..=79 => "Cargo ship",
        80..=89 => "Tanker",
        _ => "Ship",
    }
}

/// Everything heard, by MMSI. Names and positions come in separate messages.
#[derive(Default)]
struct Heard {
    status: Status,
    /// The dongle's crystal error, once known.
    ppm: Option<f32>,
    stations: HashMap<u32, (msg::Report, Option<(f64, f64, f64)>)>,
    /// The last repaired message of stations not heard otherwise, and when.
    unsure: HashMap<u32, (msg::Report, f64)>,
}

impl Heard {
    fn take_packet(&mut self, p: &receiver::Packet, now: f64) {
        let r = msg::parse(&p.data);
        if p.repaired { self.take_repaired(r, now) } else { self.take(r, now) }
    }

    /// A message that had to be repaired could, very rarely, be wrong. It only
    /// updates a ship already known, near where that was; an unknown one needs
    /// two that agree.
    fn take_repaired(&mut self, r: msg::Report, now: f64) {
        if let Some((_, at)) = self.stations.get(&r.mmsi) {
            if fits(*at, r.position, now) {
                self.take(r, now);
            }
            return;
        }
        self.unsure.retain(|_, (_, heard)| now - *heard < GONE_S);
        match self.unsure.remove(&r.mmsi) {
            Some((first, heard)) if fits(first.position.map(|(lon, lat)| (lon, lat, heard)), r.position, now) => {
                self.take(first, heard);
                self.take(r, now);
            }
            _ => {
                self.unsure.insert(r.mmsi, (r, now));
            }
        }
    }

    fn take(&mut self, r: msg::Report, now: f64) {
        self.status = Status::Receiving;
        // Only what a chart shows: ships and marks, not base stations.
        if !matches!(r.kind, 1..=3 | 5 | 18 | 19 | 21 | 24) {
            return;
        }
        let (k, at) = self.stations.entry(r.mmsi).or_default();
        if let Some((lon, lat)) = r.position {
            *at = Some((lon, lat, now));
            // These go with the position, also when no longer available.
            (k.sog, k.cog, k.heading, k.status) = (r.sog, r.cog, r.heading, r.status);
            k.kind = r.kind;
        }
        k.mmsi = r.mmsi;
        k.name = r.name.or(k.name.take());
        k.callsign = r.callsign.or(k.callsign.take());
        k.destination = r.destination.or(k.destination.take());
        k.ship_type = r.ship_type.or(k.ship_type);
        k.size = r.size.or(k.size);
    }

    fn ships(&self, now: f64) -> Vec<Ship> {
        let mut v: Vec<Ship> = self
            .stations
            .iter()
            .filter_map(|(&mmsi, (k, at))| {
                let (lon, lat, heard) = (*at)?;
                (now - heard < GONE_S).then(|| Ship { mmsi, lon, lat, heard, known: k.clone() })
            })
            .collect();
        // Ships over marks, and always in the same order.
        v.sort_by_key(|s| (!s.mark(), s.mmsi));
        v
    }
}

/// Whether a ship last at `from` (with the time) can be at `to` now: within
/// 1 km and what it covers at 60 knots. Nothing speaks against an unknown place.
fn fits(from: Option<(f64, f64, f64)>, to: Option<(f64, f64)>, now: f64) -> bool {
    let (Some((lon0, lat0, heard)), Some((lon, lat))) = (from, to) else { return true };
    let (north, east) = ((lat - lat0) * 111_000.0, (lon - lon0) * 111_000.0 * lat.to_radians().cos());
    north.hypot(east) < 1000.0 + kn_to_ms(60.0) * (now - heard).max(0.0)
}

#[derive(Default)]
struct Shared {
    heard: Mutex<Heard>,
    /// Counts changes, to see cheaply that there are any.
    generation: AtomicU64,
    stop: AtomicBool,
}

impl Shared {
    fn set(&self, status: Status) {
        self.heard.lock().unwrap().status = status;
        self.generation.fetch_add(1, Relaxed);
    }
}

/// The ships, and the thread that listens for them.
#[derive(Default)]
pub struct Store {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    /// The dongle's crystal error in ppm when last heard with, remembered
    /// between runs: without it, it takes several times the power to start.
    pub ppm: Option<i32>,
}

impl Store {
    pub fn start(&mut self, source: Source, wake: impl Fn() + Send + 'static) {
        self.stop();
        let shared = Arc::new(Shared::default());
        // On from the one before, so a change is seen.
        shared.generation.store(self.generation() + 1, Relaxed);
        shared.heard.lock().unwrap().status = Status::Searching;
        self.shared = shared.clone();
        // A recording may be another dongle's.
        let ppm = self.ppm.filter(|_| matches!(source, Source::Dongle)).map(|p| p as f32);
        self.thread = Some(std::thread::spawn(move || {
            let mut feed = Feed {
                shared: &shared,
                dongle: matches!(source, Source::Dongle),
                rx: Receiver::new(ppm),
                woken: Instant::now(),
                pending: false,
                wake: &wake,
            };
            let end = match &source {
                Source::Dongle => dongle(&mut feed),
                Source::Recording(p) => play(p, &mut feed).map_err(|e| {
                    eprintln!("AIS: {}: {e}", p.display());
                    Status::Stopped
                }),
            };
            if !shared.stop.load(Relaxed) {
                shared.set(end.err().unwrap_or(Status::Stopped));
                wake();
            }
        }));
    }

    /// Stops listening and forgets the ships: they would soon be elsewhere.
    pub fn stop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        if let Some(t) = self.thread.take() {
            // Waits for the dongle to be shut down, at most a block or so.
            let _ = t.join();
        }
        let generation = self.generation() + 1;
        self.shared = Arc::new(Shared { generation: generation.into(), ..Default::default() });
    }

    /// Reads a whole recording at once (headless screenshots).
    pub fn load(&mut self, path: &Path) -> anyhow::Result<()> {
        let iq = std::fs::read(path)?;
        let (mut rx, mut out) = (Receiver::new(None), Vec::new());
        iq.chunks(1 << 18).for_each(|c| rx.push(c, &mut out));
        rx.flush(&mut out);
        let mut h = self.shared.heard.lock().unwrap();
        out.iter().for_each(|p| h.take_packet(p, gps::now()));
        self.shared.generation.fetch_add(1, Relaxed);
        Ok(())
    }

    /// Remembers the crystal error found, if it moved enough to matter: it
    /// drifts a little all the time.
    pub fn remember_ppm(&mut self) {
        if let Some(p) = self.shared.heard.lock().unwrap().ppm
            && self.ppm.is_none_or(|old| (p - old as f32).abs() > 3.0)
        {
            self.ppm = Some(p.round() as i32);
        }
    }

    pub fn status(&self) -> Status {
        self.shared.heard.lock().unwrap().status
    }

    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Relaxed)
    }

    pub fn ships(&self) -> Vec<Ship> {
        self.shared.heard.lock().unwrap().ships(gps::now())
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Takes samples on the listening thread.
struct Feed<'a> {
    shared: &'a Shared,
    dongle: bool,
    rx: Receiver,
    woken: Instant,
    pending: bool,
    wake: &'a dyn Fn(),
}

impl Feed<'_> {
    /// False when it is time to stop.
    fn push(&mut self, iq: &[u8]) -> bool {
        let mut out = Vec::new();
        self.rx.push(iq, &mut out);
        if !out.is_empty() {
            let mut h = self.shared.heard.lock().unwrap();
            if h.status == Status::Searching {
                let ppm = out[0].offset_hz / receiver::CENTRE_HZ as f32 * 1e6;
                eprintln!("AIS: hearing ships; the dongle's crystal is off by {ppm:.0} ppm");
            }
            out.iter().for_each(|p| h.take_packet(p, gps::now()));
            if self.dongle {
                h.ppm = self.rx.ppm();
            }
            self.pending = true;
        }
        if self.pending && self.woken.elapsed() >= WAKE_EVERY {
            self.shared.generation.fetch_add(1, Relaxed);
            (self.wake)();
            (self.pending, self.woken) = (false, Instant::now());
        }
        !self.shared.stop.load(Relaxed)
    }
}

/// Listens until told to stop; `Err` says why it ended by itself.
#[cfg(not(target_os = "ios"))]
fn dongle(feed: &mut Feed) -> Result<(), Status> {
    use rtlsdr_nusb::{Device, GainConfig, MaybeFuture};
    let failed = |status: Status| {
        move |e: rtlsdr_nusb::Error| {
            eprintln!("AIS: {e}");
            status
        }
    };
    let mut device = Device::builder()
        .raw_iq()
        .frequency_hz(receiver::CENTRE_HZ)
        .sample_rate_hz(SAMPLE_RATE)
        .gain(GainConfig::Manual(GAIN_DB))
        .open()
        .wait()
        .map_err(failed(Status::NoDongle))?;
    let mut stream = device.rx_stream().map_err(failed(Status::Stopped))?;
    stream.start().wait().map_err(failed(Status::Stopped))?;
    loop {
        let block = stream.next_block(Some(Duration::from_secs(2))).wait().map_err(failed(Status::Stopped))?;
        let Some(block) = block else { return Err(Status::Stopped) };
        if !feed.push(block.raw_bytes()) {
            break;
        }
    }
    let closed = stream.close().wait().map(|_| ());
    closed.and_then(|_| device.shutdown().wait()).map_err(failed(Status::Stopped))
}

/// An iPhone gives apps no access to USB radios.
#[cfg(target_os = "ios")]
fn dongle(_: &mut Feed) -> Result<(), Status> {
    Err(Status::NoDongle)
}

/// Plays a recording at the speed it was made.
fn play(path: &Path, feed: &mut Feed) -> std::io::Result<()> {
    let iq = std::fs::read(path)?;
    let start = Instant::now();
    for (i, c) in iq.chunks(1 << 18).enumerate() {
        let due = Duration::from_secs_f64((i << 17) as f64 / SAMPLE_RATE as f64);
        std::thread::sleep(due.saturating_sub(start.elapsed()));
        if !feed.push(c) {
            break;
        }
    }
    Ok(())
}

const DAY: Color32 = Color32::from_rgb(0, 122, 94);
const NIGHT: Color32 = Color32::from_rgb(60, 190, 150);

/// Draws the ships and marks in view, and gives where each is on screen with
/// its index. A ship is a triangle pointing its way, filled while it moves,
/// with a line to where it will be in three minutes; a mark is a diamond.
pub fn paint(p: &egui::Painter, v: &crate::state::View, ships: &[Ship]) -> Vec<(Pos2, usize)> {
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(v.vp[0] as f32, v.vp[1] as f32)).expand(20.0);
    let base = if *v.night { NIGHT } else { DAY };
    let edge = if *v.night { Color32::from_rgb(10, 25, 35) } else { Color32::WHITE };
    let project = |lon, lat| v.project(crate::lonlat_to_world(v.scene, lon, lat));
    let zoom = v.cam.zoom();
    let mut drawn = Vec::new();
    for (i, s) in ships.iter().enumerate() {
        let at = project(s.lon, s.lat);
        // Marks are mostly charted already: only close in.
        if !screen.contains(at) || s.mark() && zoom < 11.0 {
            continue;
        }
        let ink = if s.old() { base.gamma_multiply(0.45) } else { base };
        if s.mark() {
            let d = [vec2(0.0, -7.0), vec2(7.0, 0.0), vec2(0.0, 7.0), vec2(-7.0, 0.0)].map(|d| at + d);
            p.add(Shape::convex_polygon(d.to_vec(), Color32::TRANSPARENT, Stroke::new(1.8f32, ink)));
        } else if let Some(deg) = s.direction() {
            if let (Some(kn), Some(cog), false) = (s.known.sog, s.known.cog, s.still()) {
                let (lon, lat) = gps::offset(s.lon, s.lat, cog as f64, kn_to_ms(kn as f64) * 180.0);
                p.line_segment([at, project(lon, lat)], Stroke::new(1.8f32, ink));
            }
            let a = v.screen_angle(deg);
            let (dir, side) = (vec2(a.sin(), -a.cos()), vec2(a.cos(), a.sin()));
            let hull = vec![at + dir * 11.0, at - dir * 7.0 + side * 6.5, at - dir * 7.0 - side * 6.5];
            let (fill, line) = if s.still() { (edge.gamma_multiply(0.7), ink) } else { (ink, edge) };
            p.add(Shape::convex_polygon(hull, fill, Stroke::new(1.6f32, line)));
        } else {
            p.circle(at, 5.0, edge.gamma_multiply(0.7), Stroke::new(1.8f32, ink));
        }
        drawn.push((at, i));
    }
    // Names from close in, moving ships first, where there is room.
    if zoom >= 12.0 {
        let mut taken: Vec<Rect> = Vec::new();
        let mut order: Vec<_> = drawn.iter().filter(|(_, i)| !ships[*i].mark()).collect();
        order.sort_by_key(|(_, i)| ships[*i].still());
        for (at, i) in order {
            let Some(name) = &ships[*i].known.name else { continue };
            let g = p.layout_no_wrap(name.clone(), FontId::proportional(12.0), base);
            let r = Align2::LEFT_CENTER.anchor_size(*at + vec2(14.0, 0.0), g.size()).expand2(vec2(3.0, 1.0));
            if taken.iter().any(|t| t.intersects(r)) {
                continue;
            }
            p.rect_filled(r, 3.0, edge.gamma_multiply(0.75));
            p.galley(r.min + vec2(3.0, 1.0), g, base);
            taken.push(r);
        }
    }
    drawn
}

/// The drawn ship at `t`, if any: the nearest within a finger's width.
pub fn hit(drawn: &[(Pos2, usize)], t: Pos2) -> Option<usize> {
    drawn
        .iter()
        .map(|(s, i)| ((*s - t).length(), *i))
        .filter(|(d, _)| *d < 22.0)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, i)| i)
}

/// The button's icon: a ship's triangle sending.
pub fn icon(p: &egui::Painter, r: Rect, ink: Color32) {
    let c = r.center() + vec2(0.0, 3.0);
    let hull = vec![c + vec2(0.0, -6.0), c + vec2(5.5, 8.0), c + vec2(-5.5, 8.0)];
    p.add(Shape::closed_line(hull, Stroke::new(2.0f32, ink)));
    for side in [-1.0f32, 1.0] {
        let arc = (-3..=3).map(|i| i as f32 * 0.25).map(|a| c + vec2(side * a.cos(), a.sin()) * 11.0 - vec2(0.0, 6.0));
        p.add(Shape::line(arc.collect(), Stroke::new(1.8f32, ink)));
    }
}
