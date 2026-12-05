//! Where tiles come from: a folder of `{z}/{x}/{y}.mvt` files, or one
//! MBTiles file (SQLite, TMS rows, tiles optionally gzip-compressed).

use std::io::Read;
use std::path::{Path, PathBuf};

/// One tile's bytes, read lazily (file) or already in memory (MBTiles blob,
/// possibly gzipped).
pub enum TileData {
    File(PathBuf),
    Blob(Vec<u8>),
}

impl TileData {
    /// The raw MVT bytes (gunzipped if needed).
    pub fn read(&self) -> anyhow::Result<Vec<u8>> {
        let data = match self {
            TileData::File(p) => std::fs::read(p)?,
            TileData::Blob(b) => b.clone(),
        };
        if data.starts_with(&[0x1f, 0x8b]) {
            let mut out = Vec::with_capacity(data.len() * 3);
            flate2::read::GzDecoder::new(&data[..]).read_to_end(&mut out)?;
            Ok(out)
        } else {
            Ok(data)
        }
    }

    pub fn describe(&self, z: u32, x: u32, y: u32) -> String {
        match self {
            TileData::File(p) => p.display().to_string(),
            TileData::Blob(_) => format!("tile {z}/{x}/{y}"),
        }
    }
}

/// Tiles of one zoom level: (x, y, data), y counted from the north (XYZ).
pub type Level = (u32, Vec<(u32, u32, TileData)>);

/// True if `path` looks like an MBTiles file rather than a tile folder.
pub fn is_mbtiles(path: &Path) -> bool {
    path.is_file() || path.extension().is_some_and(|e| e == "mbtiles")
}

/// True if `dir` holds a tile pyramid: a numeric zoom folder with `X/Y.mvt` in it.
pub fn is_tile_dir(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    rd.filter_map(|e| e.ok())
        .filter(|z| z.file_name().to_str().is_some_and(|n| n.parse::<u32>().is_ok()))
        .any(|z| {
            std::fs::read_dir(z.path()).into_iter().flatten().filter_map(|x| x.ok()).take(3).any(|x| {
                std::fs::read_dir(x.path())
                    .into_iter()
                    .flatten()
                    .filter_map(|y| y.ok())
                    .any(|y| y.path().extension().is_some_and(|e| e == "mvt"))
            })
        })
}

/// All tiles at every zoom level, lowest zoom first.
pub fn find(path: &Path) -> anyhow::Result<Vec<Level>> {
    let out = if is_mbtiles(path) { find_mbtiles(path)? } else { find_dir(path)? };
    anyhow::ensure!(!out.is_empty(), "no tiles found in {}", path.display());
    Ok(out)
}

fn find_dir(dir: &Path) -> anyhow::Result<Vec<Level>> {
    let mut zooms: Vec<u32> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    zooms.sort();
    let mut out = Vec::new();
    for z in zooms {
        let mut tiles = Vec::new();
        for xe in std::fs::read_dir(dir.join(z.to_string()))? {
            let xe = xe?;
            let Some(x) = xe.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            for ye in std::fs::read_dir(xe.path())? {
                let p = ye?.path();
                if p.extension().and_then(|e| e.to_str()) != Some("mvt") {
                    continue;
                }
                if let Some(y) = p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse().ok()) {
                    tiles.push((x, y, TileData::File(p)));
                }
            }
        }
        if !tiles.is_empty() {
            out.push((z, tiles));
        }
    }
    Ok(out)
}

fn find_mbtiles(path: &Path) -> anyhow::Result<Vec<Level>> {
    let db = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if let Ok(fmt) = db.query_row("SELECT value FROM metadata WHERE name = 'format'", [], |r| r.get::<_, String>(0)) {
        anyhow::ensure!(fmt == "pbf", "{} holds '{fmt}' tiles, not vector tiles (pbf)", path.display());
    }
    let mut st = db.prepare("SELECT zoom_level, tile_column, tile_row, tile_data FROM tiles ORDER BY zoom_level")?;
    let mut rows = st.query([])?;
    let mut out: Vec<Level> = Vec::new();
    while let Some(r) = rows.next()? {
        let (z, x, row): (u32, u32, u32) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let data: Vec<u8> = r.get(3)?;
        if data.is_empty() || z > 31 {
            continue;
        }
        let y = (1u32 << z) - 1 - row; // TMS → XYZ
        if out.last().is_none_or(|l| l.0 != z) {
            out.push((z, Vec::new()));
        }
        out.last_mut().unwrap().1.push((x, y, TileData::Blob(data)));
    }
    Ok(out)
}

/// The folder data paths are resolved against (style, sprites): the parent
/// of a tile folder's parent, or of an MBTiles file's folder.
pub fn project_root(path: &Path) -> PathBuf {
    if is_mbtiles(path) {
        path.parent().map(|p| p.join("..")).unwrap_or_else(|| PathBuf::from(".."))
    } else {
        path.join("../..")
    }
}
