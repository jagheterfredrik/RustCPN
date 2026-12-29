//! AIS framing: bit stuffing, end flag, checksum, bit order.

use super::msg;

/// CRC-16/X-25 over bytes in the order they were sent.
pub fn crc(data: &[u8]) -> u16 {
    !data.iter().fold(0xffff, |crc, &b| (0..8).fold(crc ^ b as u16, |c, _| if c & 1 == 1 { c >> 1 ^ 0x8408 } else { c >> 1 }))
}

/// What a bit completed.
#[derive(Debug, PartialEq)]
pub enum Event {
    None,
    /// The start flag of a message.
    Start,
    /// A message with a right checksum, which is left out. `repaired`: only
    /// after changing the least certain bits.
    Frame {
        data: Vec<u8>,
        repaired: bool,
    },
}

/// Picks messages out of a stream of bits.
#[derive(Default)]
pub struct Deframer {
    /// The last bits, newest lowest.
    recent: u32,
    frame: Vec<bool>,
    /// The message's bits as received, and how certain each decision was.
    raw: Vec<(bool, f32)>,
    ones: u32,
    reading: bool,
}

impl Deframer {
    /// Longest message: 5 slots of 256 bits.
    const LONGEST: usize = 5 * 256;
    /// Bits of the alternating training sequence looked at before the start
    /// flag, and how many may be wrong.
    const TRAINING: u32 = 10;
    const WRONG: u32 = 2;
    /// Decisions a repair may change, one or two at a time.
    const WEAKEST: usize = 8;

    /// Whether a message has started.
    pub fn reading(&self) -> bool {
        self.reading
    }

    pub fn reset(&mut self) {
        self.reading = false;
        self.recent = 0;
    }

    /// `certainty`: of the symbol this bit was read from.
    pub fn push(&mut self, bit: bool, certainty: f32) -> Event {
        self.recent = self.recent << 1 | bit as u32;
        // The flag cannot occur within a message, thanks to bit stuffing.
        if self.recent & 0xff == 0x7e {
            let frame = std::mem::take(&mut self.reading).then(|| {
                // The flag's 0 and six 1s are in the frame.
                self.frame.truncate(self.frame.len().saturating_sub(7));
                check(&self.frame).map(|data| (data, false)).or_else(|| Some((self.repair()?, true)))
            });
            if let Some(Some((data, repaired))) = frame {
                return Event::Frame { data, repaired };
            }
            let same = !(self.recent ^ self.recent >> 1) >> 8 & ((1 << (Self::TRAINING - 1)) - 1);
            if same.count_ones() <= Self::WRONG {
                self.reading = true;
                self.ones = 0;
                self.frame.clear();
                self.raw.clear();
                return Event::Start;
            }
        } else if self.reading {
            self.raw.push((bit, certainty));
            if bit {
                self.ones += 1;
                self.frame.push(true);
            } else {
                // A 0 after five 1s was stuffed in by the sender.
                if self.ones != 5 {
                    self.frame.push(false);
                }
                self.ones = 0;
            }
            if self.ones > 6 || self.frame.len() > Self::LONGEST {
                self.reading = false;
            }
        }
        Event::None
    }

    /// Tries the least certain decisions of a message whose checksum is wrong
    /// the other way. Only messages that have exactly the length of their type
    /// are tried: nearly all that fail are noise, and do not.
    fn repair(&self) -> Option<Vec<u8>> {
        let len = self.frame.len();
        // Bytes are sent least significant bit first; the type is the top six.
        let kind = self.frame.get(2..8)?.iter().rev().fold(0, |v, &bit| v << 1 | bit as u8);
        if !msg::lengths(kind).iter().any(|bits| bits + 16 == len) {
            return None;
        }
        // The last of these are the end flag's.
        let raw = &self.raw[..self.raw.len().checked_sub(7)?];
        // Where in `frame` each bit went, if it was not stuffed in.
        let (mut ones, mut at) = (0, 0);
        let place: Vec<Option<usize>> = raw
            .iter()
            .map(|&(bit, _)| {
                let stuffed = !bit && ones == 5;
                ones = if bit { ones + 1 } else { 0 };
                at += !stuffed as usize;
                (!stuffed).then(|| at - 1)
            })
            .collect();
        // What a wrong bit does to the checksum register depends only on how
        // far from the end it is, so a guess costs no more than a comparison.
        let mut change = vec![0; len];
        change.iter_mut().rev().fold(0x8408, |c, v| {
            *v = c;
            shift(c)
        });
        let wrong = register(&self.frame) ^ RIGHT;
        // Each bit is read from two symbols, so a wrong decision spoils the
        // bit it ends and the one two later.
        let mut weakest: Vec<usize> = (0..raw.len().saturating_sub(2)).collect();
        weakest.sort_unstable_by(|&a, &b| raw[a].1.total_cmp(&raw[b].1));
        weakest.truncate(Self::WEAKEST);
        let weakest: Vec<(usize, u16)> =
            weakest.iter().filter_map(|&k| Some((k, change.get(place[k]?)? ^ change.get(place[k + 2]?)?))).collect();
        let one = || weakest.iter().filter(|a| a.1 == wrong).map(|a| vec![a.0]);
        let two = || {
            let pairs = weakest.iter().enumerate().flat_map(|(i, a)| weakest[..i].iter().map(move |b| (a, b)));
            pairs.filter(|(a, b)| a.1 ^ b.1 == wrong).map(|(a, b)| vec![a.0, b.0])
        };
        // Two answers are none.
        let only = |mut found: Vec<Vec<usize>>| if found.len() == 1 { found.pop() } else { None };
        let flips = if one().next().is_some() { only(one().collect()) } else { only(two().collect()) }?;
        let mut bits: Vec<bool> = raw.iter().map(|r| r.0).collect();
        for k in flips {
            bits[k] = !bits[k];
            bits[k + 2] = !bits[k + 2];
        }
        // The change may have moved what counts as stuffed in.
        let frame = unstuff(bits.into_iter());
        if frame.len() == len { check(&frame) } else { None }
    }
}

