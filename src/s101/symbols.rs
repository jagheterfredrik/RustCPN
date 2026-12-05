//! Rasterises the catalogue's SVG symbols, symbolised line styles and area
//! fills into sprite sheets (day and night, 1× and 2×) with one layout, so
//! the GPU sprite and pattern pipelines can draw them.

use std::collections::HashMap;

use resvg::tiny_skia::{self, Pixmap, Transform};
use resvg::usvg;

use super::catalogue::{Catalogue, LineStyle};
use crate::sprites::{Icon, SheetImage};

/// Logical px per mm of symbol size (S-52 draws at about 0.32 mm a pixel).
pub const MM_PX: f32 = 3.3;

struct Symbol {
    tree: usvg::Tree,
    /// Maps the parsed tree's px back to the symbol's mm coordinates.
    k0: f32,
    min: [f32; 2],
    /// Distance from the pivot to the farthest edge, mm (x, y).
    half: [f32; 2],
}

/// What goes in one sheet cell.
enum Art {
    Symbol(String),
    Line(Vec<LineStyle>, [f32; 2]),
    Fill { symbol: String, size: [f32; 2], stagger: f32 },
}

struct Cell {
    art: Art,
    /// Logical size and position.
    size: [u32; 2],
    pos: [u32; 2],
}

pub struct Sheets {
    pub icons: HashMap<String, Icon>,
    cells: Vec<Cell>,
    width: u32,
    height: u32,
    /// Per palette ("Day", "Night"): parsed symbols and colours.
    themes: HashMap<String, (HashMap<String, Symbol>, HashMap<String, [u8; 3]>)>,
}

fn parse_symbol(svg: &str, css: &str) -> Option<Symbol> {
    let vb: Vec<f32> = {
        let i = svg.find("viewBox=\"")? + 9;
        let j = svg[i..].find('"')? + i;
        svg[i..j].split(|c: char| c == ' ' || c == ',').filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect()
    };
    if vb.len() != 4 || vb[2] <= 0.0 || vb[3] <= 0.0 {
        return None;
    }
    let opt = usvg::Options { style_sheet: Some(css.to_string()), ..Default::default() };
    let tree = usvg::Tree::from_str(svg, &opt).ok()?;
    let k0 = tree.size().width() / vb[2];
    let half = [vb[0].abs().max((vb[0] + vb[2]).abs()), vb[1].abs().max((vb[1] + vb[3]).abs())];
    Some(Symbol { tree, k0, min: [vb[0], vb[1]], half })
}

fn draw_symbol(pm: &mut Pixmap, s: &Symbol, at: [f32; 2], px_per_mm: f32) {
    // tree px → mm: p / k0 + min; mm → sheet px: at + mm * px_per_mm.
    let k = px_per_mm / s.k0;
    let t = Transform::from_row(k, 0.0, 0.0, k, at[0] + s.min[0] * px_per_mm, at[1] + s.min[1] * px_per_mm);
    resvg::render(&s.tree, t, &mut pm.as_mut());
}

fn paint(rgb: [u8; 3]) -> tiny_skia::Paint<'static> {
    let mut p = tiny_skia::Paint::default();
    p.set_color_rgba8(rgb[0], rgb[1], rgb[2], 255);
    p.anti_alias = true;
    p
}

/// Length (mm) and half-height (mm) of one repeat of a line style.
fn line_extent(parts: &[LineStyle], half_of: impl Fn(&str) -> Option<[f32; 2]>) -> [f32; 2] {
    let mut len = 0.0f32;
    let mut half = 0.0f32;
    for p in parts {
        len = len.max(p.interval);
        if let Some(pen) = &p.pen {
            half = half.max(p.offset.abs() + pen.width / 2.0);
        }
        for (s, _) in &p.symbols {
            if let Some(h) = half_of(s) {
                half = half.max(p.offset.abs() + h[0].max(h[1]));
            }
        }
    }
    [if len > 0.0 { len } else { 10.0 }, half.max(0.2)]
}

/// Whether a line style needs a pattern image (symbols, several parts or
/// an irregular dash pattern), rather than a plain GPU stroke.
pub fn needs_pattern(parts: &[LineStyle]) -> bool {
    parts.len() > 1 || parts.iter().any(|p| !p.symbols.is_empty() || p.dashes.len() > 1 || p.pen.is_none())
}

