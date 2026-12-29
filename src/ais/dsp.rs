//! From wideband samples to message bits.
//!
//! 1536 kHz → low-pass, ÷8 → 192 kHz → per channel: shift to 0 Hz, channel
//! filter, ÷4 → 48 kHz → remove each transmission's own frequency error →
//! matched filter → phase tracking → bits.
//!
//! AIS (GMSK, index 0.5) turns the carrier a quarter turn forwards or back per
//! bit. Turned back a quarter turn per bit, the signal just points one way or
//! the opposite: that way is averaged over many bits, and each bit is read
//! against it. This hears much weaker signals than reading frequencies does.

use super::receiver::{Channel, Packet};
use super::{hdlc, msg};
pub use num_complex::Complex32 as C32;
use std::collections::VecDeque;
use std::f32::consts::{PI, TAU};

const WIDE_RATE: f32 = 192_000.0;
const RATE: f32 = 48_000.0;
/// Samples per symbol at `RATE` (AIS sends 9600 bits/s).
const SPS: usize = 5;
/// The frequency error is measured over this many samples, 11 ms...
const WINDOW: usize = 512;
/// ...again every this many.
const HOP: usize = 256;
/// Largest frequency error looked for, in Hz, on top of the crystal's.
pub const MAX_ERROR: f32 = 1_800.0;
/// How slowly the tracked phase follows the signal: the weight kept per
/// symbol, while waiting for a message and during one.
const HOLD: [f32; 2] = [0.75, 0.86];
/// Symbols to look ahead before deciding one.
const LAG: usize = 4;
/// Matched filter: one half, as it is symmetrical, the middle last.
const MATCHED: [f32; 4] = [0.75, 1.0, 1.0, 1.0];

/// Low-pass FIR filter that keeps every `factor`-th output.
pub struct Decimator {
    taps: Vec<f32>,
    /// Samples not used up yet, real and imaginary parts apart: that is
    /// fastest.
    re: Vec<f32>,
    im: Vec<f32>,
    factor: usize,
}

impl Decimator {
    /// `len` is a multiple of 8. `cutoff` is the half-amplitude frequency as a fraction of the input rate.
    pub fn new(factor: usize, len: usize, cutoff: f32) -> Self {
        assert!(len.is_multiple_of(8));
        let mid = (len - 1) as f32 / 2.0;
        let mut taps: Vec<f32> = (0..len)
            .map(|i| {
                let t = i as f32 - mid;
                let sinc = if t == 0.0 { 2.0 * cutoff } else { (TAU * cutoff * t).sin() / (PI * t) };
                let w = TAU * i as f32 / (len - 1) as f32;
                sinc * (0.42 - 0.5 * w.cos() + 0.08 * (2.0 * w).cos())
            })
            .collect();
        let sum: f32 = taps.iter().sum();
        taps.iter_mut().for_each(|t| *t /= sum);
        Self { taps, re: Vec::new(), im: Vec::new(), factor }
    }

    pub fn run(&mut self, input: impl Iterator<Item = C32>, out: &mut Vec<C32>) {
        for x in input {
            self.re.push(x.re);
            self.im.push(x.im);
        }
        let mut at = 0;
        while at + self.taps.len().max(self.factor) <= self.re.len() {
            out.push(C32::new(dot(&self.re[at..], &self.taps), dot(&self.im[at..], &self.taps)));
            at += self.factor;
        }
        self.re.drain(..at);
        self.im.drain(..at);
    }
}

/// In eight running sums, which the compiler turns into vector code.
fn dot(x: &[f32], taps: &[f32]) -> f32 {
    let mut sums = [0.0f32; 8];
    for (x, t) in x.as_chunks::<8>().0.iter().zip(taps.as_chunks::<8>().0) {
        for k in 0..8 {
            sums[k] += x[k] * t[k];
        }
    }
    sums.iter().sum()
}

/// Receiver for one channel.
pub struct ChannelRx {
    channel: Channel,
    /// The channel's place in the wideband signal, and the crystal error
    /// corrected for, in Hz.
    nominal_hz: f32,
    error_hz: f32,
    osc: C32,
    step: C32,
    filter: Decimator,
    /// Channel samples at `RATE` from the start of the next hop.
    samples: Vec<C32>,
    carrier: CarrierFinder,
    /// Frequency error and clarity in the last windows that cover a hop.
    recent: VecDeque<(f32, f32)>,
    /// Removes the frequency error.
    turn: C32,
    matched: [C32; 2 * MATCHED.len() - 1],
    /// One per sampling instant within a symbol; the right one is not known.
    trackers: [Tracker; SPS],
    /// A repaired message, and the `count` until which a whole one replaces it.
    repaired: Option<(Packet, u64)>,
    /// Samples decoded, and their summed frequency error.
    count: u64,
    error_sum: f64,
    /// Summed turn from each sample to the next.
    turned: [f64; 2],
    last: C32,
}