/// Checksum register after `frame`, checksum included; `RIGHT` if it fits.
fn register(frame: &[bool]) -> u16 {
    frame.iter().fold(0xffff, |c, &bit| shift(c ^ bit as u16))
}
const RIGHT: u16 = 0xf0b8;

fn shift(c: u16) -> u16 {
    if c & 1 == 1 { c >> 1 ^ 0x8408 } else { c >> 1 }
}

/// Takes out the 0s that were stuffed in.
fn unstuff(bits: impl Iterator<Item = bool>) -> Vec<bool> {
    let mut ones = 0;
    bits.filter(|&bit| {
        let stuffed = !bit && ones == 5;
        ones = if bit { ones + 1 } else { 0 };
        !stuffed
    })
    .collect()
}

fn check(frame: &[bool]) -> Option<Vec<u8>> {
    if !frame.len().is_multiple_of(8) || frame.len() < 7 * 8 {
        return None;
    }
    // Bytes are sent least significant bit first.
    let mut bytes: Vec<u8> = frame.chunks(8).map(|b| b.iter().rev().fold(0, |v, &bit| v << 1 | bit as u8)).collect();
    let sent = u16::from_le_bytes([bytes[bytes.len() - 2], bytes[bytes.len() - 1]]);
    bytes.truncate(bytes.len() - 2);
    (crc(&bytes) == sent).then_some(bytes)
}

/// The bits to send for a message, from training sequence to end flag.
#[cfg(test)]
pub fn frame(data: &[u8]) -> Vec<bool> {
    let flag = [false, true, true, true, true, true, true, false];
    let mut out: Vec<bool> = (0..24).map(|i| i % 2 == 1).collect();
    out.extend(flag);
    let mut ones = 0;
    for byte in data.iter().copied().chain(crc(data).to_le_bytes()) {
        for i in 0..8 {
            let bit = byte >> i & 1 == 1;
            out.push(bit);
            ones = if bit { ones + 1 } else { 0 };
            if ones == 5 {
                out.push(false);
                ones = 0;
            }
        }
    }
    out.extend(flag);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_check_value() {
        assert_eq!(crc(b"123456789"), 0x906e);
    }

    #[test]
    fn frame_round_trip() {
        // All ones forces bit stuffing, also right at the end.
        for data in [vec![0xff; 21], (0..53).collect::<Vec<u8>>()] {
            let mut deframer = Deframer::default();
            let events: Vec<Event> = frame(&data).into_iter().map(|b| deframer.push(b, 1.0)).filter(|e| *e != Event::None).collect();
            assert_eq!(events, [Event::Start, Event::Frame { data, repaired: false }]);
        }
    }

    #[test]
    fn repair_changes_only_uncertain_bits() {
        let data: Vec<u8> = std::iter::once(1 << 2).chain((1..21).map(|i| i * 11)).collect();
        // Wrong decisions `at` each spoil two bits.
        let receive = |at: &[usize], certainty: f32| {
            let mut bits: Vec<(bool, f32)> = frame(&data).into_iter().map(|b| (b, 1.0)).collect();
            for &k in at {
                bits[k].0 ^= true;
                bits[k + 2].0 ^= true;
                bits[k].1 = certainty;
            }
            let mut deframer = Deframer::default();
            bits.into_iter().map(|(b, c)| deframer.push(b, c)).find(|e| matches!(e, Event::Frame { .. }))
        };
        assert_eq!(receive(&[], 0.1), Some(Event::Frame { data: data.clone(), repaired: false }));
        for at in [&[80][..], &[60, 150], &[100, 102]] {
            assert_eq!(receive(at, 0.1), Some(Event::Frame { data: data.clone(), repaired: true }), "{at:?}");
        }
        // Three are too many, and so is one that seemed certain.
        assert_eq!(receive(&[60, 100, 150], 0.1), None);
        assert_eq!(receive(&[150], 2.0), None);
    }
}
