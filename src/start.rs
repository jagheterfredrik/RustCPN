//! Where a route starts by default. Under way: the own position. With a
//! home port: home while at (or near) it or without a fix, the own position
//! when out on a trip. Without one (planning at home, on the sofa): the own
//! position only when it is on the water near the destination, else the last
//! start used or the saved place nearest the destination.

use crate::units::{M_PER_NM, kn_to_ms};

/// Farther than this from the destination, the own position is not taken
/// as the start (metres, ~20 nm).
pub const FAR_M: f64 = 20.0 * M_PER_NM;
/// A place this close to the destination is the destination, not a start.
pub const SAME_M: f64 = 100.0;
/// Farther than this from the home port (metres, ~2 nm), the boat is out
/// on a trip.
pub const HOME_M: f64 = 2.0 * M_PER_NM;
/// Moving at least this fast (m/s, 2 kn) counts as under way.
pub const MOVING_MS: f64 = kn_to_ms(2.0);
/// The own position this close to the last start (metres) is that start.
pub const AT_LAST_M: f64 = 200.0;

/// The start a route gets by default.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Start {
    /// The own position.
    Mine,
    /// The home port.
    Home,
    /// The last start used.
    Last,
    /// Saved place `i`.
    Saved(usize),
    /// None to go by: ask where to start.
    Ask,
}

/// What is known of the own position, for `default_start`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Here {
    /// Under way: moving (`MOVING_MS`) or navigating.
    pub moving: bool,
    /// On (or by) navigable water.
    pub water: bool,
    /// How far from the destination (metres).
    pub to_dest: f64,
    /// How far from the home port, if there is one.
    pub to_home: Option<f64>,
    /// Within `AT_LAST_M` of the last start used (picked there by hand).
    pub at_last: bool,
}

/// `here`: the own position, if there is a fix; `home`: how far the home
/// port is from the destination; `last`: how far the last start used is
/// from it; `saved`: how far each saved place is from it. A candidate at the
/// destination is never the start.
pub fn default_start(here: Option<Here>, home: Option<f64>, last: Option<f64>, saved: &[f64]) -> Start {
    let away = |d: f64| d > SAME_M;
    let mine = here.filter(|h| away(h.to_dest));
    if mine.is_some_and(|h| h.moving || h.to_home.is_some_and(|d| d > HOME_M)) {
        return Start::Mine;
    }
    if home.is_some_and(away) {
        return Start::Home;
    }
    if mine.is_some_and(|h| h.water && h.to_dest <= FAR_M) {
        return Start::Mine;
    }
    if last.is_some_and(away) {
        return if mine.is_some_and(|h| h.at_last) { Start::Mine } else { Start::Last };
    }
    nearest(saved).map_or(Start::Ask, Start::Saved)
}

/// The saved places nearest first, those at the destination left out.
pub fn by_distance(saved: &[f64]) -> Vec<usize> {
    let mut v: Vec<usize> = (0..saved.len()).filter(|&i| saved[i] > SAME_M).collect();
    v.sort_by(|&a, &b| saved[a].total_cmp(&saved[b]));
    v
}

fn nearest(saved: &[f64]) -> Option<usize> {
    by_distance(saved).first().copied()
}

/// The phone layout's state for choosing the start.
#[derive(Default)]
pub struct StartUi {
    /// The list of starts under the route card is open.
    pub picker: bool,
    /// The next long press or tap on the chart sets the start.
    pub picking: bool,
    /// Where it was picked (applied next frame).
    pub picked: Option<[f64; 2]>,
    /// The start was chosen by default instead of the own position: offer
    /// the own position.
    pub auto: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fix on the water (`true`) or ashore, `d` metres from the destination.
    fn at(water: bool, d: f64) -> Option<Here> {
        Some(Here { water, to_dest: d, ..Default::default() })
    }

    #[test]
    fn own_position_on_the_water_near_the_destination() {
        assert_eq!(default_start(at(true, 5_000.0), None, Some(3_000.0), &[2_000.0]), Start::Mine);
    }

