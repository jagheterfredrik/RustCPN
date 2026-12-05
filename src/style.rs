//! Chart styling: maps S-57 layers/attributes to draw instructions.
//!
//! Colours are palette *indices* (like S-52 colour tokens), so day/night
//! switching is a single uniform update on the GPU — no re-tessellation.

use crate::mvt::{Feature, GeomType};

// ---- Colour tokens -------------------------------------------------------
pub const BG: u32 = 0;
pub const LAND: u32 = 1;
pub const BUILTUP: u32 = 2;
pub const BUILDING: u32 = 3;
pub const DEPDRY: u32 = 4;
pub const DEP0: u32 = 5;
pub const DEP3: u32 = 6;
pub const DEP6: u32 = 7;
pub const COAST: u32 = 8;
pub const DEPCNT_SH: u32 = 9;
pub const DEPCNT_DP: u32 = 10;
pub const GREY: u32 = 11;
pub const MAGENTA: u32 = 12;
pub const GREEN: u32 = 13;
pub const RED: u32 = 14;
pub const YELLOW: u32 = 15;
pub const BLACK: u32 = 16;
pub const WHITE: u32 = 17;
pub const ROAD: u32 = 18;
pub const CABLE: u32 = 19;
pub const SOUNDING: u32 = 20;
pub const RAY: u32 = 21;
pub const HALO: u32 = 22;
pub const UNSURV: u32 = 23;
pub const TEXT: u32 = 24;
pub const WATERTEXT: u32 = 25;
pub const MAGENTA_T: u32 = 26;
pub const SOUNDING_SH: u32 = 27;
pub const PALETTE_LEN: usize = 256;

/// (h, s%, l%, alpha)
type Hsla = (f32, f32, f32, f32);

const DAY: [Hsla; 28] = [
    (210.0, 30.0, 90.0, 1.0),   // BG (no data)
    (60.0, 100.0, 86.0, 1.0),   // LAND
    (60.0, 50.0, 78.0, 1.0),    // BUILTUP
    (60.0, 1.0, 62.0, 1.0),     // BUILDING
    (120.0, 40.0, 61.0, 1.0),   // DEPDRY
    (210.0, 100.0, 80.0, 1.0),  // DEP0
    (210.0, 100.0, 93.0, 1.0),  // DEP3
    (210.0, 100.0, 100.0, 1.0), // DEP6
    (60.0, 35.0, 46.0, 1.0),    // COAST
    (210.0, 60.0, 55.0, 1.0),   // DEPCNT_SH
    (210.0, 30.0, 60.0, 1.0),   // DEPCNT_DP
    (60.0, 1.0, 45.0, 1.0),     // GREY
    (336.0, 91.0, 60.0, 1.0),   // MAGENTA
    (120.0, 100.0, 30.0, 1.0),  // GREEN
    (0.0, 100.0, 48.0, 1.0),    // RED
    (55.0, 100.0, 48.0, 1.0),   // YELLOW
    (0.0, 0.0, 8.0, 1.0),       // BLACK
    (0.0, 0.0, 100.0, 1.0),     // WHITE
    (60.0, 35.0, 70.0, 1.0),    // ROAD
    (300.0, 50.0, 45.0, 1.0),   // CABLE
    (210.0, 15.0, 52.0, 1.0),   // SOUNDING (deep)
    (0.0, 0.0, 0.0, 0.18),      // RAY
    (0.0, 0.0, 100.0, 0.85),    // HALO
    (0.0, 0.0, 80.0, 1.0),      // UNSURV
    (0.0, 0.0, 10.0, 1.0),      // TEXT
    (215.0, 70.0, 35.0, 1.0),   // WATERTEXT
    (336.0, 91.0, 65.0, 0.15),  // MAGENTA_T
    (210.0, 20.0, 30.0, 1.0),   // SOUNDING_SH (shallow, dark slate)
];

