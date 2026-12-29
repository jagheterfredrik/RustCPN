//! The `RUSTCPN_*` debug switches: screenshot fixtures that drive the UI
//! into a state, and diagnostics that print what the code is doing. Read
//! once, on first use, so frame and loop code costs nothing. Real settings
//! (settings.json, `RUSTCPN_SETTINGS`, `RUSTCPN_BOOKMARKS`, `RUSTCPN_LAST_*`,
//! `RUSTCPN_ORIENTATION`) are not here. The README lists every variable.

use std::sync::OnceLock;

/// Every debug switch, as read from the environment at first use.
pub struct DebugVars {
    // Screenshot fixtures.
    /// `RUSTCPN_NAVIGATING=1`: the phone starts a trip at once.
    pub navigating: bool,
    /// `RUSTCPN_DEBUG_LOCKED=1`: the phone starts with the chart locked.
    pub locked: bool,
    /// `RUSTCPN_DEBUG_FREE=1`: the phone starts not following the ship.
    pub free: bool,
    /// `RUSTCPN_DEBUG_COLUMN_HIDDEN=1`: the wide layout's column starts slid away.
    pub column_hidden: bool,
    /// `RUSTCPN_DEBUG_TITLE_GLASS=1`: the Mac title bar's frosting shown
    /// (screenshots).
    pub title_glass: bool,
    /// RUSTCPN_DEBUG_PIN_FROM_LIST=1: the debug pin as if opened from the
    /// search list (its page with a back button).
    pub pin_from_list: bool,
    /// `RUSTCPN_DEBUG_SAVED=1`: the phone opens the saved list.
    pub saved: bool,
    /// `RUSTCPN_DEBUG_QUERY=TEXT`: the phone search starts with this text.
    pub query: Option<String>,
    /// `RUSTCPN_DEBUG_START_PICKER=1`: the phone opens the list of starts.
    pub start_picker: bool,
    /// `RUSTCPN_DEBUG_DASH_H=PX`: holds the phone dashboard at this height.
    pub dash_h: Option<f32>,
    /// `RUSTCPN_DEBUG_PIN=LON,LAT`: drops a pin there at the start.
    pub pin: Option<[f64; 2]>,
    /// `RUSTCPN_DEBUG_SHIP=MMSI`: opens this ship from AIS.
    pub ship: Option<u32>,
    /// `RUSTCPN_DEBUG_ROUTE_TO=LON,LAT`: routes there as *Route here* does.
    pub route_to: Option<[f64; 2]>,
    /// `RUSTCPN_DEBUG_SHEET=N`: a phone sheet opens at this level (0–2).
    pub sheet: Option<usize>,
    /// `RUSTCPN_DEBUG_ZONE=M`: the phone shows the safe zone at this width;
    /// set at all, how long each safe zone took is printed.
    pub zone: Option<f64>,
    pub zone_set: bool,
    /// `RUSTCPN_SIM_ACCURACY=M` / `RUSTCPN_SIM_AGE=S`: a poor or stale
    /// simulated fix.
    pub sim_accuracy: Option<f64>,
    pub sim_age: Option<f64>,
    // Diagnostics.
    /// `RUSTCPN_DEBUG_IDENTIFY=LON,LAT`: prints what is charted there (raw;
    /// parsed, with errors, at start-up).
    pub identify: Option<String>,
    /// `RUSTCPN_DEBUG_ICONS=1`: prints how many icons were hidden.
    pub icons: bool,
    /// `RUSTCPN_NO_DECLUTTER=1`: shows every icon.
    pub no_declutter: bool,
    /// `RUSTCPN_DEBUG_SIZES=1`: prints window and egui sizes once.
    pub sizes: bool,
    /// `RUSTCPN_NARROW_DEBUG=1`: prints each narrow-passage round.
    pub narrow: bool,
    /// `RUSTCPN_TIMING=1`: prints how long each planning step took.
    pub timing: bool,
    /// `RUSTCPN_DEBUG_TESS=1`: prints each polygon or line lyon could not
    /// tessellate (it is left out of the chart).
    pub tess: bool,
    /// `RUSTCPN_S101_TRACE=1`: prints the S-101 rules' debugger output.
    #[cfg(feature = "s101")]
    pub s101_trace: bool,
    /// `RUSTCPN_S101_DUMP=Z/X/Y`: prints one tile's S-101 features.
    #[cfg(feature = "s101")]
    pub s101_dump: Option<String>,
}

