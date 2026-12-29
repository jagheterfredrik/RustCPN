//! Settings and saved places on disk: `settings.json` and `bookmarks.json`
//! in RustCPN's settings folder (or the files `RUSTCPN_SETTINGS` and
//! `RUSTCPN_BOOKMARKS` name), and the paths of the last chart and style.

use std::path::PathBuf;

use crate::render::{GpuOptions, MSAA_CHOICES};
use crate::state::{Bookmark, Tools};

/// Limits of the desktop panel's width (logical px; the saved width is
/// kept within them too).
pub(crate) const PANEL_MIN: f32 = 280.0;
pub(crate) const PANEL_MAX: f32 = 640.0;

/// A file in RustCPN's settings folder (`~/Library/Application Support/RustCPN/`,
/// on Windows `%APPDATA%\RustCPN\`, on Linux `$XDG_CONFIG_HOME/RustCPN/`),
/// or the path in `env` if set.
pub fn config_file(env: &str, name: &str) -> Option<PathBuf> {
    if let Ok(p) = std::env::var(env) {
        return Some(p.into());
    }
    if cfg!(windows) {
        return Some(PathBuf::from(std::env::var_os("APPDATA")?).join("RustCPN").join(name));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let base = if cfg!(any(target_os = "macos", target_os = "ios")) {
        home.join("Library/Application Support")
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or(home.join(".config"))
    };
    Some(base.join("RustCPN").join(name))
}

/// Route planner and display settings, saved to `settings.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub min_depth: f64,
    pub pref_depth: f64,
    pub shore_m: f64,
    pub fairway_pct: f32,
    pub use_areas: bool,
    pub use_tracks: bool,
    pub smooth_pct: f32,
    pub speed_kn: f64,
    pub lock_wait_min: f64,
    /// Least width of a narrow passage (m).
    pub narrow_width_m: f64,
    pub night: bool,
    pub advanced_open: bool,
    /// The wide layout's side column is shown (else slid away).
    pub column_open: bool,
    /// Panel width (logical px).
    pub panel_w: f32,
    /// MSAA samples per pixel (1 = off).
    pub msaa: u32,
    /// Prefer the discrete GPU.
    pub high_performance: bool,
    /// Folder with the charts (None: look in `data/` by the program).
    pub charts_dir: Option<PathBuf>,
    /// Folder with the Mapbox GL styles (None: look for `style/`).
    pub styles_dir: Option<PathBuf>,
    /// Chart orientation.
    pub orient: crate::orient::Mode,
    /// The last start of a route other than the own position (name, lat, lon).
    pub last_start: Option<(String, f64, f64)>,
    /// Crystal error of the AIS dongle last heard with (ppm).
    pub ais_ppm: Option<i32>,
}

pub const DEFAULTS: Settings = Settings {
    min_depth: 3.0,
    pref_depth: 6.0,
    shore_m: 75.0,
    fairway_pct: 20.0,
    use_areas: true,
    use_tracks: true,
    smooth_pct: 5.0,
    speed_kn: 6.0,
    lock_wait_min: 60.0,
    narrow_width_m: 5.0,
    night: false,
    advanced_open: false,
    column_open: false,
    panel_w: 344.0,
    msaa: 4,
    high_performance: false,
    charts_dir: None,
    styles_dir: None,
    orient: crate::orient::Mode::North,
    last_start: None,
    ais_ppm: None,
};

