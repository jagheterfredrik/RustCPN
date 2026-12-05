//! Text: glyphs rasterised at their exact on-screen pixel size (no scaling,
//! so they stay as crisp as the font rasteriser makes them), snapped to the
//! pixel grid, with a pre-dilated halo. Labels are laid out once and
//! decluttered per frame.

use std::collections::{BTreeSet, HashMap};

use bytemuck::{Pod, Zeroable};

use crate::scene::Label;
use crate::style::HALO;

pub const ATLAS_W: u32 = 2048;
/// Halo width in logical px.
const HALO_PX: f32 = 1.5;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct GpuGlyph {
    pub anchor: [f32; 2],
    /// Top-left of the quad relative to the (pixel-snapped) anchor, physical px.
    pub offset: [f32; 2],
    /// Quad size, physical px (= atlas texels, sampled 1:1).
    pub size: [f32; 2],
    pub uv: [f32; 4],
    pub color: u32,
    pub halo: u32,
}

struct GlyphInfo {
    uv: [u32; 4], // x, y, w, h in atlas texels (incl. halo padding)
    xmin: i32,    // left edge of bitmap relative to pen, px
    top: i32,     // top edge of bitmap relative to baseline (y down), px
    advance: f32,
}

pub struct Atlas {
    pub width: u32,
    pub height: u32,
    /// RG8: R = glyph coverage, G = halo coverage.
    pub pixels: Vec<u8>,
    glyphs: HashMap<(char, u32), GlyphInfo>,
    pub dpr: f32,
}

fn load_font() -> anyhow::Result<fontdue::Font> {
    // A font shipped beside the program (`fonts/*.ttf|otf`) wins; then the
    // system's. Medium weight reads much better on a busy chart than Regular.
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("fonts"))) {
        let mut own: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().filter_map(|e| Some(e.ok()?.path())).collect();
        own.sort();
        candidates.extend(own.into_iter().filter(|p| p.extension().is_some_and(|x| x == "ttf" || x == "otf")));
    }
    candidates.extend(
        [
            "/System/Library/Fonts/HelveticaNeue.ttc",
            // iOS keeps its fonts here.
            "/System/Library/Fonts/Core/HelveticaNeue.ttc",
            "/System/Library/Fonts/Core/Helvetica.ttc",
            "/System/Library/Fonts/Core/Avenir.ttc",
            "/System/Library/Fonts/CoreUI/SFUI.ttf",
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "C:\\Windows\\Fonts\\segoeui.ttf",
        ]
        .map(std::path::PathBuf::from),
    );
    let load = |bytes: &[u8], idx: u32| {
        fontdue::Font::from_bytes(bytes, fontdue::FontSettings { collection_index: idx, scale: 24.0, ..Default::default() }).ok()
    };
    for path in &candidates {
        let Ok(bytes) = std::fs::read(path) else { continue };
        // In a collection, take its Medium face if it has one.
        let mut first = None;
        for idx in 0..32 {
            let Some(f) = load(&bytes, idx) else { break };
            if f.name().is_some_and(|n| n.contains("Medium") && !n.contains("Italic")) {
                return Ok(f);
            }
            first.get_or_insert(f);
        }
        if let Some(f) = first {
            return Ok(f);
        }
    }
    // Last resort: the font egui ships.
    eprintln!("text: no system font found; using egui's");
    let fonts = egui::FontDefinitions::default();
    let data = fonts.font_data.values().find(|d| load(&d.font, d.index).is_some()).ok_or_else(|| anyhow::anyhow!("no usable font found"))?;
    load(&data.font, data.index).ok_or_else(|| anyhow::anyhow!("no usable font found"))
}

/// Physical pixel size key for a logical text size.
fn px_key(size: f32, dpr: f32) -> u32 {
    (size * dpr).round().max(1.0) as u32
}

