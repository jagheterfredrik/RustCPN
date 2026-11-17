//! Level-of-detail: decides per frame which zoom level's tiles to draw where.
//!
//! Levels are ranked by closeness to the camera zoom. The best level draws
//! first and then marks its tiles in the stencil buffer; each following level
//! only draws where nothing has been drawn yet. This fills gaps (areas the
//! best level has no tiles for) without double-drawing. Blocks that are
//! off-screen, or entirely covered by a better level, are skipped on the CPU.

use std::ops::Range;

use crate::scene::{DrawRange, Scene, TILE};

pub struct Pass {
    pub fills: Vec<DrawRange>,
    pub pat_fills: Vec<DrawRange>,
    pub pat_lines: Vec<DrawRange>,
    pub lines: Vec<DrawRange>,
    pub symbols: Vec<Range<u32>>,
    pub sprites: Vec<Range<u32>>,
    /// Tile rects to write into the stencil mask after this level is drawn.
    pub cover: Vec<Range<u32>>,
}

pub struct FramePlan {
    pub passes: Vec<Pass>,
    pub blocks_drawn: usize,
}

pub struct Lod {
    /// Level indices, best first.
    pub order: Vec<usize>,
    /// Per level, per block: fully covered by a better level.
    skip: Vec<Vec<bool>>,
}

/// A level stays in use until the camera is this many zoom levels below its
/// own zoom (z14 is used down to zoom 10, exclusive).
pub const MAX_UNDERZOOM: f64 = 4.0;

/// Rank levels: the most detailed level that is still usable at this zoom
/// comes first, then the rest by closeness (to fill gaps).
pub fn level_order(scene: &Scene, zoom: f64) -> Vec<usize> {
    let usable = |li: usize| zoom > scene.levels[li].zoom as f64 - MAX_UNDERZOOM;
    let mut order: Vec<usize> = (0..scene.levels.len()).collect();
    order.sort_by(|&a, &b| {
        let (za, zb) = (scene.levels[a].zoom as f64, scene.levels[b].zoom as f64);
        usable(b)
            .cmp(&usable(a))
            .then_with(|| match usable(a) {
                // Both usable: more detail first.
                true => zb.partial_cmp(&za).unwrap(),
                // Neither: closest first, then more detail.
                false => (za - zoom).abs().partial_cmp(&(zb - zoom).abs()).unwrap().then(zb.partial_cmp(&za).unwrap()),
            })
    });
    order
}

impl Lod {
    pub fn new(scene: &Scene, order: Vec<usize>) -> Self {
        let mut skip: Vec<Vec<bool>> = scene.levels.iter().map(|l| vec![false; l.blocks.len()]).collect();
        for (rank, &li) in order.iter().enumerate() {
            let better = &order[..rank];
            for (bi, b) in scene.levels[li].blocks.iter().enumerate() {
                skip[li][bi] = !better.is_empty()
                    && b.tiles.iter().all(|&t| better.iter().any(|&o| scene.covered(li, t, o)));
            }
        }
        Self { order, skip }
    }

    /// `view` is the visible world rect (x0, y0, x1, y1).
    pub fn plan(&self, scene: &Scene, view: [f32; 4]) -> FramePlan {
        let mut passes = Vec::new();
        let mut blocks_drawn = 0;
        for (rank, &li) in self.order.iter().enumerate() {
            let last = rank + 1 == self.order.len();
            let mut p = Pass { fills: Vec::new(), pat_fills: Vec::new(), pat_lines: Vec::new(), lines: Vec::new(), symbols: Vec::new(), sprites: Vec::new(), cover: Vec::new() };
            for (bi, b) in scene.levels[li].blocks.iter().enumerate() {
                let visible = b.bbox[0] < view[2] && b.bbox[2] > view[0] && b.bbox[1] < view[3] && b.bbox[3] > view[1];
                if !visible || self.skip[li][bi] {
                    continue;
                }
                blocks_drawn += 1;
                p.fills.extend(b.fills.iter().cloned());
                p.lines.extend(b.lines.iter().cloned());
                p.pat_fills.extend(b.pat_fills.iter().cloned());
                p.pat_lines.extend(b.pat_lines.iter().cloned());
                p.symbols.push(b.symbols.clone());
                p.sprites.push(b.sprites.clone());
                if !last {
                    p.cover.push(b.rects.clone());
                }
            }
            passes.push(p);
        }
        FramePlan { passes, blocks_drawn }
    }

    /// A label is shown only if no better level has a tile at its position.
    pub fn label_shown(&self, scene: &Scene, level: u8, pos: [f32; 2]) -> bool {
        let x = (scene.origin.0 as f64 + pos[0] as f64 / TILE).floor() as u32;
        let y = (scene.origin.1 as f64 + pos[1] as f64 / TILE).floor() as u32;
        for &li in &self.order {
            if li == level as usize {
                return true;
            }
            let d = scene.zoom - scene.levels[li].zoom;
            if scene.levels[li].tiles.contains(&(x >> d, y >> d)) {
                return false;
            }
        }
        true
    }
}
