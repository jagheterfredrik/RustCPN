//! Level-of-detail: decides per frame which zoom level's tiles to draw where.
//!
//! Levels are ranked by closeness to the camera zoom. The best level draws
//! first and then marks its tiles in the stencil buffer; each following level
//! only draws where nothing has been drawn yet. This fills gaps (areas the
//! best level has no tiles for) without double-drawing. Blocks that are
//! off-screen, or entirely covered by a better level, are skipped on the CPU.
//!
//! Blocks' fills and lines stream in: a block is drawn once it is on the
//! GPU, and until then the blocks of other levels under it stand in. The
//! plan lists the blocks to fetch, most wanted first.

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
    /// (level, block) drawn this frame.
    pub drawn: Vec<(usize, usize)>,
    /// (level, block) to stream in: needed now first, then nearby ones.
    pub wanted: Vec<(usize, usize)>,
    /// How many of `wanted` the view needs now (the rest are nearby).
    pub now: usize,
}

pub struct Lod {
    /// Level indices, best first.
    pub order: Vec<usize>,
    /// Per level, per block: fully covered by a better level.
    skip: Vec<Vec<bool>>,
    /// Per level, per block that is covered: the better levels' blocks
    /// overlapping it. It stands in for them until they are all loaded.
    deps: Vec<Vec<Vec<(usize, usize)>>>,
}

fn overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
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
        usable(b).cmp(&usable(a)).then_with(|| match usable(a) {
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
        let mut deps: Vec<Vec<Vec<(usize, usize)>>> = scene.levels.iter().map(|l| vec![Vec::new(); l.blocks.len()]).collect();
        for (rank, &li) in order.iter().enumerate() {
            let better = &order[..rank];
            for (bi, b) in scene.levels[li].blocks.iter().enumerate() {
                skip[li][bi] = !better.is_empty() && b.tiles.iter().all(|&t| better.iter().any(|&o| scene.covered(li, t, o)));
                if skip[li][bi] {
                    for &o in better {
                        for (oi, ob) in scene.levels[o].blocks.iter().enumerate() {
                            if overlaps(b.bbox, ob.bbox) {
                                deps[li][bi].push((o, oi));
                            }
                        }
                    }
                }
            }
        }
        Self { order, skip, deps }
    }

    /// `view` is the visible world rect (x0, y0, x1, y1); blocks of the best
    /// level within `ahead` are fetched too, so panning finds them ready.
    pub fn plan(&self, scene: &Scene, view: [f32; 4], ahead: [f32; 4]) -> FramePlan {
        let mut passes = Vec::new();
        let mut blocks_drawn = 0;
        let (mut drawn, mut stand_ins, mut needed) = (Vec::new(), Vec::new(), Vec::new());
        let resident = |(l, b): (usize, usize)| scene.levels[l].blocks[b].resident;
        let best_zoom = self.order.first().map_or(0, |&li| scene.levels[li].zoom);
        for (rank, &li) in self.order.iter().enumerate() {
            let last = rank + 1 == self.order.len();
            let mut p = Pass {
                fills: Vec::new(),
                pat_fills: Vec::new(),
                pat_lines: Vec::new(),
                lines: Vec::new(),
                symbols: Vec::new(),
                sprites: Vec::new(),
                cover: Vec::new(),
            };
            for (bi, b) in scene.levels[li].blocks.iter().enumerate() {
                // A covered block stands in while the better blocks over it
                // load, but only a coarser one: a finer one is no quicker.
                let finer = scene.levels[li].zoom > best_zoom;
                let skipped = self.skip[li][bi] && (finer || self.deps[li][bi].iter().all(|&d| resident(d)));
                if !overlaps(b.bbox, view) || skipped {
                    continue;
                }
                if !b.resident {
                    // Coarser stand-ins first: few tiles, quick to build.
                    if rank == 0 {
                        needed.push((li, bi))
                    } else {
                        stand_ins.push((li, bi))
                    }
                    continue;
                }
                drawn.push((li, bi));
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
        // Nearest the middle of the view first.
        let mid = [(view[0] + view[2]) / 2.0, (view[1] + view[3]) / 2.0];
        let dist = |&(l, b): &(usize, usize)| {
            let bb = scene.levels[l].blocks[b].bbox;
            let c = [(bb[0] + bb[2]) / 2.0, (bb[1] + bb[3]) / 2.0];
            (c[0] - mid[0]).hypot(c[1] - mid[1])
        };
        needed.sort_by(|a, b| dist(a).total_cmp(&dist(b)));
        let mut nearby: Vec<(usize, usize)> = match self.order.first() {
            Some(&li) => scene.levels[li]
                .blocks
                .iter()
                .enumerate()
                .filter(|(_, b)| !b.resident && overlaps(b.bbox, ahead) && !overlaps(b.bbox, view))
                .map(|(bi, _)| (li, bi))
                .collect(),
            None => Vec::new(),
        };
        nearby.sort_by(|a, b| dist(a).total_cmp(&dist(b)));
        let mut wanted = stand_ins;
        wanted.extend(needed);
        let now = wanted.len();
        wanted.extend(nearby);
        FramePlan { passes, blocks_drawn, drawn, wanted, now }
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