/// Coverage bitmap padded by `pad`, plus a soft dilation of it for the halo.
fn with_halo(cov: &[u8], w: usize, h: usize, pad: usize, radius: f32) -> (Vec<u8>, usize, usize) {
    let (ow, oh) = (w + 2 * pad, h + 2 * pad);
    let mut fill = vec![0u8; ow * oh];
    for y in 0..h {
        fill[(y + pad) * ow + pad..(y + pad) * ow + pad + w].copy_from_slice(&cov[y * w..y * w + w]);
    }
    let r = radius.ceil() as i32;
    let mut out = vec![0u8; ow * oh * 2];
    for y in 0..oh as i32 {
        for x in 0..ow as i32 {
            let mut halo = 0.0f32;
            for dy in -r..=r {
                for dx in -r..=r {
                    let (sx, sy) = (x + dx, y + dy);
                    if sx < 0 || sy < 0 || sx >= ow as i32 || sy >= oh as i32 {
                        continue;
                    }
                    let c = fill[sy as usize * ow + sx as usize] as f32 / 255.0;
                    let falloff = (radius + 0.5 - ((dx * dx + dy * dy) as f32).sqrt()).clamp(0.0, 1.0);
                    halo = halo.max(c * falloff);
                }
            }
            let i = y as usize * ow + x as usize;
            out[i * 2] = fill[i];
            out[i * 2 + 1] = (halo * 255.0).round() as u8;
        }
    }
    (out, ow, oh)
}

impl Atlas {
    pub fn build(labels: &[Label], dpr: f32) -> anyhow::Result<Atlas> {
        let font = load_font()?;
        let mut wanted: BTreeSet<(char, u32)> = BTreeSet::new();
        for l in labels {
            for r in &l.runs {
                let k = px_key(r.size, dpr);
                wanted.extend(r.text.chars().map(|c| (c, k)));
            }
        }
        let radius = HALO_PX * dpr;
        let pad = radius.ceil() as usize + 1;
        use rayon::prelude::*;
        let rendered: Vec<_> = wanted
            .par_iter()
            .map(|&(c, px)| {
                let (m, cov) = font.rasterize(c, px as f32);
                let (bmp, w, h) = with_halo(&cov, m.width, m.height, pad, radius);
                ((c, px), m, bmp, w, h)
            })
            .collect();

        // Shelf packing, tallest first for less waste.
        let mut order: Vec<usize> = (0..rendered.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(rendered[i].4));
        let mut glyphs = HashMap::new();
        let (mut x, mut y, mut row_h) = (0u32, 0u32, 0u32);
        let mut placed = Vec::new();
        for i in order {
            let (key, m, _, w, h) = &rendered[i];
            let (w32, h32) = (*w as u32, *h as u32);
            if x + w32 > ATLAS_W {
                x = 0;
                y += row_h + 1;
                row_h = 0;
            }
            glyphs.insert(
                *key,
                GlyphInfo {
                    uv: [x, y, w32, h32],
                    xmin: m.xmin - pad as i32,
                    top: -(m.ymin + m.height as i32) - pad as i32,
                    advance: m.advance_width,
                },
            );
            placed.push((i, x, y));
            x += w32 + 1;
            row_h = row_h.max(h32);
        }
        let height = (y + row_h + 1).next_power_of_two();
        let mut pixels = vec![0u8; (ATLAS_W * height * 2) as usize];
        for (i, px, py) in placed {
            let (_, _, bmp, w, h) = &rendered[i];
            for row in 0..*h {
                let dst = (((py as usize + row) * ATLAS_W as usize) + px as usize) * 2;
                pixels[dst..dst + w * 2].copy_from_slice(&bmp[row * w * 2..(row + 1) * w * 2]);
            }
        }
        Ok(Atlas { width: ATLAS_W, height, pixels, glyphs, dpr })
    }
}

pub struct LaidOut {
    pub anchor: [f32; 2],
    pub min_zoom: f32,
    /// Collision box relative to the anchor, logical px: x0, y0, x1, y1.
    pub bbox: [f32; 4],
    pub glyphs: std::ops::Range<usize>,
    pub level: u8,
}

pub struct Labels {
    pub items: Vec<LaidOut>,
    pub glyphs: Vec<GpuGlyph>,
}

