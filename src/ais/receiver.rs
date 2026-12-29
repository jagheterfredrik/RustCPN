//! Raw samples in, AIS messages out, both channels at once. No I/O here, so it
//! runs on a live dongle, a recording or synthetic samples alike.

use super::dsp;

/// Tuning frequency: midway between the two AIS channels, which keeps the
/// dongle's DC spike 25 kHz away from both.
pub const CENTRE_HZ: u64 = 162_000_000;
/// Samples per second from the dongle: 160 per symbol, 5 after decimation.
pub const SAMPLE_RATE: u32 = 1_536_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    /// 161.975 MHz (AIS 1, VHF 87B).
    A,
    /// 162.025 MHz (AIS 2, VHF 88B).
    B,
}

/// One message that passed its checksum.
#[derive(Clone, Debug)]
pub struct Packet {
    #[cfg_attr(not(test), allow(dead_code))]
    pub channel: Channel,
    /// Message bytes, without the checksum.
    pub data: Vec<u8>,
    /// Whether it needed its least certain bits changed to pass: a little less
    /// sure than others.
    pub repaired: bool,
    /// How far off the channel centre it was, in Hz: nearly all of it is the
    /// dongle's crystal error.
    pub offset_hz: f32,
}

/// Crystal errors to look for, in ppm from the likeliest one. Cheap dongles
/// can be off by more than a channel filter's width.
const SEARCH_STEP: f32 = 20.0;
const SEARCH_MAX: f32 = 110.0;
const SECOND: u64 = SAMPLE_RATE as u64;
/// Looking everywhere takes several times the work of just listening. It is
/// done all of the first minute if nothing is known, else, while no message
/// comes, for this long...
const SEARCH_FOR: u64 = 10 * SECOND;
/// ...out of this long.
const SEARCH_EVERY: u64 = 60 * SECOND;
/// No message for this long may mean the known error is no longer right.
const LOST: u64 = 120 * SECOND;

/// What the crystal error in use comes from.
#[derive(Clone, Copy, PartialEq)]
enum Error {
    Unknown,
    /// Given at the start.
    Expected,
    /// Messages came through with it.
    Heard,
}

/// Both channels, from one stream of samples.
///
/// It looks for the dongle's crystal error by listening at several offsets at
/// once until a message comes through, then follows it as the dongle warms up.
pub struct Receiver {
    front: dsp::Decimator,
    /// Channels A and B at the likeliest crystal error, then, while searching,
    /// at others.
    pairs: Vec<[dsp::ChannelRx; 2]>,
    error: Error,
    /// Samples since the last message, or the start.
    since_packet: u64,
    wide: Vec<dsp::C32>,
}

fn pair(ppm: f32) -> [dsp::ChannelRx; 2] {
    let error = CENTRE_HZ as f32 * ppm * 1e-6;
    [dsp::ChannelRx::new(Channel::A, -25_000.0, error), dsp::ChannelRx::new(Channel::B, 25_000.0, error)]
}

impl Receiver {
    /// `ppm`: the crystal error, as far as it is known.
    pub fn new(ppm: Option<f32>) -> Self {
        let front = dsp::Decimator::new(8, 32, 60_000.0 / SAMPLE_RATE as f32);
        let error = if ppm.is_some() { Error::Expected } else { Error::Unknown };
        Self { front, pairs: vec![pair(ppm.unwrap_or(0.0))], error, since_packet: 0, wide: Vec::new() }
    }

    /// The crystal error in ppm, once a message came through.
    pub fn ppm(&self) -> Option<f32> {
        (self.error == Error::Heard).then(|| self.likeliest())
    }

    fn likeliest(&self) -> f32 {
        self.pairs[0][0].error_hz() / CENTRE_HZ as f32 * 1e6
    }

    /// Whether to listen at other crystal errors now.
    fn search_now(&self) -> bool {
        let t = self.since_packet;
        let burst = t % SEARCH_EVERY < SEARCH_FOR;
        match self.error {
            Error::Unknown => t < SEARCH_EVERY || burst,
            Error::Expected => burst,
            Error::Heard => t >= LOST && burst,
        }
    }

    /// Feeds interleaved unsigned 8-bit I/Q, any whole number of pairs.
    pub fn push(&mut self, iq: &[u8], out: &mut Vec<Packet>) {
        self.wide.clear();
        let samples = iq.as_chunks::<2>().0.iter().map(|s| dsp::C32::new((s[0] as f32 - 127.5) / 127.5, (s[1] as f32 - 127.5) / 127.5));
        self.front.run(samples, &mut self.wide);
        if !self.search_now() {
            self.pairs.truncate(1);
        } else if self.pairs.len() == 1 {
            let likeliest = self.likeliest();
            let others = (-10..=10).filter(|&i| i != 0).map(|i| likeliest + i as f32 * SEARCH_STEP);
            self.pairs.extend(others.filter(|ppm| ppm.abs() <= SEARCH_MAX).map(pair));
        }
        // The pair that hears most, then the one closest to the signal.
        let mut best: Option<(usize, f32, Vec<Packet>)> = None;
        for (i, pair) in self.pairs.iter_mut().enumerate() {
            let mut got = Vec::new();
            let error = pair[0].error_hz();
            pair.iter_mut().for_each(|c| c.push(&self.wide, &mut got));
            // At a crystal error that is only a guess, take just messages that
            // surely are: a wrong one here would lose all that follow.
            if i != 0 || self.error == Error::Unknown {
                got.retain(|p: &Packet| !p.repaired && super::msg::certain(&p.data) && (p.offset_hz - error).abs() <= dsp::MAX_ERROR);
            }
            let Some(first) = got.first() else { continue };
            let off = (first.offset_hz - error).abs();
            if best.as_ref().is_none_or(|(_, o, b)| got.len() > b.len() || got.len() == b.len() && off < *o) {
                best = Some((i, off, got));
            }
        }
        self.since_packet += iq.len() as u64 / 2;
        if let Some((i, _, got)) = best {
            // The guesses only come near.
            let guess = i != 0 || self.error == Error::Unknown;
            self.since_packet = 0;
            self.error = Error::Heard;
            self.pairs.swap(0, i);
            self.pairs.truncate(1);
            for (n, p) in got.iter().enumerate() {
                let share = if guess && n == 0 { 1.0 } else { 0.1 };
                self.pairs[0].iter_mut().for_each(|c| c.follow(p.offset_hz, share));
            }
            out.extend(got);
        }
    }

    /// Pushes half a second of silence through, to get out messages still
    /// waiting for later samples. For the end of a recording.
    pub fn flush(&mut self, out: &mut Vec<Packet>) {
        self.push(&vec![127; SAMPLE_RATE as usize], out);
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;

    /// Seconds out of the 60 from `minute` on that the search runs.
    fn searched(rx: &mut Receiver, minute: u64) -> usize {
        (minute * 60..minute * 60 + 60)
            .filter(|t| {
                rx.since_packet = t * SECOND;
                rx.search_now()
            })
            .count()
    }

    #[test]
    fn silence_is_cheap() {
        let mut rx = Receiver::new(None);
        assert_eq!([0, 1, 9].map(|m| searched(&mut rx, m)), [60, 10, 10]);
        let mut rx = Receiver::new(Some(-50.0));
        assert_eq!([0, 1, 9].map(|m| searched(&mut rx, m)), [10, 10, 10]);
        rx.error = Error::Heard;
        assert_eq!([0, 1, 2, 9].map(|m| searched(&mut rx, m)), [0, 0, 10, 10]);
    }
}