impl Sheets {
    pub fn build(cat: &Catalogue) -> Self {
        let mut themes = HashMap::new();
        for theme in ["Day", "Night"] {
            let css = cat.css.get(theme).or_else(|| cat.css.get("Day")).cloned().unwrap_or_default();
            let mut syms = HashMap::new();
            for (name, path) in &cat.symbols {
                if let Ok(svg) = std::fs::read_to_string(path) {
                    if let Some(s) = parse_symbol(&svg, &css) {
                        syms.insert(name.clone(), s);
                    }
                }
            }
            let colors = cat.palettes.get(theme).or_else(|| cat.palettes.get("Day")).cloned().unwrap_or_default();
            themes.insert(theme.to_string(), (syms, colors));
        }
        let day = &themes["Day"].0;
        let half_of = |s: &str| day.get(s).map(|s| s.half);

        let mut cells = Vec::new();
        let mut names = Vec::new();
        let px = |mm: f32| ((mm * MM_PX).ceil() as u32).max(1) + 2;
        let mut syms: Vec<&String> = day.keys().collect();
        syms.sort();
        for name in syms {
            let h = day[name].half;
            cells.push(Cell { art: Art::Symbol(name.clone()), size: [px(2.0 * h[0]), px(2.0 * h[1])], pos: [0, 0] });
            names.push(format!("sym:{name}"));
        }
        let mut lines: Vec<(&String, &Vec<LineStyle>)> = cat.line_styles.iter().filter(|(_, p)| needs_pattern(p)).collect();
        lines.sort_by_key(|l| l.0);
        for (name, parts) in lines {
            let e = line_extent(parts, half_of);
            let size = [((e[0] * MM_PX).round() as u32).max(2), ((2.0 * e[1] * MM_PX).ceil() as u32).max(2)];
            cells.push(Cell { art: Art::Line(parts.clone(), e), size, pos: [0, 0] });
            names.push(format!("ls:{name}"));
        }
        let mut fills: Vec<_> = cat.area_fills.iter().collect();
        fills.sort_by_key(|f| f.0);
        for (name, f) in fills {
            let w = f.v1[0].abs().max(1.0);
            let h = f.v2[1].abs().max(1.0);
            let stagger = f.v2[0];
            let rows = if stagger.abs() > 0.01 { 2.0 } else { 1.0 };
            let size = [((w * MM_PX).round() as u32).max(2), ((h * rows * MM_PX).round() as u32).max(2)];
            cells.push(Cell { art: Art::Fill { symbol: f.symbol.clone(), size: [w, h], stagger }, size, pos: [0, 0] });
            names.push(format!("af:{name}"));
        }

        // Shelf packing, tallest first; logical px, doubled for the 2× sheet.
        let mut order: Vec<usize> = (0..cells.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(cells[i].size[1]));
        let width = 1024u32.max(cells.iter().map(|c| c.size[0] + 2).max().unwrap_or(0));
        let (mut x, mut y, mut row) = (1u32, 1u32, 0u32);
        for i in order {
            let s = cells[i].size;
            if x + s[0] + 1 > width {
                x = 1;
                y += row + 1;
                row = 0;
            }
            cells[i].pos = [x, y];
            x += s[0] + 1;
            row = row.max(s[1]);
        }
        let height = (y + row + 1).next_power_of_two();

        let mut icons = HashMap::new();
        for (c, name) in cells.iter().zip(names) {
            let uv = [
                c.pos[0] as f32 / width as f32,
                c.pos[1] as f32 / height as f32,
                (c.pos[0] + c.size[0]) as f32 / width as f32,
                (c.pos[1] + c.size[1]) as f32 / height as f32,
            ];
            let size = [c.size[0] as f32, c.size[1] as f32];
            icons.insert(name, Icon { uv_day: uv, uv_night: uv, size_day: size, size_night: size });
        }
        Sheets { icons, cells, width, height, themes }
    }

    /// The sheet for `theme` ("light" or "night") at the resolution that
    /// suits `dpr`.
    pub fn sheet(&self, theme: &str, dpr: f32) -> SheetImage {
        let scale = if dpr > 1.25 { 2u32 } else { 1 };
        let key = if theme == "night" { "Night" } else { "Day" };
        let (syms, colors) = &self.themes[key];
        let (w, h) = (self.width * scale, self.height * scale);
        let Some(mut pm) = Pixmap::new(w, h) else {
            return SheetImage { width: 1, height: 1, rgba: vec![0; 4] };
        };
        let s = scale as f32;
        let ppm = MM_PX * s;
        for c in &self.cells {
            let (cx, cy) = (c.pos[0] as f32 * s, c.pos[1] as f32 * s);
            let (cw, ch) = (c.size[0] as f32 * s, c.size[1] as f32 * s);
            let Some(mut cell) = Pixmap::new(cw.max(1.0) as u32, ch.max(1.0) as u32) else { continue };
            match &c.art {
                Art::Symbol(name) => {
                    if let Some(sym) = syms.get(name) {
                        draw_symbol(&mut cell, sym, [cw / 2.0, ch / 2.0], ppm);
                    }
                }
                Art::Line(parts, e) => {
                    let mid = ch / 2.0;
                    for p in parts {
                        let yc = mid + p.offset * ppm;
                        if let Some(pen) = &p.pen {
                            let rgb = colors.get(&pen.color).copied().unwrap_or([0, 0, 0]);
                            let th = (pen.width * ppm).max(1.0);
                            let spans: Vec<(f32, f32)> =
                                if p.dashes.is_empty() { vec![(0.0, e[0])] } else { p.dashes.clone() };
                            for (start, len) in spans {
                                if let Some(r) = tiny_skia::Rect::from_xywh(start * ppm, yc - th / 2.0, (len * ppm).max(1.0), th) {
                                    cell.fill_rect(r, &paint(rgb), Transform::identity(), None);
                                }
                            }
                        }
                        for (name, pos) in &p.symbols {
                            if let Some(sym) = syms.get(name) {
                                draw_symbol(&mut cell, sym, [pos * ppm, yc], ppm);
                            }
                        }
                    }
                }
                Art::Fill { symbol, size, stagger } => {
                    if let Some(sym) = syms.get(symbol) {
                        let (tw, th) = (size[0] * ppm, size[1] * ppm);
                        let mut at = vec![[tw / 2.0, th / 2.0]];
                        if stagger.abs() > 0.01 {
                            at.push([(tw / 2.0 + stagger * ppm).rem_euclid(tw), th * 1.5]);
                        }
                        for a in at {
                            for dx in [-cw, 0.0, cw] {
                                for dy in [-ch, 0.0, ch] {
                                    draw_symbol(&mut cell, sym, [a[0] + dx, a[1] + dy], ppm);
                                }
                            }
                        }
                    }
                }
            }
            pm.draw_pixmap(cx as i32, cy as i32, cell.as_ref(), &tiny_skia::PixmapPaint::default(), Transform::identity(), None);
        }
        // tiny-skia pixmaps are premultiplied RGBA, as the sheets must be.
        SheetImage { width: w, height: h, rgba: pm.take() }
    }
}
