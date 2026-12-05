//! Mapbox GL sprite sheets (`symbols/sprites/{light,night}/sprite[@2x].{json,png}`).
//!
//! The 1× and 2× sheets have identical layouts at different resolutions, so
//! icon UVs are resolution independent and only the texture depends on the
//! display's pixel ratio. Day and night sheets have *different* layouts, so
//! every icon carries a UV rect for each.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value as J;

#[derive(Clone, Copy, Debug)]
pub struct Icon {
    /// Normalised UV rects (u0, v0, u1, v1) in the day and night sheets.
    pub uv_day: [f32; 4],
    pub uv_night: [f32; 4],
    /// Logical (1×) size in px, day and night.
    pub size_day: [f32; 2],
    pub size_night: [f32; 2],
}

pub struct SpriteIndex {
    pub icons: HashMap<String, Icon>,
    /// Hash of the sheets' indexes and image sizes (`scene::fingerprint`).
    pub fingerprint: u64,
}

fn read_index(path: &Path) -> anyhow::Result<(HashMap<String, [f32; 4]>, f32)> {
    let j: J = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let mut out = HashMap::new();
    let mut ratio = 1.0;
    for (name, r) in j.as_object().ok_or_else(|| anyhow::anyhow!("bad sprite index"))? {
        let f = |k: &str| r[k].as_f64().unwrap_or(0.0) as f32;
        ratio = r["pixelRatio"].as_f64().unwrap_or(1.0) as f32;
        out.insert(name.clone(), [f("x"), f("y"), f("width"), f("height")]);
    }
    Ok((out, ratio))
}

fn png_size(path: &Path) -> anyhow::Result<(u32, u32)> {
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path)?));
    let r = dec.read_info()?;
    Ok((r.info().width, r.info().height))
}

impl SpriteIndex {
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let sheet = |theme: &str| -> anyhow::Result<(HashMap<String, [f32; 4]>, f32, (u32, u32))> {
            let (idx, ratio) = read_index(&dir.join(theme).join("sprite@2x.json"))?;
            let size = png_size(&dir.join(theme).join("sprite@2x.png"))?;
            Ok((idx, ratio, size))
        };
        let (day, rd, sd) = sheet("light")?;
        let (night, rn, sn) = sheet("night")?;
        let mut stamp = Vec::new();
        for theme in ["light", "night"] {
            stamp.extend(std::fs::read(dir.join(theme).join("sprite@2x.json"))?);
        }
        stamp.extend(format!("{sd:?} {sn:?}").bytes());
        let uv =
            |r: [f32; 4], s: (u32, u32)| [r[0] / s.0 as f32, r[1] / s.1 as f32, (r[0] + r[2]) / s.0 as f32, (r[1] + r[3]) / s.1 as f32];
        let mut icons = HashMap::new();
        for (name, r) in &day {
            // Fall back to the day icon's size with an empty rect when the
            // night sheet lacks it.
            let (uvn, szn) = match night.get(name) {
                Some(n) => (uv(*n, sn), [n[2] / rn, n[3] / rn]),
                None => ([0.0; 4], [r[2] / rd, r[3] / rd]),
            };
            icons.insert(name.clone(), Icon { uv_day: uv(*r, sd), uv_night: uvn, size_day: [r[2] / rd, r[3] / rd], size_night: szn });
        }
        Ok(Self { icons, fingerprint: crate::scene::fingerprint(&stamp) })
    }
}

pub struct SheetImage {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8.
    pub rgba: Vec<u8>,
}

/// Load the day or night sheet at the resolution that suits `dpr`.
pub fn load_sheet(dir: &Path, theme: &str, dpr: f32) -> anyhow::Result<SheetImage> {
    let file = if dpr > 1.25 { "sprite@2x.png" } else { "sprite.png" };
    let mut dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(dir.join(theme).join(file))?));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info()?;
    let mut buf = vec![0; r.output_buffer_size().ok_or_else(|| anyhow::anyhow!("png too large"))?];
    let info = r.next_frame(&mut buf)?;
    let (w, h) = (info.width, info.height);
    let px = (w * h) as usize;
    let mut rgba = Vec::with_capacity(px * 4);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(&buf[..px * 4]),
        png::ColorType::Rgb => buf[..px * 3].chunks(3).for_each(|c| rgba.extend_from_slice(&[c[0], c[1], c[2], 255])),
        png::ColorType::GrayscaleAlpha => buf[..px * 2].chunks(2).for_each(|c| rgba.extend_from_slice(&[c[0], c[0], c[0], c[1]])),
        png::ColorType::Grayscale => buf[..px].iter().for_each(|&g| rgba.extend_from_slice(&[g, g, g, 255])),
        png::ColorType::Indexed => anyhow::bail!("palette PNG not expanded"),
    }
    for p in rgba.chunks_mut(4) {
        let a = p[3] as u32;
        for c in &mut p[..3] {
            *c = ((*c as u32 * a + 127) / 255) as u8;
        }
    }
    Ok(SheetImage { width: w, height: h, rgba })
}