impl ChannelRx {
    pub fn new(channel: Channel, nominal_hz: f32, error_hz: f32) -> Self {
        Self {
            channel,
            nominal_hz,
            error_hz,
            osc: C32::new(1.0, 0.0),
            step: step(nominal_hz + error_hz, WIDE_RATE),
            filter: Decimator::new(4, 48, 9_500.0 / WIDE_RATE),
            samples: Vec::new(),
            carrier: CarrierFinder::new(),
            recent: VecDeque::new(),
            turn: C32::new(1.0, 0.0),
            matched: Default::default(),
            trackers: Default::default(),
            repaired: None,
            count: 0,
            error_sum: 0.0,
            turned: [0.0; 2],
            last: C32::default(),
        }
    }

    pub fn error_hz(&self) -> f32 {
        self.error_hz
    }

    /// Moves towards a message's measured crystal error: all the way if `share`
    /// is 1. Small steps do not disturb a message being received.
    pub fn follow(&mut self, measured_hz: f32, share: f32) {
        self.error_hz += share * (measured_hz - self.error_hz);
        self.step = step(self.nominal_hz + self.error_hz, WIDE_RATE);
    }

    pub fn push(&mut self, wide: &[C32], out: &mut Vec<Packet>) {
        let shifted = wide.iter().map(|x| {
            let y = x * self.osc;
            self.osc *= self.step;
            y
        });
        self.filter.run(shifted, &mut self.samples);
        // Rounding errors would slowly change the oscillator's amplitude.
        self.osc /= self.osc.norm();
        let mut at = 0;
        while at + WINDOW <= self.samples.len() {
            self.hop(at, out);
            at += HOP;
        }
        self.samples.drain(..at);
    }

    /// Decodes `HOP` samples from `at`.
    fn hop(&mut self, at: usize, out: &mut Vec<Packet>) {
        // Of the windows that cover this hop, the one with the clearest
        // carrier: near either end of a message some hold mostly noise.
        self.recent.push_back(self.carrier.find(&self.samples[at..at + WINDOW]));
        if self.recent.len() > WINDOW / HOP {
            self.recent.pop_front();
        }
        let error = self.recent.iter().max_by(|a, b| a.1.total_cmp(&b.1)).map_or(0.0, |r| r.0);
        let back = step(error, RATE);
        for i in at..at + HOP {
            let y = self.samples[i];
            self.count += 1;
            self.error_sum += error as f64;
            let turn = y * self.last.conj();
            self.turned = [self.turned[0] + turn.re as f64, self.turned[1] + turn.im as f64];
            self.last = y;
            self.turn *= back;
            self.matched.rotate_left(1);
            const LAST: usize = 2 * MATCHED.len() - 2;
            self.matched[LAST] = y * self.turn;
            let m = &self.matched;
            let sum = (0..LAST / 2).fold(m[LAST / 2] * MATCHED[LAST / 2], |s, k| s + (m[k] + m[LAST - k]) * MATCHED[k]);
            let t = &mut self.trackers[(self.count % SPS as u64) as usize];
            match t.push(sum) {
                hdlc::Event::None => {}
                hdlc::Event::Start => {
                    t.start = (self.count, self.error_sum);
                    t.turned = self.turned;
                }
                hdlc::Event::Frame { data, repaired } if msg::plausible(&data) => {
                    let n = (self.count - t.start.0) as f64;
                    // Bits read the same with the frequency half a symbol rate
                    // off. The average turn is rough but tells which it is.
                    let error = ((self.error_sum - t.start.1) / n) as f32;
                    let rough = (self.turned[1] - t.turned[1]).atan2(self.turned[0] - t.turned[0]) as f32 * RATE / TAU;
                    let error = error + ((rough - error) / 4_800.0).round() * 4_800.0;
                    let packet = Packet { channel: self.channel, data, repaired, offset_hz: self.error_hz + error };
                    if !repaired {
                        self.done(packet, out);
                    } else if self.repaired.is_none() {
                        // The others are about to finish the same message, and
                        // may have it whole.
                        self.repaired = Some((packet, self.count + SPS as u64));
                    }
                }
                hdlc::Event::Frame { .. } => {}
            }
            if let Some((packet, _)) = self.repaired.take_if(|r| r.1 <= self.count) {
                self.done(packet, out);
            }
        }
        self.turn /= self.turn.norm();
    }

    fn done(&mut self, packet: Packet, out: &mut Vec<Packet>) {
        out.push(packet);
        self.repaired = None;
        // The other trackers would only give the same message again.
        self.trackers.iter_mut().for_each(|t| t.frames.reset());
    }
}

/// Reads bits off the phase at one sampling instant per symbol.
#[derive(Default)]
struct Tracker {
    /// Quarter turns to take back.
    quarter: u8,
    /// The way the signal points, or the opposite.
    way: C32,
    /// The last symbols, newest last.
    last: [C32; LAG + 1],
    /// Which way the last two symbols decided pointed, newest first.
    sides: [bool; 2],
    frames: hdlc::Deframer,
    /// The channel's `count`, `error_sum` and `turned` at the message's
    /// start.
    start: (u64, f64),
    turned: [f64; 2],
}