const NIGHT: [Hsla; 28] = [
    (0.0, 0.0, 3.0, 1.0),      // BG
    (40.0, 25.0, 13.0, 1.0),   // LAND
    (40.0, 20.0, 17.0, 1.0),   // BUILTUP
    (40.0, 5.0, 22.0, 1.0),    // BUILDING
    (120.0, 30.0, 12.0, 1.0),  // DEPDRY
    (210.0, 60.0, 14.0, 1.0),  // DEP0
    (215.0, 50.0, 8.0, 1.0),   // DEP3
    (220.0, 40.0, 4.0, 1.0),   // DEP6
    (40.0, 30.0, 32.0, 1.0),   // COAST
    (210.0, 45.0, 30.0, 1.0),  // DEPCNT_SH
    (210.0, 25.0, 22.0, 1.0),  // DEPCNT_DP
    (40.0, 5.0, 40.0, 1.0),    // GREY
    (336.0, 60.0, 40.0, 1.0),  // MAGENTA
    (120.0, 70.0, 30.0, 1.0),  // GREEN
    (0.0, 80.0, 40.0, 1.0),    // RED
    (55.0, 80.0, 38.0, 1.0),   // YELLOW
    (0.0, 0.0, 60.0, 1.0),     // BLACK (inverted for night)
    (0.0, 0.0, 30.0, 1.0),     // WHITE
    (40.0, 15.0, 25.0, 1.0),   // ROAD
    (300.0, 30.0, 35.0, 1.0),  // CABLE
    (0.0, 0.0, 45.0, 1.0),     // SOUNDING
    (0.0, 0.0, 100.0, 0.12),   // RAY
    (0.0, 0.0, 0.0, 0.85),     // HALO
    (0.0, 0.0, 12.0, 1.0),     // UNSURV
    (0.0, 0.0, 65.0, 1.0),     // TEXT
    (210.0, 50.0, 55.0, 1.0),  // WATERTEXT
    (336.0, 60.0, 40.0, 0.15), // MAGENTA_T
    (0.0, 0.0, 70.0, 1.0),     // SOUNDING_SH
];

fn hsl_to_srgb((h, s, l, a): Hsla) -> [f32; 4] {
    let (s, l) = (s / 100.0, l / 100.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = (h % 360.0) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [r + m, g + m, b + m, a]
}

/// Palette as sRGB RGBA (the render target is non-sRGB, so blending happens
/// in gamma space like in a browser).
pub fn palette(night: bool) -> [[f32; 4]; PALETTE_LEN] {
    let src = if night { &NIGHT } else { &DAY };
    let mut out = [[1.0, 0.0, 1.0, 1.0]; PALETTE_LEN];
    for (o, c) in out.iter_mut().zip(src.iter()) {
        *o = hsl_to_srgb(*c);
    }
    out
}

// ---- Draw instructions ---------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Dash {
    Solid = 0,
    Dashed = 1,
    Dotted = 2,
    Long = 3,
}

#[derive(Clone, Copy)]
pub enum Shape {
    Circle = 0,
    Square = 1,
    Triangle = 2,
    Diamond = 3,
    Plus = 4,
    Ring = 5,
    Bar = 6,
    Cross = 7,
}

pub struct TextRun {
    pub text: String,
    pub size: f32,
    /// Vertical offset in px (positive = down), e.g. for subscript decimals.
    pub dy: f32,
}

pub enum Draw {
    Fill {
        prio: u16,
        color: u32,
    },
    /// Width in screen pixels.
    Stroke {
        prio: u16,
        color: u32,
        width: f32,
        dash: Dash,
    },
    Symbol {
        shape: Shape,
        fill: u32,
        stroke: u32,
        size: f32,
        min_zoom: f32,
    },
    Label {
        runs: Vec<TextRun>,
        color: u32,
        prio: u16,
        min_zoom: f32,
        /// Offset from the anchor in px (label placed beside a symbol).
        offset: [f32; 2],
    },
}

fn colour_token(code: i64) -> u32 {
    match code {
        1 => WHITE,
        2 => BLACK,
        3 => RED,
        4 => GREEN,
        6 | 9 | 11 => YELLOW,
        12 | 13 => MAGENTA,
        _ => GREY,
    }
}

/// "10" for 10.0, "1.5" for 1.5.
fn fmt_m(v: f64) -> String {
    if v.fract() == 0.0 { format!("{v:.0}") } else { format!("{:.1}", v) }
}

fn run(text: impl Into<String>, size: f32) -> TextRun {
    TextRun { text: text.into(), size, dy: 0.0 }
}

/// S-52 style sounding: integer part, decimal as a lowered smaller digit.
fn sounding_runs(v: f64) -> Vec<TextRun> {
    if v < 31.0 && (v.fract() * 10.0).round() as i64 % 10 != 0 {
        let whole = v.trunc() as i64;
        let dec = ((v - v.trunc()) * 10.0).round() as i64;
        vec![run(whole.to_string(), 12.0), TextRun { text: dec.to_string(), size: 9.0, dy: 3.0 }]
    } else {
        vec![run(format!("{}", v.round() as i64), 12.0)]
    }
}

