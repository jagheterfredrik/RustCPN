//! Units and how they are written: the one nautical mile, knot conversions,
//! and the duration / distance text shared by the desktop panel and the
//! phone layout, so the same route reads the same on both.

/// Metres in a nautical mile.
pub const M_PER_NM: f64 = 1852.0;

/// Knots to metres per second.
pub const fn kn_to_ms(kn: f64) -> f64 {
    kn * M_PER_NM / 3600.0
}

/// Metres per second to knots.
pub const fn ms_to_kn(ms: f64) -> f64 {
    ms * 3600.0 / M_PER_NM
}

/// "12 min", "1 h 05 min", rounded to the nearest minute.
pub fn fmt_duration(secs: f64) -> String {
    let m = (secs / 60.0).round().max(0.0) as u64;
    if m < 60 { format!("{m} min") } else { format!("{} h {:02} min", m / 60, m % 60) }
}

/// Nautical miles, with two decimals below 10 nm.
pub fn fmt_nm(nm: f64) -> String {
    if nm < 10.0 { format!("{nm:.2} nm") } else { format!("{nm:.1} nm") }
}

/// Metres below a nautical mile, then nautical miles with `decimals` decimals.
pub fn fmt_distance(m: f64, decimals: usize) -> String {
    if m < M_PER_NM { format!("{m:.0} m") } else { format!("{:.*} nm", decimals, m / M_PER_NM) }
}

/// The round lengths 1, 2, 5, 10, 20, 50, … from `lo` to `hi` (inclusive),
/// ascending: the steps a scale bar snaps to.
pub fn round_steps(lo: f64, hi: f64) -> impl DoubleEndedIterator<Item = f64> {
    (0..=9).flat_map(|e| [1.0, 2.0, 5.0].map(|f| f * 10f64.powi(e))).filter(move |&v| v >= lo && v <= hi).collect::<Vec<_>>().into_iter()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_round_to_the_minute() {
        assert_eq!(fmt_duration(0.0), "0 min");
        assert_eq!(fmt_duration(29.0), "0 min");
        assert_eq!(fmt_duration(30.0), "1 min");
        assert_eq!(fmt_duration(12.0 * 60.0 + 20.0), "12 min");
        assert_eq!(fmt_duration(59.0 * 60.0 + 40.0), "1 h 00 min");
        assert_eq!(fmt_duration(3600.0 + 4.0 * 60.0 + 45.0), "1 h 05 min");
        assert_eq!(fmt_duration(-5.0), "0 min");
    }

    #[test]
    fn distances() {
        assert_eq!(fmt_nm(3.4321), "3.43 nm");
        assert_eq!(fmt_nm(12.345), "12.3 nm");
        assert_eq!(fmt_distance(420.4, 2), "420 m");
        assert_eq!(fmt_distance(1851.0, 1), "1851 m");
        assert_eq!(fmt_distance(1852.0, 1), "1.0 nm");
        assert_eq!(fmt_distance(2.5 * M_PER_NM, 2), "2.50 nm");
    }

    #[test]
    fn knots() {
        assert_eq!(kn_to_ms(1.0), 1852.0 / 3600.0);
        assert!((ms_to_kn(kn_to_ms(6.5)) - 6.5).abs() < 1e-12);
    }

    #[test]
    fn steps_are_round() {
        let s: Vec<f64> = round_steps(5.0, 100_000.0).collect();
        assert_eq!(s.first(), Some(&5.0));
        assert_eq!(s.last(), Some(&100_000.0));
        assert_eq!(s.len(), 14);
        assert_eq!(round_steps(10.0, 200.0).collect::<Vec<_>>(), [10.0, 20.0, 50.0, 100.0, 200.0]);
        assert_eq!(round_steps(1.0, 500.0).rev().next(), Some(500.0));
    }
}