    #[test]
    fn on_land_takes_the_last_start_then_the_nearest_place() {
        assert_eq!(default_start(at(false, 5_000.0), None, Some(3_000.0), &[2_000.0]), Start::Last);
        assert_eq!(default_start(at(false, 5_000.0), None, None, &[9_000.0, 2_000.0, 4_000.0]), Start::Saved(1));
        assert_eq!(default_start(at(false, 5_000.0), None, None, &[]), Start::Ask);
    }

    #[test]
    fn far_from_the_destination_counts_as_away() {
        assert_eq!(default_start(at(true, FAR_M + 1.0), None, None, &[2_000.0]), Start::Saved(0));
        assert_eq!(default_start(at(true, FAR_M + 1.0), None, None, &[]), Start::Ask);
    }

    #[test]
    fn without_a_fix() {
        assert_eq!(default_start(None, None, Some(3_000.0), &[]), Start::Last);
        assert_eq!(default_start(None, None, None, &[]), Start::Ask);
    }

    #[test]
    fn places_at_the_destination_are_not_starts() {
        // The last start is where this route goes (the way back): a saved
        // place instead, but not the one at the destination.
        assert_eq!(default_start(None, None, Some(20.0), &[10.0, 6_000.0]), Start::Saved(1));
        assert_eq!(by_distance(&[10.0, 6_000.0, 900.0]), vec![2, 1]);
        // Nor the own position, nor home.
        assert_eq!(default_start(at(true, 50.0), None, None, &[6_000.0]), Start::Saved(0));
        let moving = Some(Here { moving: true, to_dest: 50.0, ..Default::default() });
        assert_eq!(default_start(moving, Some(9_000.0), None, &[]), Start::Home);
        assert_eq!(default_start(None, Some(30.0), Some(4_000.0), &[]), Start::Last);
    }

    #[test]
    fn moving_takes_the_own_position() {
        // Ashore, far from the destination, home nearby: under way wins.
        let h = Here { moving: true, water: false, to_dest: FAR_M * 3.0, to_home: Some(500.0), at_last: false };
        assert_eq!(default_start(Some(h), Some(9_000.0), Some(3_000.0), &[2_000.0]), Start::Mine);
        assert_eq!(default_start(Some(h), None, Some(3_000.0), &[2_000.0]), Start::Mine);
    }

    #[test]
    fn far_from_home_takes_the_own_position() {
        // Ashore at a guest harbour, out on a trip.
        let h = Here { water: false, to_dest: FAR_M * 2.0, to_home: Some(HOME_M + 1.0), ..Default::default() };
        assert_eq!(default_start(Some(h), Some(30_000.0), Some(3_000.0), &[]), Start::Mine);
    }

    #[test]
    fn near_home_or_without_a_fix_takes_home() {
        let h = Here { water: true, to_dest: 5_000.0, to_home: Some(HOME_M - 1.0), at_last: true, ..Default::default() };
        assert_eq!(default_start(Some(h), Some(6_000.0), Some(3_000.0), &[2_000.0]), Start::Home);
        assert_eq!(default_start(None, Some(6_000.0), Some(3_000.0), &[2_000.0]), Start::Home);
    }

    #[test]
    fn going_home_falls_back_to_the_rules_without_one() {
        let h = Here { water: true, to_dest: 1_500.0, to_home: Some(1_500.0), ..Default::default() };
        assert_eq!(default_start(Some(h), Some(0.0), Some(3_000.0), &[]), Start::Mine);
        assert_eq!(default_start(Some(Here { water: false, ..h }), Some(0.0), Some(3_000.0), &[]), Start::Last);
    }

    #[test]
    fn own_position_picked_by_hand_is_remembered() {
        // Ashore without a home port: the last start was picked here.
        let h = Here { at_last: true, ..at(false, 5_000.0).unwrap() };
        assert_eq!(default_start(Some(h), None, Some(5_000.0), &[2_000.0]), Start::Mine);
    }
}
