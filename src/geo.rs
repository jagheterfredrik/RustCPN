//! Coordinate formatting/parsing and great-circle helpers.

const EARTH_NM: f64 = 3440.065;

/// `59°21.003'N 018°43.210'E`
pub fn fmt_pos(lat: f64, lon: f64) -> String {
    format!("{} {}", fmt_deg(lat, 2, 'N', 'S'), fmt_deg(lon, 3, 'E', 'W'))
}

pub fn fmt_deg(v: f64, width: usize, pos: char, neg: char) -> String {
    let a = v.abs();
    let mut d = a.trunc();
    let mut m = (a.fract() * 60.0 * 1000.0).round() / 1000.0;
    if m >= 60.0 {
        d += 1.0;
        m -= 60.0;
    }
    format!("{:0width$}°{:06.3}'{}", d as i64, m, if v >= 0.0 { pos } else { neg })
}

/// Parses a position typed by a person, latitude first:
/// `59.35 18.72`, `59.35, 18.72`, `59°21.0'N 18°43.2'E`, `59 21.0 N 018 43.2 E`,
/// `N59°21.0 E018°43.2`. With N/S/E/W letters the order may be swapped.
pub fn parse_pos(s: &str) -> Option<(f64, f64)> {
    // Tokenise into numbers and hemisphere letters.
    let mut toks: Vec<Tok> = Vec::new();
    let mut num = String::new();
    let flush = |num: &mut String, toks: &mut Vec<Tok>| -> Option<()> {
        if !num.is_empty() {
            toks.push(Tok::Num(num.replace(',', ".").parse().ok()?));
            num.clear();
        }
        Some(())
    };
    let chars: Vec<char> = s.trim().chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '0'..='9' | '.' => num.push(c),
            '-' if num.is_empty() => num.push(c),
            // A comma between digits is a decimal comma only if no '.' was seen
            // and it isn't followed by a space ("59,35 18,72").
            ',' if !num.is_empty()
                && !num.contains('.')
                && chars.get(i + 1).is_some_and(|n| n.is_ascii_digit())
                && s.contains(' ') =>
            {
                num.push('.')
            }
            'N' | 'S' | 'E' | 'W' | 'n' | 's' | 'e' | 'w' | 'Ö' | 'ö' | 'V' | 'v' => {
                flush(&mut num, &mut toks)?;
                toks.push(Tok::Hemi(match c.to_ascii_uppercase() {
                    'Ö' | 'ö' => 'E',
                    'V' | 'v' => 'W',
                    h => h,
                }));
            }
            ' ' | '\t' | ',' | ';' | '°' | '\'' | '′' | '"' | '″' | '/' => flush(&mut num, &mut toks)?,
            _ => return None,
        }
    }
    flush(&mut num, &mut toks)?;

    // Group: numbers accumulate into a coordinate until a hemisphere letter
    // (before or after) closes it, or until two coordinates are needed.
    let mut coords: Vec<(Vec<f64>, Option<char>)> = Vec::new();
    let mut cur: (Vec<f64>, Option<char>) = (Vec::new(), None);
    let has_hemi = toks.iter().any(|t| matches!(t, Tok::Hemi(_)));
    for t in &toks {
        match *t {
            Tok::Num(v) => cur.0.push(v),
            Tok::Hemi(h) => {
                if cur.0.is_empty() {
                    // Prefix form: N59 21.0
                    if cur.1.is_some() {
                        return None;
                    }
                    cur.1 = Some(h);
                } else if cur.1.is_none() {
                    cur.1 = Some(h);
                    coords.push(std::mem::take(&mut cur));
                } else {
                    // Prefix hemisphere followed by numbers, then a new prefix.
                    coords.push(std::mem::take(&mut cur));
                    cur.1 = Some(h);
                }
            }
        }
    }
    if !cur.0.is_empty() {
        coords.push(cur);
    }
    if !has_hemi {
        // No letters: split the numbers evenly (1+1, 2+2 or 3+3 parts).
        let nums: Vec<f64> = coords.into_iter().flat_map(|c| c.0).collect();
        if nums.len() % 2 != 0 || nums.is_empty() || nums.len() > 6 {
            return None;
        }
        let h = nums.len() / 2;
        coords = vec![(nums[..h].to_vec(), Some('N')), (nums[h..].to_vec(), Some('E'))];
    }
    if coords.len() != 2 {
        return None;
    }
    let mut lat = None;
    let mut lon = None;
    for (i, (parts, h)) in coords.iter().enumerate() {
        let mut v = dms(parts)?;
        let h = h.unwrap_or(if i == 0 { 'N' } else { 'E' });
        if h == 'S' || h == 'W' {
            v = -v;
        }
        match h {
            'N' | 'S' if lat.is_none() => lat = Some(v),
            'E' | 'W' if lon.is_none() => lon = Some(v),
            _ => return None,
        }
    }
    let (lat, lon) = (lat?, lon?);
    (lat.abs() <= 85.0 && lon.abs() <= 180.0).then_some((lat, lon))
}

