//! Modulated messages through the whole receiver, as 8-bit samples.

use super::hdlc;
use super::receiver::{Channel, Receiver, SAMPLE_RATE};
use std::f32::consts::{PI, TAU};

const SPS: usize = SAMPLE_RATE as usize / 9600;

/// Small xorshift generator, so runs repeat.
struct Rng(u64);
impl Rng {
    fn uniform(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    }
    fn gauss(&mut self) -> f32 {
        (-2.0 * self.uniform().ln()).sqrt() * (TAU * self.uniform()).cos()
    }
}

/// Phase of a GMSK burst (BT 0.4, index 0.5) `offset` Hz from the centre.
fn burst(data: &[u8], offset: f32) -> Vec<f32> {
    let mut level = 1.0;
    let mut nrz: Vec<f32> = Vec::new();
    for bit in hdlc::frame(data) {
        if !bit {
            level = -level;
        }
        nrz.extend([level; SPS]);
    }
    let sigma = 2f32.ln().sqrt() / (TAU * 0.4) * SPS as f32;
    let half = 2 * SPS as isize;
    let mut kernel: Vec<f32> = (-half..=half).map(|t| (-0.5 * (t as f32 / sigma).powi(2)).exp()).collect();
    let sum: f32 = kernel.iter().sum();
    kernel.iter_mut().for_each(|k| *k /= sum);
    let mut phase = 0.0;
    (0..nrz.len() as isize)
        .map(|i| {
            let f: f32 = (-half..=half).zip(&kernel).map(|(d, k)| k * nrz.get((i + d) as usize).unwrap_or(&0.0)).sum();
            phase = (phase + f * PI / 2.0 / SPS as f32 + TAU * offset / SAMPLE_RATE as f32) % TAU;
            phase
        })
        .collect()
}

fn message(rng: &mut Rng, kind: u8, len: usize) -> Vec<u8> {
    let mut m: Vec<u8> = (0..len).map(|_| (rng.uniform() * 256.0) as u8).collect();
    m[0] = kind << 2;
    // Ship numbers have nine digits: keep the top bits of 30 low.
    m[1] &= 0x7f;
    m
}

/// Sends `n` messages on each channel, both at the same time, and gives how
/// many came out right per channel. `snr_db` is in a 9600 Hz bandwidth.
fn run(n: usize, snr_db: f32, error_hz: f32) -> [usize; 2] {
    run_from(None, n, snr_db, error_hz)
}

/// The same, starting from a crystal error in ppm.
fn run_from(ppm: Option<f32>, n: usize, snr_db: f32, error_hz: f32) -> [usize; 2] {
    let mut rng = Rng(0x1234_5678_9abc);
    let amp = 0.2;
    let sigma = (amp * amp / 10f32.powf(snr_db / 10.0) * SAMPLE_RATE as f32 / 9600.0 / 2.0).sqrt();
    let mut rx = Receiver::new(ppm);
    let mut out = Vec::new();
    let mut good = [0; 2];
    for i in 0..n {
        let (kind, len) = if i % 4 == 3 { (5, 53) } else { (1, 21) };
        let sent = [message(&mut rng, kind, len), message(&mut rng, kind, len)];
        let a = burst(&sent[0], -25_000.0 + error_hz);
        let b = burst(&sent[1], 25_000.0 + error_hz);
        // Start at any fraction of a symbol, B a little after A.
        let start = 2000 + (rng.uniform() * 1000.0) as usize;
        let mut iq = Vec::new();
        for t in 0..a.len().max(b.len()) + 6000 {
            let (mut re, mut im) = (sigma * rng.gauss(), sigma * rng.gauss());
            for p in [t.checked_sub(start).and_then(|t| a.get(t)), t.checked_sub(start + 777).and_then(|t| b.get(t))].into_iter().flatten()
            {
                re += amp * p.cos();
                im += amp * p.sin();
            }
            iq.extend([re, im].map(|v| (v * 127.5 + 127.5).round().clamp(0.0, 255.0) as u8));
        }
        rx.push(&iq, &mut out);
        rx.flush(&mut out);
        for p in out.drain(..) {
            let c = (p.channel == Channel::B) as usize;
            assert_eq!(p.data, sent[c], "wrong message on {:?}", p.channel);
            assert!((p.offset_hz - error_hz).abs() < 500.0, "offset {} for {error_hz}", p.offset_hz);
            good[c] += 1;
        }
    }
    good
}