impl DebugVars {
    fn from_env() -> DebugVars {
        let set = |k: &str| std::env::var_os(k).is_some();
        let text = |k: &str| std::env::var(k).ok();
        DebugVars {
            navigating: set("RUSTCPN_NAVIGATING"),
            locked: set("RUSTCPN_DEBUG_LOCKED"),
            free: set("RUSTCPN_DEBUG_FREE"),
            column_hidden: set("RUSTCPN_DEBUG_COLUMN_HIDDEN"),
            title_glass: set("RUSTCPN_DEBUG_TITLE_GLASS"),
            pin_from_list: set("RUSTCPN_DEBUG_PIN_FROM_LIST"),
            saved: set("RUSTCPN_DEBUG_SAVED"),
            query: text("RUSTCPN_DEBUG_QUERY"),
            start_picker: set("RUSTCPN_DEBUG_START_PICKER"),
            dash_h: text("RUSTCPN_DEBUG_DASH_H").and_then(|s| s.parse().ok()),
            pin: text("RUSTCPN_DEBUG_PIN").and_then(|s| lonlat(&s)),
            ship: text("RUSTCPN_DEBUG_SHIP").and_then(|s| s.parse().ok()),
            route_to: text("RUSTCPN_DEBUG_ROUTE_TO").and_then(|s| lonlat(&s)),
            sheet: text("RUSTCPN_DEBUG_SHEET").and_then(|s| s.parse().ok()),
            zone: text("RUSTCPN_DEBUG_ZONE").and_then(|s| s.parse().ok()),
            zone_set: set("RUSTCPN_DEBUG_ZONE"),
            sim_accuracy: text("RUSTCPN_SIM_ACCURACY").and_then(|s| s.parse().ok()),
            sim_age: text("RUSTCPN_SIM_AGE").and_then(|s| s.parse().ok()),
            identify: text("RUSTCPN_DEBUG_IDENTIFY"),
            icons: set("RUSTCPN_DEBUG_ICONS"),
            no_declutter: set("RUSTCPN_NO_DECLUTTER"),
            sizes: set("RUSTCPN_DEBUG_SIZES"),
            narrow: set("RUSTCPN_NARROW_DEBUG"),
            timing: set("RUSTCPN_TIMING"),
            tess: set("RUSTCPN_DEBUG_TESS"),
            #[cfg(feature = "s101")]
            s101_trace: set("RUSTCPN_S101_TRACE"),
            #[cfg(feature = "s101")]
            s101_dump: text("RUSTCPN_S101_DUMP"),
        }
    }
}

/// The debug switches (read from the environment the first time).
pub fn debug() -> &'static DebugVars {
    static D: OnceLock<DebugVars> = OnceLock::new();
    D.get_or_init(DebugVars::from_env)
}

/// "LON,LAT" (anything after a second comma that is not a number is
/// ignored, as before).
fn lonlat(s: &str) -> Option<[f64; 2]> {
    match s.split(',').filter_map(|x| x.parse().ok()).collect::<Vec<f64>>()[..] {
        [lon, lat] => Some([lon, lat]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lonlat_parses_like_the_old_snippet() {
        assert_eq!(lonlat("18.71,59.37"), Some([18.71, 59.37]));
        assert_eq!(lonlat("18.71, 59.37"), None);
        assert_eq!(lonlat("18.71,59.37,x"), Some([18.71, 59.37]));
        assert_eq!(lonlat("18.71"), None);
        assert_eq!(lonlat("1,2,3"), None);
    }
}
