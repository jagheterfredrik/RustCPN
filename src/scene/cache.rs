//! What reading every tile at load gives (labels, icons, named places, lock
//! gates, two-way route outlines), kept on disk per chart and style, so the
//! next time that chart is opened its tiles needn't be decoded at all.
//!
//! The file is found by a key made of the chart file's path, size and
//! modification time, the style (`Portrayal`'s fingerprint) and the
//! program's own size and modification time, so that anything that could
//! change the result makes a new key. S-101 portrayal is not cached: its
//! rules keep state about the chart while its tiles are read.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use super::{GpuSprite, GpuSymbol, Label, PortrayalRef, TileOut};
use crate::search::Place;
use crate::style::TextRun;

/// Bumped whenever the layout below or what it holds changes.
const FORMAT: u32 = 1;
const MAGIC: &[u8; 8] = b"RCPNXTR\0";

/// The cache file for `chart` drawn with `portrayal`, or None if this
/// portrayal isn't cached or there is nowhere to keep it.
pub fn path_for(chart: &Path, portrayal: PortrayalRef) -> Option<PathBuf> {
    if std::env::var_os("RUSTCPN_NO_CACHE").is_some() {
        return None;
    }
    let style = match portrayal {
        PortrayalRef::Basic => "basic".to_string(),
        PortrayalRef::Mapbox(ic) => format!("mapbox {:016x} {:016x}", ic.style.fingerprint, ic.sprites.fingerprint),
        #[cfg(feature = "s101")]
        PortrayalRef::S101(_) => return None,
    };
    let stamp = |p: &Path| -> Option<String> {
        let m = std::fs::metadata(p).ok()?;
        let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some(format!("{} {} {}", p.display(), m.len(), t.as_nanos()))
    };
    let chart = std::fs::canonicalize(chart).ok()?;
    let exe = std::env::current_exe().ok().and_then(|e| stamp(&e)).unwrap_or_default();
    let key = format!("{FORMAT}\n{}\n{style}\n{exe}", stamp(&chart)?);
    let name = chart.file_stem().and_then(|s| s.to_str()).unwrap_or("chart");
    Some(dir()?.join(format!("{name}-{:016x}.bin", fnv(key.as_bytes()))))
}

/// `~/Library/Caches/RustCPN/charts` (macOS, iOS), `~/.cache/RustCPN/charts`
/// elsewhere, or under `%LOCALAPPDATA%` on Windows.
fn dir() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
    } else {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        if cfg!(any(target_os = "macos", target_os = "ios")) {
            home.join("Library/Caches")
        } else {
            std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or(home.join(".cache"))
        }
    };
    Some(base.join("RustCPN").join("charts"))
}