/// Depth in parentheses, decimal comma: "(9,3)", "(14)".
fn paren_depth(v: f64) -> String {
    let r = (v * 10.0).round() / 10.0;
    let s = if r.fract() == 0.0 { format!("{}", r as i64) } else { format!("{r:.1}").replace('.', ",") };
    format!("({s})")
}

fn join_words(parts: &[&str]) -> String {
    parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(" ")
}

pub fn style(layer: &str, f: &Feature) -> Vec<Draw> {
    use Draw::*;
    let gt = f.geom_type;
    let poly = gt == GeomType::Polygon;
    let line = gt == GeomType::Line;
    let point = gt == GeomType::Point;
    let mut d = Vec::new();
    let stroke = |prio, color, width, dash| Stroke { prio, color, width, dash };

    match layer {
        // ---------------- Areas ----------------
        "DEPARE" if poly => {
            let v = f.num("DRVAL1").unwrap_or(-1.0);
            let color = if v < 0.0 {
                DEPDRY
            } else if v < 3.0 {
                DEP0
            } else if v < 6.0 {
                DEP3
            } else {
                DEP6
            };
            d.push(Fill { prio: 10, color });
        }
        "UNSARE" if poly => d.push(Fill { prio: 11, color: UNSURV }),
        "TSEZNE" if poly => d.push(Fill { prio: 15, color: MAGENTA_T }),
        "LNDARE_POLYGON" if poly => d.push(Fill { prio: 20, color: LAND }),
        "BUAARE" if poly => d.push(Fill { prio: 21, color: BUILTUP }),
        "BUISGL" if poly => {
            d.push(Fill { prio: 22, color: BUILDING });
            d.push(stroke(45, GREY, 0.7, Dash::Solid));
        }
        "FAIRWY" if poly => d.push(stroke(60, GREY, 1.0, Dash::Dashed)),

        // ---------------- Lines ----------------
        "DEPCNT" if line => {
            let v = f.num("VALDCO").unwrap_or(0.0);
            let (c, dash) = if v <= 3.0 {
                (DEPCNT_SH, Dash::Dashed)
            } else if v < 10.0 {
                (DEPCNT_SH, Dash::Solid)
            } else {
                (DEPCNT_DP, Dash::Solid)
            };
            d.push(stroke(30, c, 0.9, dash));
            // The depth, written along the contour.
            if v > 0.0 {
                d.push(Label { runs: vec![run(fmt_m(v), 10.0)], color: c, prio: 70, min_zoom: 14.5, offset: [0.0, 0.0] });
            }
        }
        "ROADWY" => d.push(stroke(35, ROAD, 1.5, Dash::Solid)),
        "RAILWY" => d.push(stroke(36, GREY, 1.0, Dash::Long)),
        "COALNE" => d.push(stroke(40, COAST, 1.2, Dash::Solid)),
        "SLCONS" => d.push(stroke(41, GREY, 1.6, Dash::Solid)),
        "CBLSUB" | "PIPSOL" => d.push(stroke(50, CABLE, 1.0, Dash::Long)),
        "CBLOHD" => {
            d.push(stroke(51, GREY, 1.0, Dash::Long));
            // Overhead clearance along the cable: a hazard to masts.
            if let (true, Some(v)) = (line, f.num("VERCLR")) {
                d.push(Label {
                    runs: vec![run(format!("{} m", fmt_m(v)), 11.0)],
                    color: MAGENTA,
                    prio: 15,
                    min_zoom: 13.0,
                    offset: [0.0, 0.0],
                });
            }
        }
        "BRIDGE" if line => {
            d.push(stroke(55, COAST, 6.0, Dash::Solid));
            d.push(stroke(56, LAND, 4.0, Dash::Solid));
        }
        "NAVLNE" | "TWRTPT_LINE" => {
            d.push(stroke(60, GREY, 1.0, Dash::Dashed));
            if let (true, Some(o)) = (line && layer == "NAVLNE", f.num("ORIENT")) {
                d.push(Label {
                    runs: vec![run(format!("{}°", fmt_m(o)), 11.0)],
                    color: BLACK,
                    prio: 35,
                    min_zoom: 13.5,
                    offset: [0.0, 0.0],
                });
            }
        }
        "RECTRC" => {
            let dash = if f.num("CATTRK") == Some(2.0) { Dash::Dashed } else { Dash::Solid };
            d.push(stroke(60, GREY, 1.0, dash));
            // The track's bearing along it.
            if let (true, Some(o)) = (line, f.num("ORIENT")) {
                d.push(Label {
                    runs: vec![run(format!("{}°", fmt_m(o)), 11.0)],
                    color: BLACK,
                    prio: 35,
                    min_zoom: 13.5,
                    offset: [0.0, 0.0],
                });
            }
        }
        "FERYRT" => d.push(stroke(60, GREY, 1.0, Dash::Dotted)),
        "RESARE_LINE" => {
            let c = match f.str("RENDER_GROUP") {
                Some("RED") => MAGENTA,
                Some("GREEN") => GREEN,
                _ => GREY,
            };
            d.push(stroke(65, c, 1.2, Dash::Dashed));
        }
        "ACHARE_LINE" | "CBLARE_LINE" | "PIPARE_LINE" | "OSPARE_LINE" => d.push(stroke(65, MAGENTA, 1.2, Dash::Dashed)),
        "DRGARE_LINE" | "DMPGRD_LINE" | "MARCUL_LINE" => d.push(stroke(65, GREY, 1.0, Dash::Dashed)),
        "RDOCAL" if line => d.push(stroke(66, MAGENTA, 1.0, Dash::Solid)),
        "LIGHT_SECTORS" => match f.str("TYPE") {
            Some("sector") => {
                let c = match f.list_first("COLOUR") {
                    Some(3) => RED,
                    Some(4) => GREEN,
                    _ => YELLOW,
                };
                d.push(stroke(70, c, 3.5, Dash::Solid));
            }
            _ => d.push(stroke(69, RAY, 1.0, Dash::Dashed)),
        },

        // ---------------- Point symbols ----------------
        "LNDARE_POINT" if point => d.push(Symbol { shape: Shape::Circle, fill: LAND, stroke: COAST, size: 5.0, min_zoom: 12.0 }),
        "BUISGL" if point => d.push(Symbol { shape: Shape::Square, fill: BUILDING, stroke: GREY, size: 4.0, min_zoom: 13.5 }),
        "UWTROC" => d.push(Symbol {
            shape: Shape::Plus,
            fill: BLACK,
            stroke: BLACK,
            size: 8.0,
            min_zoom: if f.num("PRIO") == Some(1.0) { 12.0 } else { 13.5 },
        }),
        "WRECKS" => {
            d.push(Symbol { shape: Shape::Cross, fill: BLACK, stroke: BLACK, size: 8.0, min_zoom: 12.0 });
            // Label: "Wk (depth)", "Masts" for CATWRK 4.
            let cat = f.num("CATWRK").map(|v| v as i64).or(f.list_first("CATWRK"));
            let val = f.num("VALSOU");
            if val.is_some() || cat == Some(4) || cat.is_none() {
                let masts = if cat == Some(4) { "Masts" } else { "" };
                let wk = if cat.is_none() || (cat == Some(2) && val.is_some()) { "Wk" } else { "" };
                let text = join_words(&[masts, wk, &val.map(paren_depth).unwrap_or_default()]);
                if !text.is_empty() {
                    d.push(Label { runs: vec![run(text, 11.0)], color: BLACK, prio: 40, min_zoom: 13.5, offset: [8.0, 8.0] });
                }
            }
        }
        "OBSTRN" if point => {
            d.push(Symbol { shape: Shape::Ring, fill: GREY, stroke: GREY, size: 10.0, min_zoom: 13.0 });
            // Label: "Obstn" (by CATOBS) and "(depth)" beside the symbol.
            let cat = f.list_first("CATOBS").or(f.num("CATOBS").map(|v| v as i64));
            let name = match cat {
                Some(1 | 5 | 7 | 9 | 10) => "",
                Some(2) => "Well",
                Some(8) => "Ice boom",
                _ => "Obstn",
            };
            let text = join_words(&[name, &f.num("VALSOU").map(paren_depth).unwrap_or_default()]);
            if !text.is_empty() {
                let min_zoom = if f.num("PRIO") == Some(1.0) { 13.5 } else { 14.0 };
                d.push(Label { runs: vec![run(text, 11.0)], color: BLACK, prio: 40, min_zoom, offset: [8.0, 8.0] });
            }
        }
        "MORFAC" => d.push(Symbol { shape: Shape::Square, fill: BLACK, stroke: BLACK, size: 4.0, min_zoom: 13.0 }),
        "LNDMRK" => d.push(Symbol { shape: Shape::Ring, fill: BLACK, stroke: BLACK, size: 9.0, min_zoom: 11.0 }),
        "BOYS" | "BEACONS" => {
            let c = f.list_first("COLOUR").map(colour_token).unwrap_or(GREY);
            let shp = f.num("BOYSHP").or(f.num("BCNSHP")).unwrap_or(0.0) as i64;
            let shape = if layer == "BEACONS" {
                Shape::Bar
            } else {
                match shp {
                    1 => Shape::Triangle,
                    2 => Shape::Square,
                    3 => Shape::Circle,
                    4 => Shape::Diamond,
                    _ => Shape::Bar,
                }
            };
            d.push(Symbol { shape, fill: c, stroke: BLACK, size: 12.0, min_zoom: 10.0 });
            // Labels: colour letters ("R", "G", "BYB") beside the mark, and
            // name / light characteristic ("Q G") below it.
            if let Some(t) = f.str("COLOUR_TEXT").filter(|s| !s.is_empty()) {
                d.push(Label { runs: vec![run(t, 11.0)], color: BLACK, prio: 30, min_zoom: 12.5, offset: [9.0, -4.0] });
            }
            let mut y = 12.0;
            if let Some(n) = f.str("OBJNAM").filter(|s| !s.is_empty()) {
                d.push(Label { runs: vec![run(n, 11.0)], color: BLACK, prio: 25, min_zoom: 12.5, offset: [-6.0, y] });
                y += 13.0;
            }
            if let Some(t) = f.str("LIGHTS_TEXT").filter(|s| !s.is_empty()) {
                d.push(Label { runs: vec![run(t, 11.0)], color: BLACK, prio: 25, min_zoom: 12.5, offset: [-6.0, y] });
            }
        }
        "LIGHTS" => d.push(Symbol { shape: Shape::Diamond, fill: MAGENTA, stroke: MAGENTA, size: 9.0, min_zoom: 10.0 }),
        "LIGHTHOUSES" => {
            d.push(Symbol { shape: Shape::Diamond, fill: MAGENTA, stroke: BLACK, size: 13.0, min_zoom: 9.0 });
            let mut runs = Vec::new();
            if let Some(n) = f.str("OBJNAM").filter(|s| !s.is_empty()) {
                runs.push(run(n, 12.0));
            }
            if let Some(t) = f.str("LIGHTS_TEXT").filter(|s| !s.is_empty()) {
                if !runs.is_empty() {
                    runs.push(run("  ", 12.0));
                }
                runs.push(run(t, 11.0));
            }
            if !runs.is_empty() {
                d.push(Label { runs, color: MAGENTA, prio: 5, min_zoom: 11.0, offset: [10.0, -10.0] });
            }
        }

        // ---------------- Text ----------------
        "SOUNDG" => {
            if let Some(v) = f.num("ZVALUE") {
                let color = if v < 6.0 { SOUNDING_SH } else { SOUNDING };
                d.push(Label { runs: sounding_runs(v), color, prio: 50, min_zoom: 12.5, offset: [0.0, 0.0] });
            }
        }
        "SBDARE" => {
            if let Some(t) = f.str("TEXT").filter(|s| !s.is_empty()) {
                d.push(Label { runs: vec![run(t, 10.0)], color: GREY, prio: 60, min_zoom: 14.0, offset: [0.0, 0.0] });
            }
        }
        "SEAARE_POINT" | "LNDRGN_POINT" => {
            if let Some(n) = f.str("OBJNAM").filter(|s| !s.is_empty()) {
                let sea = layer == "SEAARE_POINT";
                let p = f.num("PRIO").unwrap_or(3.0);
                d.push(Label {
                    runs: vec![run(n, if p <= 1.0 { 13.0 } else { 11.5 })],
                    color: if sea { WATERTEXT } else { TEXT },
                    prio: 10 + p as u16,
                    min_zoom: 10.0 + p as f32,
                    offset: [0.0, 0.0],
                });
            }
        }
        "CTNARE" | "RESARE_POINT" => {
            if let Some(s) = f.str("MAX_SPEED").filter(|s| !s.is_empty()) {
                d.push(Label { runs: vec![run(format!("{s} kn"), 11.0)], color: MAGENTA, prio: 20, min_zoom: 12.5, offset: [0.0, 0.0] });
            }
        }
        _ => {}
    }
    d
}