/// Reads saved settings; missing or unreadable values keep their defaults.
pub(crate) fn read_settings(p: &std::path::Path) -> Option<Settings> {
    let text = std::fs::read_to_string(p).ok()?;
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        eprintln!("ignoring unreadable settings file {}", p.display());
        return None;
    };
    let d = DEFAULTS;
    let num = |k: &str, def: f64| v.get(k).and_then(|x| x.as_f64()).filter(|x| x.is_finite()).unwrap_or(def);
    let flag = |k: &str, def: bool| v.get(k).and_then(|x| x.as_bool()).unwrap_or(def);
    let folder = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|x| !x.is_empty()).map(PathBuf::from);
    Some(Settings {
        min_depth: num("min_depth_m", d.min_depth).clamp(0.0, 30.0),
        pref_depth: num("prefer_depth_m", d.pref_depth).clamp(0.0, 20.0),
        shore_m: num("keep_from_shore_m", d.shore_m).clamp(0.0, 300.0),
        fairway_pct: num("prefer_fairways_pct", d.fairway_pct as f64).clamp(0.0, 50.0) as f32,
        use_areas: flag("fairway_areas", d.use_areas),
        use_tracks: flag("tracks_and_routes", d.use_tracks),
        smooth_pct: num("corner_smoothing_pct", d.smooth_pct as f64).clamp(0.0, 20.0) as f32,
        speed_kn: num("speed_kn", d.speed_kn).clamp(0.5, 60.0),
        lock_wait_min: num("lock_wait_min", d.lock_wait_min).clamp(0.0, 600.0),
        narrow_width_m: num("narrow_min_width_m", d.narrow_width_m).clamp(0.0, 50.0),
        night: flag("night", d.night),
        advanced_open: flag("advanced_routing_open", d.advanced_open),
        column_open: flag("side_column_open", d.column_open),
        panel_w: (num("panel_width", d.panel_w as f64) as f32).clamp(PANEL_MIN, PANEL_MAX),
        msaa: v.get("msaa_samples").and_then(|x| x.as_u64()).map(|n| n as u32).filter(|n| MSAA_CHOICES.contains(n)).unwrap_or(d.msaa),
        high_performance: flag("high_performance_gpu", d.high_performance),
        charts_dir: folder("charts_folder"),
        styles_dir: folder("styles_folder"),
        orient: v.get("orientation").and_then(|x| x.as_str()).and_then(crate::orient::Mode::parse).unwrap_or(d.orient),
        last_start: v
            .get("last_start")
            .and_then(|x| Some((x.get("name")?.as_str()?.to_string(), x.get("lat")?.as_f64()?, x.get("lon")?.as_f64()?))),
        ais_ppm: v.get("ais_crystal_error_ppm").and_then(|x| x.as_i64()).filter(|p| p.abs() <= 110).map(|p| p as i32),
    })
}

/// The chart and style folders from the saved settings.
pub fn saved_folders() -> (Option<PathBuf>, Option<PathBuf>) {
    let s = config_file("RUSTCPN_SETTINGS", "settings.json").as_deref().and_then(read_settings);
    s.map(|s| (s.charts_dir, s.styles_dir)).unwrap_or_default()
}

pub(crate) fn write_settings(p: &std::path::Path, s: &Settings) -> anyhow::Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let v = serde_json::json!({
        "min_depth_m": s.min_depth,
        "prefer_depth_m": s.pref_depth,
        "keep_from_shore_m": s.shore_m,
        "prefer_fairways_pct": s.fairway_pct,
        "fairway_areas": s.use_areas,
        "tracks_and_routes": s.use_tracks,
        "corner_smoothing_pct": s.smooth_pct,
        "speed_kn": s.speed_kn,
        "lock_wait_min": s.lock_wait_min,
        "narrow_min_width_m": s.narrow_width_m,
        "night": s.night,
        "advanced_routing_open": s.advanced_open,
        "side_column_open": s.column_open,
        "panel_width": s.panel_w,
        "msaa_samples": s.msaa,
        "high_performance_gpu": s.high_performance,
        "charts_folder": s.charts_dir.as_ref().map(|p| p.to_string_lossy()),
        "styles_folder": s.styles_dir.as_ref().map(|p| p.to_string_lossy()),
        "orientation": s.orient.key(),
        "last_start": s.last_start.as_ref().map(|(name, lat, lon)| serde_json::json!({ "name": name, "lat": lat, "lon": lon })),
        "ais_crystal_error_ppm": s.ais_ppm,
    });
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&v)?)?;
    std::fs::rename(tmp, p)?;
    Ok(())
}

pub(crate) fn load_bookmarks(p: &std::path::Path) -> Vec<Bookmark> {
    let Ok(text) = std::fs::read_to_string(p) else { return Vec::new() };
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(&text) else {
        eprintln!("ignoring unreadable bookmarks file {}", p.display());
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|it| {
            Some(Bookmark {
                name: it.get("name")?.as_str()?.to_string(),
                lat: it.get("lat")?.as_f64()?,
                lon: it.get("lon")?.as_f64()?,
                home: it.get("home").and_then(|h| h.as_bool()).unwrap_or(false),
            })
        })
        .collect()
}

pub(crate) fn write_bookmarks(p: &std::path::Path, bms: &[Bookmark]) -> anyhow::Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let v: Vec<serde_json::Value> = bms
        .iter()
        .map(|b| {
            let mut j = serde_json::json!({ "name": b.name, "lat": b.lat, "lon": b.lon });
            if b.home {
                j["home"] = true.into();
            }
            j
        })
        .collect();
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&v)?)?;
    std::fs::rename(tmp, p)?;
    Ok(())
}

impl Tools {
    pub(crate) fn current_settings(&self, night: bool) -> Settings {
        Settings {
            min_depth: self.min_depth,
            pref_depth: self.pref_depth,
            shore_m: self.shore_m,
            fairway_pct: self.fairway_pct,
            use_areas: self.use_areas,
            use_tracks: self.use_tracks,
            smooth_pct: self.smooth_pct,
            speed_kn: self.speed_kn,
            lock_wait_min: self.lock_wait_min,
            narrow_width_m: self.narrow_width_m,
            night,
            advanced_open: self.advanced_open,
            column_open: self.column_open,
            panel_w: self.panel_w,
            msaa: self.gpu_opts.msaa,
            high_performance: self.gpu_opts.high_performance,
            charts_dir: self.charts_dir.clone(),
            styles_dir: self.styles_dir.clone(),
            orient: self.orient,
            last_start: self.last_start.clone(),
            ais_ppm: self.ais.ppm,
        }
    }