/// FNV-1a: stable across runs and Rust versions, unlike `DefaultHasher`.
pub fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// Writes each tile's (z, x, y) and load results. Old files for the same
/// chart (another key) are removed, so the cache keeps one per chart name.
pub fn write(path: &Path, tiles: &[((u32, u32, u32), &TileOut)]) -> anyhow::Result<()> {
    let mut w = W(Vec::new());
    w.0.extend_from_slice(MAGIC);
    w.u32(FORMAT);
    w.u64(tiles.len() as u64);
    for ((z, x, y), o) in tiles {
        w.u32(*z);
        w.u32(*x);
        w.u32(*y);
        w.pod(&o.symbols);
        w.u64(o.sprites.len() as u64);
        for (order, s, prio) in &o.sprites {
            w.u16(*order);
            w.0.extend_from_slice(bytemuck::bytes_of(s));
            w.0.push(*prio);
        }
        w.u64(o.labels.len() as u64);
        for l in &o.labels {
            w.f32s(&l.pos);
            w.u64(l.runs.len() as u64);
            for r in &l.runs {
                w.str(&r.text);
                w.f32s(&[r.size, r.dy]);
            }
            w.u32(l.color);
            w.u16(l.prio);
            w.f32s(&[l.min_zoom, l.offset[0], l.offset[1], l.align[0], l.align[1], l.angle]);
            w.0.push(l.level);
        }
        w.u64(o.features as u64);
        w.u64(o.places.len() as u64);
        for p in &o.places {
            w.str(&p.name);
            w.str(p.kind);
            w.f32s(&p.pos);
        }
        w.0.push(o.has_depth as u8);
        w.u64(o.gates.len() as u64);
        for g in &o.gates {
            w.f64s(g);
        }
        w.u64(o.twrtpt.len() as u64);
        for (id, pieces) in &o.twrtpt {
            w.u64(*id);
            w.u64(pieces.len() as u64);
            for piece in pieces {
                w.u64(piece.len() as u64);
                for p in piece {
                    w.f64s(p);
                }
            }
        }
    }
    let dir = path.parent().ok_or_else(|| anyhow::anyhow!("no folder"))?;
    std::fs::create_dir_all(dir)?;
    // Write beside, then rename: a file cut short never has the real name.
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    let mut z = flate2::write::ZlibEncoder::new(&mut f, flate2::Compression::fast());
    z.write_all(&w.0)?;
    z.finish()?;
    drop(f);
    std::fs::rename(&tmp, path)?;
    // The same chart under an older key.
    let stem = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.rsplit_once('-')).map(|(s, _)| format!("{s}-"));
    if let Some(stem) = stem {
        for e in std::fs::read_dir(dir)?.flatten() {
            let n = e.file_name();
            let n = n.to_string_lossy();
            if n.starts_with(&stem) && n.ends_with(".bin") && e.path() != path && n[stem.len()..].len() == 20 {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    Ok(())
}

/// The load results kept in `path`, by tile (z, x, y), if it is there and
/// whole.
pub fn read(path: &Path) -> Option<Vec<((u32, u32, u32), TileOut)>> {
    let f = std::fs::File::open(path).ok()?;
    // Streamed: the file is never all in memory as well as what it holds.
    let mut r = R(std::io::BufReader::with_capacity(1 << 16, flate2::read::ZlibDecoder::new(std::io::BufReader::new(f))));
    if r.take(8)?.as_slice() != MAGIC || r.u32()? != FORMAT {
        return None;
    }
    let n = r.u64()? as usize;
    let mut out = Vec::with_capacity(n.min(1 << 20));
    for _ in 0..n {
        let key = (r.u32()?, r.u32()?, r.u32()?);
        let mut o = TileOut { symbols: r.pod::<GpuSymbol>()?, ..Default::default() };
        let k = r.len()?;
        o.sprites.reserve(k);
        for _ in 0..k {
            let order = r.u16()?;
            let s: GpuSprite = bytemuck::pod_read_unaligned(&r.take(std::mem::size_of::<GpuSprite>())?);
            o.sprites.push((order, s, r.u8()?));
        }
        let k = r.len()?;
        o.labels.reserve(k);
        for _ in 0..k {
            let pos = [r.f32()?, r.f32()?];
            let runs = (0..r.len()?).map(|_| Some(TextRun { text: r.str()?, size: r.f32()?, dy: r.f32()? })).collect::<Option<_>>()?;
            let (color, prio) = (r.u32()?, r.u16()?);
            let f = [r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?];
            o.labels.push(Label {
                pos,
                runs,
                color,
                prio,
                min_zoom: f[0],
                offset: [f[1], f[2]],
                align: [f[3], f[4]],
                angle: f[5],
                level: r.u8()?,
            });
        }
        o.features = r.u64()? as usize;
        for _ in 0..r.len()? {
            let name = r.str()?;
            let kind = kind(&r.str()?);
            o.places.push(Place { name, kind, pos: [r.f32()?, r.f32()?] });
        }
        o.has_depth = r.u8()? != 0;
        for _ in 0..r.len()? {
            o.gates.push([r.f64()?, r.f64()?]);
        }
        for _ in 0..r.len()? {
            let id = r.u64()?;
            let pieces = (0..r.len()?)
                .map(|_| (0..r.len()?).map(|_| Some([r.f64()?, r.f64()?])).collect::<Option<Vec<_>>>())
                .collect::<Option<_>>()?;
            o.twrtpt.push((id, pieces));
        }
        out.push((key, o));
    }
    // Nothing may follow.
    r.0.read(&mut [0u8]).ok().filter(|&n| n == 0).map(|_| out)
}

/// The `&'static str` a place kind was written from: one of the search's
/// kinds (the layers below cover them all), else kept for good.
fn kind(s: &str) -> &'static str {
    const LAYERS: [&str; 19] = [
        "LNDRGN",
        "SEAARE",
        "BEACONS",
        "BOYS",
        "LIGHTHOUSES",
        "LIGHTS",
        "BRIDGE",
        "LNDMRK",
        "BUISGL",
        "SLCONS",
        "BERTHS",
        "RDOCAL",
        "HRBFAC",
        "SMCFAC",
        "MORFAC",
        "FAIRWY",
        "RESARE",
        "",
        "?",
    ];
    if let Some(k) = LAYERS.iter().map(|l| crate::search::kind_of(l)).find(|k| *k == s) {
        return k;
    }
    static OTHER: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut other = OTHER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = other.iter().find(|k| **k == s) {
        return k;
    }
    let k: &'static str = Box::leak(s.to_string().into_boxed_str());
    other.push(k);
    k
}

struct W(Vec<u8>);

impl W {
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f32s(&mut self, v: &[f32]) {
        for x in v {
            self.0.extend_from_slice(&x.to_le_bytes());
        }
    }
    fn f64s(&mut self, v: &[f64]) {
        for x in v {
            self.0.extend_from_slice(&x.to_le_bytes());
        }
    }
    fn str(&mut self, s: &str) {
        self.u64(s.len() as u64);
        self.0.extend_from_slice(s.as_bytes());
    }
    fn pod<T: bytemuck::Pod>(&mut self, v: &[T]) {
        self.u64(v.len() as u64);
        self.0.extend_from_slice(bytemuck::cast_slice(v));
    }
}

struct R<T: Read>(T);

impl<T: Read> R<T> {
    fn take(&mut self, n: usize) -> Option<Vec<u8>> {
        let mut b = vec![0u8; n];
        self.0.read_exact(&mut b).ok()?;
        Some(b)
    }
    fn arr<const N: usize>(&mut self) -> Option<[u8; N]> {
        let mut b = [0u8; N];
        self.0.read_exact(&mut b).ok()?;
        Some(b)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.arr::<1>()?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.arr()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.arr()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.arr()?))
    }
    /// A count, kept sane so a damaged file can't ask for a huge
    /// allocation (`take` reads before it trusts more).
    fn len(&mut self) -> Option<usize> {
        let n = self.u64()?;
        (n < 1 << 28).then_some(n as usize)
    }
    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_le_bytes(self.arr()?))
    }
    fn f64(&mut self) -> Option<f64> {
        Some(f64::from_le_bytes(self.arr()?))
    }
    fn str(&mut self) -> Option<String> {
        let n = self.len()?;
        String::from_utf8(self.take(n)?).ok()
    }
    fn pod<P: bytemuck::Pod>(&mut self) -> Option<Vec<P>> {
        let n = self.len()?;
        let b = self.take(n.checked_mul(std::mem::size_of::<P>())?)?;
        Some(b.chunks_exact(std::mem::size_of::<P>()).map(bytemuck::pod_read_unaligned).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_results_come_back_as_written() {
        let mut o = TileOut::default();
        o.symbols.push(GpuSymbol { pos: [1.0, 2.0], size: 3.0, min_zoom: 4.0, shape: 5, fill: 6, stroke: 7, _pad: 0 });
        o.sprites.push((9, bytemuck::Zeroable::zeroed(), 2));
        o.labels.push(Label {
            pos: [1.5, 2.5],
            runs: vec![TextRun { text: "Fl(2) 6s".into(), size: 12.0, dy: 0.5 }, TextRun { text: "å".into(), size: 9.0, dy: 2.0 }],
            color: 0xff00ff,
            prio: 77,
            min_zoom: 11.5,
            offset: [0.0, 1.0],
            align: [0.5, 0.0],
            level: 1,
            angle: 0.25,
        });
        o.features = 42;
        o.places.push(Place { name: "Hammarbyslussen".into(), kind: crate::search::kind_of("BOYS"), pos: [3.0, 4.0] });
        o.places.push(Place { name: "X".into(), kind: crate::search::kind_of("SOMETHING"), pos: [5.0, 6.0] });
        o.has_depth = true;
        o.gates.push([10.0, 20.0]);
        o.twrtpt.push((7, vec![vec![[1.0, 2.0], [3.0, 4.0]], vec![]]));
        let dir = std::env::temp_dir().join(format!("rustcpn-cache-test-{}", std::process::id()));
        let path = dir.join("chart-0123456789abcdef.bin");
        write(&path, &[((14, 1, 2), &o), ((10, 0, 0), &TileOut::default())]).unwrap();
        let back = read(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(back.len(), 2);
        let ((z, x, y), b) = &back[0];
        assert_eq!((*z, *x, *y), (14, 1, 2));
        assert_eq!(bytemuck::cast_slice::<_, u8>(&b.symbols), bytemuck::cast_slice::<_, u8>(&o.symbols));
        assert_eq!((b.sprites[0].0, b.sprites[0].2), (9, 2));
        let (l, m) = (&b.labels[0], &o.labels[0]);
        assert_eq!(
            (l.pos, l.color, l.prio, l.min_zoom, l.offset, l.align, l.level, l.angle),
            (m.pos, m.color, m.prio, m.min_zoom, m.offset, m.align, m.level, m.angle)
        );
        assert_eq!(l.runs.iter().map(|r| (r.text.as_str(), r.size, r.dy)).collect::<Vec<_>>(), [("Fl(2) 6s", 12.0, 0.5), ("å", 9.0, 2.0)]);
        assert_eq!(b.features, 42);
        assert_eq!(
            b.places.iter().map(|p| (p.name.as_str(), p.kind, p.pos)).collect::<Vec<_>>(),
            [("Hammarbyslussen", "Buoy", [3.0, 4.0]), ("X", "Feature", [5.0, 6.0])]
        );
        assert!(b.has_depth);
        assert_eq!(b.gates, o.gates);
        assert_eq!(b.twrtpt, o.twrtpt);
    }

    #[test]
    fn damaged_file_is_not_used() {
        let dir = std::env::temp_dir().join(format!("rustcpn-cache-test2-{}", std::process::id()));
        let path = dir.join("chart-0123456789abcdef.bin");
        let mut o = TileOut::default();
        o.labels.push(Label {
            pos: [0.0; 2],
            runs: vec![],
            color: 0,
            prio: 0,
            min_zoom: 0.0,
            offset: [0.0; 2],
            align: [0.0; 2],
            level: 0,
            angle: 0.0,
        });
        write(&path, &[((14, 1, 2), &o)]).unwrap();
        // Cut short (re-compressed so it still inflates).
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(std::fs::File::open(&path).unwrap()).read_to_end(&mut raw).unwrap();
        raw.truncate(raw.len() - 3);
        let mut z = flate2::write::ZlibEncoder::new(std::fs::File::create(&path).unwrap(), flate2::Compression::fast());
        z.write_all(&raw).unwrap();
        z.finish().unwrap();
        assert!(read(&path).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