pub fn layout(labels: &[Label], atlas: &Atlas) -> Labels {
    let dpr = atlas.dpr;
    let mut items = Vec::with_capacity(labels.len());
    let mut glyphs = Vec::new();
    for l in labels {
        let start = glyphs.len();
        // Everything in physical px here.
        let mut pen = 0.0f32;
        let (mut top, mut bottom) = (f32::MAX, f32::MIN);
        for r in &l.runs {
            let key = px_key(r.size, dpr);
            let size = key as f32;
            let dy = (r.dy * dpr).round();
            for c in r.text.chars() {
                let Some(g) = atlas.glyphs.get(&(c, key)) else { continue };
                if g.uv[2] > 0 && !c.is_whitespace() {
                    glyphs.push(GpuGlyph {
                        anchor: l.pos,
                        offset: [pen.round() + g.xmin as f32, g.top as f32 + dy],
                        size: [g.uv[2] as f32, g.uv[3] as f32],
                        uv: [
                            g.uv[0] as f32 / atlas.width as f32,
                            g.uv[1] as f32 / atlas.height as f32,
                            (g.uv[0] + g.uv[2]) as f32 / atlas.width as f32,
                            (g.uv[1] + g.uv[3]) as f32 / atlas.height as f32,
                        ],
                        color: l.color,
                        halo: HALO,
                    });
                }
                top = top.min(-size * 0.72 + dy);
                bottom = bottom.max(size * 0.05 + dy);
                pen += g.advance;
            }
        }
        if glyphs.len() == start {
            continue;
        }
        // The aligned point of the text box sits at the anchor plus offset.
        let dx = l.offset[0] * dpr - pen * l.align[0];
        let dy = l.offset[1] * dpr - (top + (bottom - top) * l.align[1]);
        let (dx, dy) = (dx.round(), dy.round());
        for g in &mut glyphs[start..] {
            g.offset[0] += dx;
            g.offset[1] += dy;
        }
        let m = 1.0 * dpr;
        items.push(LaidOut {
            anchor: l.pos,
            min_zoom: l.min_zoom,
            bbox: [
                (dx - m) / dpr,
                (top + dy - m) / dpr,
                (dx + pen + m) / dpr,
                (bottom + dy + m) / dpr,
            ],
            glyphs: start..glyphs.len(),
            level: l.level,
        });
    }
    Labels { items, glyphs }
}

/// Greedy label placement in priority order using a coarse screen grid.
pub fn declutter(
    labels: &Labels,
    out: &mut Vec<GpuGlyph>,
    project: impl Fn([f32; 2]) -> [f32; 2],
    viewport: [f32; 2],
    zoom: f32,
    // Whether a label's level is the one being drawn at its position.
    shown: impl Fn(u8, [f32; 2]) -> bool,
) {
    const CELL: f32 = 48.0;
    out.clear();
    let gw = (viewport[0] / CELL).ceil() as usize + 1;
    let gh = (viewport[1] / CELL).ceil() as usize + 1;
    let mut grid: Vec<Vec<[f32; 4]>> = vec![Vec::new(); gw * gh];
    'labels: for l in &labels.items {
        if zoom < l.min_zoom {
            continue;
        }
        let s = project(l.anchor);
        let b = [s[0] + l.bbox[0], s[1] + l.bbox[1], s[0] + l.bbox[2], s[1] + l.bbox[3]];
        if b[2] < 0.0 || b[3] < 0.0 || b[0] > viewport[0] || b[1] > viewport[1] {
            continue;
        }
        if !shown(l.level, l.anchor) {
            continue;
        }
        let cx0 = (b[0].max(0.0) / CELL) as usize;
        let cy0 = (b[1].max(0.0) / CELL) as usize;
        let cx1 = ((b[2] / CELL) as usize).min(gw - 1);
        let cy1 = ((b[3] / CELL) as usize).min(gh - 1);
        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                for o in &grid[cy * gw + cx] {
                    if b[0] < o[2] && b[2] > o[0] && b[1] < o[3] && b[3] > o[1] {
                        continue 'labels;
                    }
                }
            }
        }
        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                grid[cy * gw + cx].push(b);
            }
        }
        out.extend_from_slice(&labels.glyphs[l.glyphs.clone()]);
    }
}