impl Tracker {
    fn push(&mut self, x: C32) -> hdlc::Event {
        let x = match self.quarter {
            0 => x,
            1 => C32::new(x.im, -x.re),
            2 => -x,
            _ => C32::new(-x.im, x.re),
        };
        self.quarter = (self.quarter + 1) % 4;
        let along = |a: C32, b: C32| a.re * b.re + a.im * b.im;
        let hold = HOLD[self.frames.reading() as usize];
        let side = if along(x, self.way) >= 0.0 { 1.0 } else { -1.0 };
        self.way = self.way * hold + x * (side * (1.0 - hold));
        self.last.rotate_left(1);
        self.last[LAG] = x;
        // A quarter turn the same way as the one before is a 1 (NRZI). Over
        // two symbols that is no turn at all here, a change of way a half.
        let side = along(self.last[0], self.way);
        let certainty = side * side / self.way.norm_sqr().max(1e-20);
        let side = side > 0.0;
        let bit = side == self.sides[1];
        self.sides = [side, self.sides[0]];
        self.frames.push(bit, certainty)
    }
}

/// Finds a transmission's exact frequency. Squaring the signal takes most of
/// the message out of it and leaves two lines, 9600 Hz apart around twice the
/// carrier.
struct CarrierFinder {
    fft: Fft,
    size: Vec<f32>,
}

impl CarrierFinder {
    const BIN: f32 = RATE / WINDOW as f32;
    /// From twice the carrier to either line, in bins.
    const LINE: f32 = 4_800.0 / Self::BIN;

    fn new() -> Self {
        Self { fft: Fft::new(WINDOW), size: vec![0.0; WINDOW] }
    }

    /// Frequency error in Hz, and how clearly the lines stand out.
    fn find(&mut self, x: &[C32]) -> (f32, f32) {
        let spectrum = self.fft.run(x.iter().map(|&x| x * x));
        for (s, v) in self.size.iter_mut().zip(spectrum) {
            *s = v.norm_sqr().sqrt();
        }
        let size = |k: i32| self.size[k.rem_euclid(WINDOW as i32) as usize];
        // The top of the line near bin `k`, by a parabola: its height and place.
        let top = |k: i32| {
            let (a, b, c) = (size(k - 1), size(k), size(k + 1));
            let bend = a - 2.0 * b + c;
            let d = if bend < 0.0 { (0.5 * (a - c) / bend).clamp(-0.5, 0.5) } else { 0.0 };
            (b, k as f32 + d)
        };
        let most = (2.0 * MAX_ERROR / Self::BIN) as i32;
        let low = -Self::LINE.round() as i32;
        let (mut best, mut at) = (-1.0, (0, 0));
        for k in low - most..=low + most {
            // The distance between them is not a whole number of bins.
            let far = k + (2.0 * Self::LINE) as i32;
            let far = if size(far + 1) > size(far) { far + 1 } else { far };
            let both = size(k) + size(far);
            if both > best {
                (best, at) = (both, (k, far));
            }
        }
        let ((ha, a), (hb, b)) = (top(at.0), top(at.1));
        let twice = ((a + Self::LINE) * ha + (b - Self::LINE) * hb) / (ha + hb).max(1e-20);
        let clarity = best / self.size.iter().sum::<f32>().max(1e-20);
        (twice * Self::BIN / 2.0, clarity)
    }
}

/// Fast Fourier transform of a power-of-two length.
struct Fft {
    twiddles: Vec<C32>,
    data: Vec<C32>,
}

impl Fft {
    fn new(len: usize) -> Self {
        let twiddles = (0..len / 2).map(|k| C32::from_polar(1.0, -TAU * k as f32 / len as f32)).collect();
        Self { twiddles, data: vec![C32::default(); len] }
    }

    fn run(&mut self, x: impl Iterator<Item = C32>) -> &[C32] {
        let len = self.data.len();
        let shift = usize::BITS - len.trailing_zeros();
        for (i, x) in x.take(len).enumerate() {
            self.data[i.reverse_bits() >> shift] = x;
        }
        let mut half = 1;
        while half < len {
            let stride = len / 2 / half;
            for block in self.data.chunks_exact_mut(2 * half) {
                let (a, b) = block.split_at_mut(half);
                for (k, (a, b)) in a.iter_mut().zip(b).enumerate() {
                    let t = *b * self.twiddles[k * stride];
                    *b = *a - t;
                    *a += t;
                }
            }
            half *= 2;
        }
        &self.data
    }
}

/// Oscillator step that moves `hz` to 0.
fn step(hz: f32, rate: f32) -> C32 {
    C32::from_polar(1.0, -TAU * hz / rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_of_a_tone() {
        let mut fft = Fft::new(64);
        let out = fft.run((0..64).map(|i| C32::from_polar(1.0, TAU * 5.0 * i as f32 / 64.0)));
        for (k, v) in out.iter().enumerate() {
            assert!((v.norm() - if k == 5 { 64.0 } else { 0.0 }).abs() < 1e-3, "bin {k}: {v}");
        }
    }
}
