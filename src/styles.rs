//! The Mapbox GL styles in a `style/` folder, and which one suits a chart.
//!
//! RustCPN takes only icon and pattern rules from a style (colours come from
//! `style.rs`), and swaps the light and night sprite sheets itself. So a pick
//! is one day style per dataset: a style names its dataset in the URL of its
//! `nautical` source (`…/charts_a.json`), which is matched against the
//! chart's name. Styles drawn with other sprite sheets (the aerial hybrid
//! ones) are left out, as the renderer only has the light and night sheets.

use std::path::{Path, PathBuf};

/// One style file.
#[derive(Clone, Debug, PartialEq)]
pub struct StyleInfo {
    pub path: PathBuf,
    /// The style's own `name`, else the file name.
    pub name: String,
    /// The dataset of the `nautical` source (`charts_b`), if any.
    pub dataset: Option<String>,
    /// Sprite sheet theme from the `sprite` URL (`light`, `night`, `hybrid`).
    pub theme: Option<String>,
}

impl StyleInfo {
    /// Read the parts of a style file needed to choose it.
    pub fn read(path: &Path) -> Option<StyleInfo> {
        let text = std::fs::read_to_string(path).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        v.get("layers")?.as_array()?;
        let file = path.file_stem()?.to_string_lossy().into_owned();
        let name = v.get("name").and_then(|n| n.as_str()).filter(|n| !n.trim().is_empty()).map(str::to_string);
        // "https://…/charts_b.json" → "charts_b"
        let dataset = v
            .pointer("/sources/nautical/url")
            .and_then(|u| u.as_str())
            .and_then(|u| u.rsplit('/').next())
            .map(|f| f.trim_end_matches(".json").to_string())
            .filter(|d| !d.is_empty());
        // "https://…/sprite/light/sprite" → "light"
        let theme = v
            .get("sprite")
            .and_then(|s| s.as_str())
            .and_then(|s| s.trim_end_matches('/').rsplit('/').nth(1))
            .map(str::to_string);
        Some(StyleInfo { path: path.to_path_buf(), name: name.unwrap_or(file), dataset, theme })
    }

    /// A day style: light sprites, or (without a sprite URL) a file name
    /// with "light" or "day" in it.
    pub fn is_day(&self) -> bool {
        match &self.theme {
            Some(t) => t == "light" || t == "day",
            None => {
                let f = self.path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
                f.contains("light") || f.contains("day")
            }
        }
    }
}

/// The day styles in `dir`, sorted by file name.
pub fn find(dir: &Path) -> Vec<StyleInfo> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut paths: Vec<PathBuf> =
        rd.filter_map(|e| Some(e.ok()?.path())).filter(|p| p.extension().is_some_and(|e| e == "json")).collect();
    paths.sort();
    paths.iter().filter_map(|p| StyleInfo::read(p)).filter(StyleInfo::is_day).collect()
}

/// The style for a chart: the one made for its dataset (the chart name
/// equals or ends with the dataset, so `charts_b` and `my_charts_b`
/// both match), else one made for no particular dataset, else the first.
pub fn for_chart<'a>(styles: &'a [StyleInfo], chart: &str) -> Option<&'a StyleInfo> {
    styles
        .iter()
        .find(|s| s.dataset.as_deref().is_some_and(|d| chart == d || chart.ends_with(&format!("_{d}"))))
        .or_else(|| styles.iter().find(|s| s.dataset.is_none()))
        .or_else(|| styles.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, file: &str, name: &str, sprite: &str, nautical: &str) {
        let v = serde_json::json!({
            "name": name,
            "sprite": format!("https://example.test/sprite/{sprite}/sprite"),
            "sources": { "nautical": { "url": format!("https://example.test/{nautical}.json") } },
            "layers": [],
        });
        std::fs::write(dir.join(file), v.to_string()).unwrap();
    }

    #[test]
    fn picks_style_by_dataset() {
        let dir = std::env::temp_dir().join(format!("rustcpn-styles-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write(&dir, "b-light.json", "Hydro light", "light", "charts_b");
        write(&dir, "b-night.json", "Hydro night", "night", "charts_b");
        write(&dir, "hybrid.json", "Aerial hybrid", "hybrid", "charts_a");
        write(&dir, "light.json", "Nautical light", "light", "charts_a");
        std::fs::write(dir.join("notes.json"), "{}").unwrap();

        let s = find(&dir);
        let names: Vec<&str> = s.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Hydro light", "Nautical light"]);
        assert_eq!(s[0].dataset.as_deref(), Some("charts_b"));
        assert_eq!(for_chart(&s, "charts_a").unwrap().name, "Nautical light");
        assert_eq!(for_chart(&s, "charts_b").unwrap().name, "Hydro light");
        assert_eq!(for_chart(&s, "archive_charts_b").unwrap().name, "Hydro light");
        // No match and no dataset-free style: the first one.
        assert_eq!(for_chart(&s, "other").unwrap().name, "Hydro light");
        assert!(for_chart(&[], "x").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