enum Tok {
    Num(f64),
    Hemi(char),
}

fn dms(p: &[f64]) -> Option<f64> {
    let sign = if p.first()? < &0.0 { -1.0 } else { 1.0 };
    let d = p[0].abs();
    let v = match p.len() {
        1 => d,
        2 if p[1] < 60.0 && d.fract() == 0.0 => d + p[1] / 60.0,
        3 if p[1] < 60.0 && p[2] < 60.0 && d.fract() == 0.0 && p[1].fract() == 0.0 => d + p[1] / 60.0 + p[2] / 3600.0,
        _ => return None,
    };
    Some(sign * v)
}

/// Great-circle distance in nautical miles.
pub fn distance_nm(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, lo1, la2, lo2) = (a.0.to_radians(), a.1.to_radians(), b.0.to_radians(), b.1.to_radians());
    let h = ((la2 - la1) / 2.0).sin().powi(2) + la1.cos() * la2.cos() * ((lo2 - lo1) / 2.0).sin().powi(2);
    2.0 * EARTH_NM * h.sqrt().asin()
}

/// Initial true bearing from `a` to `b` in degrees, 0..360. Points are (lat, lon).
pub fn bearing(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, lo1, la2, lo2) = (a.0.to_radians(), a.1.to_radians(), b.0.to_radians(), b.1.to_radians());
    let y = (lo2 - lo1).sin() * la2.cos();
    let x = la1.cos() * la2.sin() - la1.sin() * la2.cos() * (lo2 - lo1).cos();
    (y.atan2(x).to_degrees() + 360.0) % 360.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Option<(f64, f64)>, b: (f64, f64)) {
        let a = a.expect("parse");
        assert!((a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6, "{a:?} != {b:?}");
    }

    #[test]
    fn parses() {
        close(parse_pos("59.35 18.72"), (59.35, 18.72));
        close(parse_pos("59.35, 18.72"), (59.35, 18.72));
        close(parse_pos("59,35 18,72"), (59.35, 18.72));
        close(parse_pos("59°21.0'N 18°43.2'E"), (59.35, 18.72));
        close(parse_pos("59 21.0 N 018 43.2 E"), (59.35, 18.72));
        close(parse_pos("N59°21.0 E018°43.2"), (59.35, 18.72));
        close(parse_pos("18°43.2'E 59°21.0'N"), (59.35, 18.72));
        close(parse_pos("59 21 18 43.2"), (59.35, 18.72));
        assert!(parse_pos("Sandhamn").is_none());
        assert!(parse_pos("59").is_none());
        let s = fmt_pos(59.35, 18.72);
        close(parse_pos(&s), (59.35, 18.72));
    }

    #[test]
    fn distance() {
        // One minute of latitude is one nautical mile.
        let d = distance_nm((59.0, 18.0), (59.0 + 1.0 / 60.0, 18.0));
        assert!((d - 1.0).abs() < 0.01, "{d}");
        assert!((bearing((59.0, 18.0), (60.0, 18.0)) - 0.0).abs() < 1e-6);
        assert!((bearing((59.0, 18.0), (59.0, 19.0)) - 90.0).abs() < 1.0);
    }
}