    pub(crate) fn apply(&mut self, s: &Settings) {
        self.min_depth = s.min_depth;
        self.pref_depth = s.pref_depth;
        self.shore_m = s.shore_m;
        self.fairway_pct = s.fairway_pct;
        self.use_areas = s.use_areas;
        self.use_tracks = s.use_tracks;
        self.smooth_pct = s.smooth_pct;
        self.speed_kn = s.speed_kn;
        self.lock_wait_min = s.lock_wait_min;
        self.narrow_width_m = s.narrow_width_m;
        self.advanced_open = s.advanced_open;
        self.column_open = s.column_open;
        self.panel_w = s.panel_w;
        self.gpu_opts = GpuOptions { msaa: s.msaa, high_performance: s.high_performance };
        self.charts_dir = s.charts_dir.clone();
        self.styles_dir = s.styles_dir.clone();
        self.orient = s.orient;
        self.last_start = s.last_start.clone();
        self.ais.ppm = s.ais_ppm;
    }

    /// Night mode from the saved settings, if any.
    pub fn saved_night(&self) -> Option<bool> {
        self.loaded_night
    }

    /// Writes the settings when they changed (not in the middle of a drag).
    pub(crate) fn save_settings(&mut self, ctx: &egui::Context, night: bool) {
        let Some(p) = self.settings_path.clone() else { return };
        if ctx.is_using_pointer() {
            return;
        }
        self.ais.remember_ppm();
        let cur = self.current_settings(night);
        if self.saved.as_ref() == Some(&cur) {
            return;
        }
        if let Err(e) = write_settings(&p, &cur) {
            eprintln!("could not save settings to {}: {e}", p.display());
        }
        self.saved = Some(cur);
    }

    /// Don't write bookmark changes to disk (headless runs).
    pub fn no_persist(&mut self) {
        self.bm_path = None;
        self.settings_path = None;
    }

    pub(crate) fn save_bookmarks(&self) {
        if let Some(p) = &self.bm_path
            && let Err(e) = write_bookmarks(p, &self.bookmarks)
        {
            eprintln!("could not save bookmarks to {}: {e}", p.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip() {
        let p = std::env::temp_dir().join(format!("rustcpn-settings-{}.json", std::process::id()));
        let s = Settings {
            min_depth: 2.5,
            pref_depth: 8.0,
            night: true,
            advanced_open: true,
            column_open: true,
            use_tracks: false,
            narrow_width_m: 7.5,
            msaa: 2,
            high_performance: true,
            charts_dir: Some("C:\\Charts".into()),
            styles_dir: Some("/x/style".into()),
            last_start: Some(("Marina".into(), 59.3, 18.1)),
            ais_ppm: Some(-52),
            ..DEFAULTS
        };
        write_settings(&p, &s).unwrap();
        assert_eq!(read_settings(&p), Some(s));
        // Unknown or missing keys fall back to defaults.
        std::fs::write(&p, r#"{"speed_kn": 7.5, "something_else": 1}"#).unwrap();
        assert_eq!(read_settings(&p), Some(Settings { speed_kn: 7.5, ..DEFAULTS }));
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn bookmarks_round_trip() {
        let p = std::env::temp_dir().join(format!("rustcpn-bm-{}.json", std::process::id()));
        let bms = vec![
            Bookmark { name: "Sandhamn \"gästhamn\"".into(), lat: 59.2875, lon: 18.9125, home: false },
            Bookmark { name: "Home".into(), lat: 59.3, lon: 18.1, home: true },
        ];
        write_bookmarks(&p, &bms).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        let back = load_bookmarks(&p);
        std::fs::remove_file(&p).ok();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].name, bms[0].name);
        assert_eq!((back[0].lat, back[0].lon), (59.2875, 18.9125));
        assert_eq!((back[0].home, back[1].home), (false, true));
        // Written only for the home port.
        assert_eq!(text.matches("\"home\"").count(), 1);
    }

    #[test]
    fn old_bookmark_files_have_no_home() {
        let p = std::env::temp_dir().join(format!("rustcpn-bm-old-{}.json", std::process::id()));
        std::fs::write(&p, r#"[{"name": "Marina", "lat": 59.3, "lon": 18.1}]"#).unwrap();
        let back = load_bookmarks(&p);
        std::fs::remove_file(&p).ok();
        assert!(back.len() == 1 && !back[0].home);
    }
}
