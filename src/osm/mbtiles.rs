//! Writing an MBTiles 1.3 file (SQLite) of vector tiles.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

use super::overpass::BBox;

pub struct Meta<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub bbox: BBox,
    pub minzoom: u8,
    pub maxzoom: u8,
    /// Layer name → (minzoom, maxzoom, attribute keys).
    pub layers: BTreeMap<String, (u8, u8, BTreeSet<String>)>,
}

pub const ATTRIBUTION: &str = "© OpenStreetMap contributors (ODbL)";

/// Writes `tiles` (keyed by XYZ z, x, y) to a new file at `path`, replacing
/// any existing one. Tiles are gzipped when `gzip` is set.
pub fn write(path: &Path, tiles: &BTreeMap<(u8, u32, u32), Vec<u8>>, meta: &Meta, gzip: bool) -> anyhow::Result<()> {
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    let mut db = rusqlite::Connection::open(path)?;
    db.execute_batch(
        "PRAGMA journal_mode = OFF;
         PRAGMA synchronous = OFF;
         CREATE TABLE metadata (name TEXT, value TEXT);
         CREATE UNIQUE INDEX metadata_name ON metadata (name);
         CREATE TABLE tiles (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_data BLOB);
         CREATE UNIQUE INDEX tile_index ON tiles (zoom_level, tile_column, tile_row);",
    )?;
    let tx = db.transaction()?;
    {
        let b = &meta.bbox;
        let center_zoom = meta.maxzoom.saturating_sub(2).max(meta.minzoom);
        let vector_layers: Vec<serde_json::Value> = meta
            .layers
            .iter()
            .map(|(id, (lo, hi, keys))| {
                let fields: serde_json::Map<String, serde_json::Value> =
                    keys.iter().map(|k| (k.clone(), serde_json::Value::String("String".into()))).collect();
                serde_json::json!({ "id": id, "fields": fields, "minzoom": lo, "maxzoom": hi })
            })
            .collect();
        let json = serde_json::json!({ "vector_layers": vector_layers }).to_string();
        let rows = [
            ("name", meta.name.to_string()),
            ("description", meta.description.to_string()),
            ("format", "pbf".to_string()),
            ("type", "overlay".to_string()),
            ("version", "1".to_string()),
            ("bounds", format!("{:.6},{:.6},{:.6},{:.6}", b.west, b.south, b.east, b.north)),
            (
                "center",
                format!("{:.6},{:.6},{}", (b.west + b.east) / 2.0, (b.south + b.north) / 2.0, center_zoom),
            ),
            ("minzoom", meta.minzoom.to_string()),
            ("maxzoom", meta.maxzoom.to_string()),
            ("attribution", ATTRIBUTION.to_string()),
            ("json", json),
        ];
        let mut st = tx.prepare("INSERT INTO metadata (name, value) VALUES (?1, ?2)")?;
        for (k, v) in rows {
            st.execute(rusqlite::params![k, v])?;
        }
        let mut st = tx.prepare("INSERT INTO tiles (zoom_level, tile_column, tile_row, tile_data) VALUES (?1, ?2, ?3, ?4)")?;
        for (&(z, x, y), data) in tiles {
            let row = (1u32 << z) - 1 - y; // XYZ → TMS
            let blob = if gzip {
                let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                enc.write_all(data)?;
                enc.finish()?
            } else {
                data.clone()
            };
            st.execute(rusqlite::params![z, x, row, blob])?;
        }
    }
    tx.commit()?;
    Ok(())
}