#[test]
fn both_channels_at_once() {
    assert_eq!(run(20, 25.0, 0.0), [20, 20]);
}

/// Barely above the noise, where reading frequencies instead of phase fails.
#[test]
fn weak_signals() {
    let good = run(20, 10.0, 500.0);
    assert!(good.iter().all(|&g| g >= 18), "{good:?} of 20");
}

/// A remembered crystal error that is no longer right, or was another dongle's.
#[test]
fn wrong_start() {
    assert_eq!(run_from(Some(60.0), 12, 25.0, -9100.0), [12, 12]);
    assert_eq!(run_from(Some(-50.0), 12, 25.0, -9100.0), [12, 12]);
}

#[test]
fn crystal_error() {
    // 15 ppm, then far enough to be outside the channel filter.
    assert_eq!(run(12, 25.0, 2400.0), [12, 12]);
    assert_eq!(run(12, 25.0, -2400.0), [12, 12]);
    assert_eq!(run(12, 25.0, -9100.0), [12, 12]);
    assert_eq!(run(12, 25.0, 14_000.0), [12, 12]);
}

fn report(kind: u8) -> super::msg::Report {
    super::msg::Report { kind, mmsi: 265_000_001, ..Default::default() }
}

#[test]
fn name_and_position_are_joined() {
    let mut h = super::Heard::default();
    h.take(super::msg::Report { name: Some("TEST".into()), ..report(5) }, 100.0);
    // No position yet: nowhere to draw it.
    assert!(h.ships(100.0).is_empty());
    h.take(super::msg::Report { position: Some((18.0, 59.0)), sog: Some(6.0), ..report(1) }, 110.0);
    let s = &h.ships(111.0)[0];
    assert_eq!((s.title().as_str(), s.known.sog, s.heard), ("TEST", Some(6.0), 110.0));
    // A later name message doesn't make the old position look fresh.
    h.take(super::msg::Report { name: Some("TEST".into()), ..report(5) }, 900.0);
    assert_eq!(h.ships(901.0)[0].heard, 110.0);
    assert!(h.ships(110.0 + super::GONE_S).is_empty());
}

#[test]
fn base_stations_are_not_ships() {
    let mut h = super::Heard::default();
    h.take(super::msg::Report { position: Some((18.0, 59.0)), ..report(4) }, 0.0);
    assert!(h.ships(0.0).is_empty());
}

#[test]
fn repaired_messages_need_support() {
    let at = |lon| super::msg::Report { position: Some((lon, 59.0)), ..report(1) };
    // One alone shows nothing, nor do two that disagree. Two that agree do.
    let mut h = super::Heard::default();
    h.take_repaired(at(18.0), 0.0);
    h.take_repaired(at(19.0), 10.0);
    assert!(h.ships(10.0).is_empty() && h.status != super::Status::Receiving);
    h.take_repaired(at(19.001), 20.0);
    assert_eq!(h.ships(20.0)[0].lon, 19.001);
    // A ship known from a whole message moves with one, but does not jump.
    let mut h = super::Heard::default();
    h.take(at(18.0), 0.0);
    h.take_repaired(at(18.001), 10.0);
    h.take_repaired(at(18.5), 20.0);
    assert_eq!((h.ships(20.0)[0].lon, h.ships(20.0)[0].heard), (18.001, 10.0));
}

#[test]
fn crystal_error_is_remembered() {
    let mut s = super::Store::default();
    let mut heard = |ppm| {
        s.shared.heard.lock().unwrap().ppm = ppm;
        s.remember_ppm();
        s.ppm
    };
    // Small drift is left alone, so the settings are not written all the time.
    assert_eq!([None, Some(-49.6), Some(-52.0), Some(-55.0), None].map(&mut heard), [None, Some(-50), Some(-50), Some(-55), Some(-55)]);
    s.stop();
    assert_eq!(s.ppm, Some(-55));
}
