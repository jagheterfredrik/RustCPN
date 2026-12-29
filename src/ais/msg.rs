//! AIS message contents (ITU-R M.1371).

/// What a message says about one station. Unavailable values are `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub kind: u8,
    pub mmsi: u32,
    /// Degrees east and north, WGS 84.
    pub position: Option<(f64, f64)>,
    /// Speed over ground in knots.
    pub sog: Option<f32>,
    /// Course over ground in degrees true.
    pub cog: Option<f32>,
    /// Heading in degrees true.
    pub heading: Option<u16>,
    /// Navigational status, 0 to 15.
    pub status: Option<u8>,
    pub name: Option<String>,
    pub callsign: Option<String>,
    pub ship_type: Option<u8>,
    pub destination: Option<String>,
    /// Length and beam in metres.
    pub size: Option<(u16, u16)>,
}

struct Bits<'a>(&'a [u8]);

impl Bits<'_> {
    fn len(&self) -> usize {
        self.0.len() * 8
    }

    /// Bits past the end read as 0.
    fn u(&self, start: usize, len: usize) -> u32 {
        (start..start + len).fold(0, |v, i| v << 1 | self.0.get(i / 8).map_or(0, |b| b >> (7 - i % 8) & 1) as u32)
    }

    fn i(&self, start: usize, len: usize) -> i32 {
        (self.u(start, len) << (32 - len)) as i32 >> (32 - len)
    }

    /// Length and beam, sent as distances from the antenna.
    fn size(&self, start: usize) -> Option<(u16, u16)> {
        let (l, w) = (self.u(start, 9) + self.u(start + 9, 9), self.u(start + 18, 6) + self.u(start + 24, 6));
        (l > 0 && w > 0).then_some((l as u16, w as u16))
    }

    fn text(&self, start: usize, chars: usize) -> Option<String> {
        let s: String = (0..chars)
            .map(|c| self.u(start + c * 6, 6) as u8)
            .map(|v| if v < 32 { v + 64 } else { v } as char)
            .take_while(|&c| c != '@')
            .collect();
        let s = s.trim_end();
        (!s.is_empty()).then(|| s.to_string())
    }

    /// Longitude at `start`, 28 bits, then latitude, 27 bits.
    fn position(&self, start: usize) -> Option<(f64, f64)> {
        let (lon, lat) = (self.i(start, 28) as f64 / 600_000.0, self.i(start + 28, 27) as f64 / 600_000.0);
        (lon.abs() <= 180.0 && lat.abs() <= 90.0).then_some((lon, lat))
    }

    fn sog(&self, start: usize) -> Option<f32> {
        Some(self.u(start, 10)).filter(|&v| v < 1023).map(|v| v as f32 / 10.0)
    }

    fn cog(&self, start: usize) -> Option<f32> {
        Some(self.u(start, 12)).filter(|&v| v < 3600).map(|v| v as f32 / 10.0)
    }

    fn heading(&self, start: usize) -> Option<u16> {
        Some(self.u(start, 9) as u16).filter(|&v| v < 360)
    }
}

/// Exact lengths in bits of the message types that always have the same.
pub fn lengths(kind: u8) -> &'static [usize] {
    match kind {
        1..=4 | 9 | 11 | 18 => &[168],
        5 => &[424],
        19 => &[312],
        24 => &[160, 168],
        27 => &[96, 168],
        _ => &[],
    }
}

/// Whether the type is known and the length right for it: noise that passes
/// the 16-bit checksum by chance rarely does.
pub fn plausible(data: &[u8]) -> bool {
    let b = Bits(data);
    if !(1..=999_999_999).contains(&b.u(8, 30)) {
        return false;
    }
    match lengths(b.u(0, 6) as u8) {
        [] => matches!(b.u(0, 6), 6..=8 | 10 | 12..=17 | 20..=23 | 25 | 26),
        lengths => lengths.contains(&b.len()),
    }
}

/// Whether chance is all but ruled out: `plausible` checks these types'
/// exact length.
pub fn certain(data: &[u8]) -> bool {
    matches!(data[0] >> 2, 1..=5 | 9 | 11 | 18 | 19)
}

/// Reads the message types that make up a traffic picture. Others give just
/// their type and sender.
pub fn parse(data: &[u8]) -> Report {
    let b = Bits(data);
    let mut r = Report { kind: b.u(0, 6) as u8, mmsi: b.u(8, 30), ..Default::default() };
    let ship_type = |start| Some(b.u(start, 8) as u8).filter(|&t| t != 0);
    match r.kind {
        // Class A position.
        1..=3 => {
            r.status = Some(b.u(38, 4) as u8);
            r.sog = b.sog(50);
            r.position = b.position(61);
            r.cog = b.cog(116);
            r.heading = b.heading(128);
        }
        // Base station.
        4 | 11 => r.position = b.position(79),
        // Class A name and voyage.
        5 => {
            r.callsign = b.text(70, 7);
            r.name = b.text(112, 20);
            r.ship_type = ship_type(232);
            r.size = b.size(240);
            r.destination = b.text(302, 20);
        }
        // Class B position, 19 with name.
        18 | 19 => {
            r.sog = b.sog(46);
            r.position = b.position(57);
            r.cog = b.cog(112);
            r.heading = b.heading(124);
            if r.kind == 19 {
                r.name = b.text(143, 20);
                r.ship_type = ship_type(263);
                r.size = b.size(271);
            }
        }
        // Buoys and other marks.
        21 => {
            r.name = b.text(43, 20);
            r.position = b.position(164);
        }
        // Class B name (part 0) and details (part 1).
        24 if b.u(38, 2) == 0 => r.name = b.text(40, 20),
        24 if b.u(38, 2) == 1 => {
            r.ship_type = ship_type(40);
            r.callsign = b.text(90, 7);
            r.size = b.size(132);
        }
        _ => {}
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unarmour(s: &str) -> Vec<u8> {
        let bits: Vec<u8> =
            s.bytes().map(|c| if c >= 96 { c - 56 } else { c - 48 }).flat_map(|v| (0..6).rev().map(move |i| v >> i & 1)).collect();
        bits.as_chunks::<8>().0.iter().map(|b| b.iter().fold(0, |v, &x| v << 1 | x)).collect()
    }

    /// The example sentence from the gpsd project's AIVDM description.
    #[test]
    fn published_position_report() {
        let data = unarmour("177KQJ5000G?tO`K>RA1wUbN0TKH");
        assert!(plausible(&data));
        let r = parse(&data);
        assert_eq!((r.kind, r.mmsi, r.status), (1, 477_553_000, Some(5)));
        assert_eq!((r.sog, r.cog, r.heading), (Some(0.0), Some(51.0), Some(181)));
        let (lon, lat) = r.position.unwrap();
        assert!((lon + 122.345832).abs() < 1e-5 && (lat - 47.582833).abs() < 1e-5);
    }
}
