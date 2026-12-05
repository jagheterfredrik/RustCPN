//! A coarse depth grid of the loaded chart.
//!
//! Each tile of the most detailed zoom level is rasterised, when a route
//! first needs it, into a `CELLS`×`CELLS` grid of minimum depths (from
//! `DEPARE` depth areas, minus land, shoreline constructions, rocks, wrecks
//! and obstructions), with a flag on cells that lie in a fairway or on a
//! recommended track / navigation line.
//!
//! The route planner below is an A* search over these cells.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rayon::prelude::*;

use crate::scene::TILE;

/// Grid cells per tile side (at z14 one cell is about 10 m).
pub const CELLS: usize = 128;
/// Grid cells per ~19 m (1/64 of a tile) in the normal grid; see
/// `DepthGrid::k` for any grid.
#[cfg(test)]
pub const SCALE: i32 = (CELLS / 64) as i32;
/// Tile extent in tile units (as in `scene`).
const EXT: f32 = 4096.0;

/// Depth code of a cell (low 6 bits): 0 = no water / unknown / hazard,
/// otherwise 1 + depth in half metres (1 = 0 m, 7 = 3 m, 63 ≥ 31 m).
pub fn depth_code(depth_m: f64) -> u8 {
    if depth_m.is_nan() || depth_m < 0.0 { 0 } else { (1.0 + (depth_m * 2.0).floor()).min(63.0) as u8 }
}

/// Cell flags: in a fairway area (`FAIRWY`)…
pub const FAIRWAY: u8 = 0x40;
/// …on a recommended track, navigation line or deep-water route, or in a
/// two-way route area.
pub const TRACK: u8 = 0x80;
/// Either kind of charted waterway.
pub const WATERWAY: u8 = FAIRWAY | TRACK;
pub const DEPTH: u8 = 0x3f;

/// One tile's raster, built by `scene::process_tile`.
pub struct TileRaster {
    pub cells: Box<[u8]>,
    /// Cells per side.
    pub n: usize,
    /// One bit per cell (empty = none set): the cell has charted water
    /// deeper than its own value somewhere inside it. See
    /// `DepthGrid::candidate`.
    pub cand: Vec<u64>,
    /// Buoys, beacons, piles and mooring posts in the tile (0..1 across
    /// it): the finished route is kept off them (`keep_off`).
    pub marks: Vec<[f32; 2]>,
}

impl TileRaster {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::with_cells(CELLS)
    }

    /// A raster with `n`×`n` cells (finer than `CELLS` for refining routes).
    pub fn with_cells(n: usize) -> Self {
        TileRaster { cells: vec![0u8; n * n].into_boxed_slice(), n, cand: Vec::new(), marks: Vec::new() }
    }

    /// Sets the candidate bit of cell `i` (row-major).
    pub fn mark(&mut self, i: usize) {
        if self.cand.is_empty() {
            self.cand = vec![0u64; (self.n * self.n).div_ceil(64)];
        }
        self.cand[i / 64] |= 1 << (i % 64);
    }

    /// Cells per ~19 m, i.e. per 1/64 of a tile (scales distances given in
    /// those units).
    pub fn scale(&self) -> i32 {
        (self.n / 64) as i32
    }

    /// Even-odd fill of `rings` (tile units), applying `f` to every cell
    /// whose centre is inside.
    pub fn fill(&mut self, rings: &[Vec<[f32; 2]>], mut f: impl FnMut(&mut u8)) {
        let step = EXT / self.n as f32;
        let mut xs: Vec<f32> = Vec::new();
        for row in 0..self.n {
            let y = (row as f32 + 0.5) * step;
            xs.clear();
            for ring in rings {
                let n = ring.len();
                if n < 3 {
                    continue;
                }
                for i in 0..n {
                    let (a, b) = (ring[i], ring[(i + 1) % n]);
                    if (a[1] <= y) != (b[1] <= y) {
                        xs.push(a[0] + (y - a[1]) / (b[1] - a[1]) * (b[0] - a[0]));
                    }
                }
            }
            xs.sort_by(f32::total_cmp);
            for pair in xs.as_chunks::<2>().0 {
                // Cells with centre in [x0, x1).
                let c0 = ((pair[0] / step - 0.5).ceil().max(0.0)) as usize;
                let c1 = ((pair[1] / step - 0.5).ceil().max(0.0) as usize).min(self.n);
                for c in c0..c1 {
                    f(&mut self.cells[row * self.n + c]);
                }
            }
        }
    }

    /// Mark a thin line along a polyline: one cell per step along its
    /// major axis (the cell whose centre is nearest), so the marked cells
    /// are 8-connected. That is watertight for the planner, which never cuts
    /// a corner, yet a quay wall along a two-cell canal blocks one cell
    /// column at most, not both.
    pub fn stroke(&mut self, line: &[[f32; 2]], closed: bool, mut f: impl FnMut(&mut u8)) {
        let step = EXT / self.n as f32;
        let n = line.len();
        let segs = if closed { n } else { n.saturating_sub(1) };
        for i in 0..segs {
            let (a, b) = (line[i], line[(i + 1) % n]);
            // In cell units, relative to cell centres.
            let (ax, ay, bx, by) = (a[0] / step - 0.5, a[1] / step - 0.5, b[0] / step - 0.5, b[1] / step - 0.5);
            let k = (bx - ax).abs().max((by - ay).abs()).ceil().max(1.0) as usize;
            for s in 0..=k {
                let t = s as f32 / k as f32;
                let (x, y) = ((ax + (bx - ax) * t).round(), (ay + (by - ay) * t).round());
                if x >= 0.0 && y >= 0.0 && (x as usize) < self.n && (y as usize) < self.n {
                    f(&mut self.cells[y as usize * self.n + x as usize]);
                }
            }
        }
    }

    /// Mark every cell within `r` cells of a polyline.
    pub fn stroke_wide(&mut self, line: &[[f32; 2]], r: i32, mut f: impl FnMut(&mut u8)) {
        let step = EXT / self.n as f32;
        let mut hit = vec![false; self.n * self.n];
        for w in line.windows(2) {
            let (a, b) = (w[0], w[1]);
            let len = (b[0] - a[0]).hypot(b[1] - a[1]);
            let k = (len / (step * 0.4)).ceil().max(1.0) as usize;
            for s in 0..=k {
                let t = s as f32 / k as f32;
                let (cx, cy) = (((a[0] + (b[0] - a[0]) * t) / step) as i32, ((a[1] + (b[1] - a[1]) * t) / step) as i32);
                for dy in -r..=r {
                    for dx in -r..=r {
                        let (x, y) = (cx + dx, cy + dy);
                        if dx * dx + dy * dy <= r * r && (0..self.n as i32).contains(&x) && (0..self.n as i32).contains(&y) {
                            hit[y as usize * self.n + x as usize] = true;
                        }
                    }
                }
            }
        }
        for (c, h) in self.cells.iter_mut().zip(hit) {
            if h {
                f(c);
            }
        }
    }

    /// Applies `f` to every cell a polyline passes through (sampled every
    /// quarter cell), not just those whose centre it is nearest. Pieces
    /// along or beyond the tile's edge are skipped: that is where the tile
    /// cut the area, not an edge of it.
    pub fn trace(&mut self, line: &[[f32; 2]], closed: bool, mut f: impl FnMut(&mut u8)) {
        let step = EXT / self.n as f32;
        let n = line.len();
        let segs = if closed { n } else { n.saturating_sub(1) };
        for i in 0..segs {
            let (a, b) = (line[i], line[(i + 1) % n]);
            let out = |k: usize| (a[k] <= 0.0 && b[k] <= 0.0) || (a[k] >= EXT && b[k] >= EXT);
            if out(0) || out(1) {
                continue;
            }
            let k = ((b[0] - a[0]).hypot(b[1] - a[1]) / (step * 0.25)).ceil().max(1.0) as usize;
            let mut last = usize::MAX;
            for s in 0..=k {
                let t = s as f32 / k as f32;
                let (x, y) = (a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t);
                if x < 0.0 || y < 0.0 || x >= EXT || y >= EXT {
                    continue;
                }
                let j = ((y / step) as usize).min(self.n - 1) * self.n + ((x / step) as usize).min(self.n - 1);
                if j != last {
                    f(&mut self.cells[j]);
                    last = j;
                }
            }
        }
    }

    pub fn point(&mut self, p: [f32; 2], mut f: impl FnMut(&mut u8)) {
        let step = EXT / self.n as f32;
        if p[0] < 0.0 || p[1] < 0.0 || p[0] >= EXT || p[1] >= EXT {
            return;
        }
        let (c, r) = ((p[0] / step) as usize, (p[1] / step) as usize);
        f(&mut self.cells[r.min(self.n - 1) * self.n + c.min(self.n - 1)]);
    }
}

/// One tile of the grid, rasterised.
struct GridTile {
    cells: Cells,
    /// Candidate bits (None: the tile has none). See `DepthGrid::candidate`.
    cand: Option<Box<[u64]>>,
    /// Buoys, beacons, piles and mooring posts in it (world units).
    marks: Vec<[f64; 2]>,
}

/// A tile's cells: most tiles are all land or all deep water, and keep one
/// value instead of `CELLS`² of them.
enum Cells {
    Uniform(u8),
    Full(Box<[u8]>),
}

impl GridTile {
    const NONE: GridTile = GridTile { cells: Cells::Uniform(0), cand: None, marks: Vec::new() };

    fn bytes(&self) -> usize {
        let cells = match &self.cells {
            Cells::Uniform(_) => 0,
            Cells::Full(c) => c.len(),
        };
        cells + self.cand.as_ref().map_or(0, |c| c.len() * 8) + self.marks.len() * 16
    }

    #[inline]
    fn get(&self, i: usize) -> u8 {
        match &self.cells {
            Cells::Uniform(v) => *v,
            Cells::Full(c) => c[i],
        }
    }

    /// Applies `f` to cell `i`, storing every cell once a cell differs.
    fn update(&mut self, i: usize, n: usize, f: impl Fn(u8) -> u8) {
        let old = self.get(i);
        let new = f(old);
        if new == old {
            return;
        }
        if let Cells::Uniform(v) = self.cells {
            self.cells = Cells::Full(vec![v; n * n].into_boxed_slice());
        }
        if let Cells::Full(c) = &mut self.cells {
            c[i] = new;
        }
    }
}

/// A change made to the rasterised cells after loading, kept so a tile
/// rasterised later gets it too.
#[derive(Clone, Copy)]
enum Patch {
    /// A lock chamber: water of unknown depth (0 m code), keeping the
    /// waterway flag.
    Lock,
    /// These flags on cells with water (a two-way route area).
    Or(u8),
}

impl Patch {
    fn apply(self, c: u8) -> u8 {
        match self {
            Patch::Lock => (c & DEPTH).max(1) | (c & WATERWAY),
            Patch::Or(bits) => {
                if c & DEPTH != 0 {
                    c | bits
                } else {
                    c
                }
            }
        }
    }
}

/// Rasterises one tile of the grid (tile coordinates relative to the data's
/// north-west corner), or None where the chart has no tile.
pub type TileLoader = Box<dyn Fn((i64, i64)) -> Option<TileRaster> + Send + Sync>;

/// Depth grid over all tiles of the top zoom level, in world cell coordinates
/// (cell (0,0) is the north-west corner of the loaded data).
///
/// With a loader (`DepthGrid::lazy`), a tile is rasterised the first time
/// any of its cells is asked for, and the planner rasterises the tiles of
/// its search window in parallel before it starts (`prefetch`): only the
/// part of the chart routes go through is ever held. `trim` drops them
/// again when they pass a budget.
pub struct DepthGrid {
    /// Size in tiles.
    pub tw: usize,
    pub th: usize,
    /// Per tile, once rasterised (tiles the chart has none of: from the
    /// start, as no water).
    tiles: Box<[std::sync::OnceLock<GridTile>]>,
    /// The chart has a tile there.
    present: Box<[u64]>,
    loader: Option<TileLoader>,
    /// Lock chambers and two-way route areas, per tile: (cell in the tile,
    /// change), applied in order when the tile is rasterised.
    patches: std::collections::HashMap<usize, Vec<(u32, Patch)>>,
    /// Bytes of the tiles rasterised so far.
    loaded: std::sync::atomic::AtomicUsize,
    /// Some rasterised tile has marks (`keep_off` has work to do).
    any_marks: std::sync::atomic::AtomicBool,
    /// Cells of narrow passages found open against the chart's outlines by
    /// earlier routes, by the depth code and the least width asked for.
    proven: std::sync::Mutex<std::collections::HashMap<(u8, u64), Opened>>,
    /// Lock chamber cells → index into `locks`.
    lock_cells: std::collections::HashMap<(i64, i64), u16>,
    pub locks: Vec<Lock>,
    /// Cells per tile side (`CELLS`, or more for a refining grid; a power
    /// of two)…
    cells: usize,
    /// …and its log2.
    shift: u32,
    /// Tile (top zoom, relative to the data's north-west corner) at cell
    /// (0, 0): non-zero for a refining grid over part of the data.
    origin: (i64, i64),
    /// Rasterises a rectangle of tiles at a finer resolution, for refining
    /// fallback routes: (first tile, tiles across, tiles down, cells per
    /// tile).
    pub refine: Option<Box<dyn Fn((i64, i64), usize, usize, usize) -> Option<DepthGrid> + Send + Sync>>,
    /// The outlines of a rectangle of tiles (first tile, tiles across,
    /// tiles down), for checking narrow passages against them (`mesh`).
    pub shapes: Option<Box<dyn Fn((i64, i64), usize, usize) -> Option<Vec<crate::mesh::Shapes>> + Send + Sync>>,
    /// The chart has no depth areas; all water counts as deep enough.
    pub assumed_depth: bool,
}

/// A lock found from its gates.
pub struct Lock {
    pub name: String,
    /// Centre in world units.
    pub pos: [f64; 2],
}

impl DepthGrid {
    pub fn new(tw: usize, th: usize, tiles: Vec<((usize, usize), TileRaster)>) -> Self {
        Self::with_cells(tw, th, CELLS, (0, 0), tiles)
    }

    /// A grid of `tw`×`th` tiles of `cells`×`cells` each, whose tile (0, 0)
    /// is tile `origin` of the data, from tiles already rasterised.
    pub fn with_cells(tw: usize, th: usize, cells: usize, origin: (i64, i64), tiles: Vec<((usize, usize), TileRaster)>) -> Self {
        let mut g = Self::empty(tw, th, cells, origin, None);
        for ((x, y), r) in tiles {
            if x < tw && y < th && r.n == cells {
                let i = y * tw + x;
                g.present[i / 64] |= 1 << (i % 64);
                let t = g.compact((x, y), r);
                g.tiles[i] = std::sync::OnceLock::from(t);
            }
        }
        for (i, t) in g.tiles.iter_mut().enumerate() {
            if t.get().is_none() && g.present[i / 64] & (1 << (i % 64)) == 0 {
                *t = std::sync::OnceLock::from(GridTile::NONE);
            }
        }
        g
    }

    /// A grid of `tw`×`th` tiles of `CELLS`² cells, of which those `present`
    /// (tile coordinates) are rasterised by `loader` when first needed.
    pub fn lazy(tw: usize, th: usize, present: impl IntoIterator<Item = (usize, usize)>, loader: TileLoader) -> Self {
        let mut g = Self::empty(tw, th, CELLS, (0, 0), Some(loader));
        for (x, y) in present {
            if x < tw && y < th {
                let i = y * tw + x;
                g.present[i / 64] |= 1 << (i % 64);
            }
        }
        for (i, t) in g.tiles.iter_mut().enumerate() {
            if g.present[i / 64] & (1 << (i % 64)) == 0 {
                *t = std::sync::OnceLock::from(GridTile::NONE);
            }
        }
        g
    }

    fn empty(tw: usize, th: usize, cells: usize, origin: (i64, i64), loader: Option<TileLoader>) -> Self {
        assert!(cells.is_power_of_two(), "{cells} cells per tile");
        DepthGrid {
            tw,
            th,
            tiles: (0..tw * th).map(|_| std::sync::OnceLock::new()).collect(),
            present: vec![0u64; (tw * th).div_ceil(64)].into_boxed_slice(),
            loader,
            patches: Default::default(),
            loaded: Default::default(),
            any_marks: Default::default(),
            proven: Default::default(),
            lock_cells: Default::default(),
            locks: Vec::new(),
            cells,
            shift: cells.trailing_zeros(),
            origin,
            refine: None,
            shapes: None,
            assumed_depth: false,
        }
    }

    /// A rasterised tile as kept: one value if all its cells are alike,
    /// marks in world units.
    fn compact(&self, (x, y): (usize, usize), r: TileRaster) -> GridTile {
        let t = (x as i64 + self.origin.0, y as i64 + self.origin.1);
        let w = |p: &[f32; 2]| [(t.0 as f64 + p[0] as f64) * TILE, (t.1 as f64 + p[1] as f64) * TILE];
        let marks: Vec<[f64; 2]> = r.marks.iter().map(w).collect();
        if !marks.is_empty() {
            self.any_marks.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let first = r.cells.first().copied().unwrap_or(0);
        let cells = if r.cells.iter().all(|&c| c == first) { Cells::Uniform(first) } else { Cells::Full(r.cells) };
        let cand = (!r.cand.is_empty() && r.cand.iter().any(|&b| b != 0)).then(|| r.cand.into_boxed_slice());
        let tile = GridTile { cells, cand, marks };
        self.loaded.fetch_add(tile.bytes(), std::sync::atomic::Ordering::Relaxed);
        tile
    }

    #[inline]
    fn is_present(&self, i: usize) -> bool {
        self.present[i / 64] & (1 << (i % 64)) != 0
    }

    /// Tile `i`, rasterising it first if need be.
    #[inline]
    fn tile(&self, i: usize) -> &GridTile {
        match self.tiles[i].get() {
            Some(t) => t,
            None => self.load(i),
        }
    }

    #[cold]
    fn load(&self, i: usize) -> &GridTile {
        self.tiles[i].get_or_init(|| {
            let (x, y) = (i % self.tw, i / self.tw);
            let Some(r) = self.loader.as_ref().and_then(|l| l((x as i64 + self.origin.0, y as i64 + self.origin.1))) else {
                return GridTile::NONE;
            };
            if r.n != self.cells {
                return GridTile::NONE;
            }
            let mut t = self.compact((x, y), r);
            if let Some(ps) = self.patches.get(&i) {
                let before = t.bytes();
                for &(c, p) in ps {
                    t.update(c as usize, self.cells, |v| p.apply(v));
                }
                self.loaded.fetch_add(t.bytes() - before, std::sync::atomic::Ordering::Relaxed);
            }
            t
        })
    }

    /// Rasterises the tiles under cells [x0, x1) × [y0, y1) that aren't
    /// yet, in parallel: what a search over that window will read.
    pub fn prefetch(&self, x0: i64, y0: i64, x1: i64, y1: i64) {
        if self.loader.is_none() {
            return;
        }
        let n = self.cells as i64;
        let (tx0, ty0) = ((x0.max(0) / n) as usize, (y0.max(0) / n) as usize);
        let (tx1, ty1) = (((x1.min(self.width()) + n - 1) / n) as usize, ((y1.min(self.height()) + n - 1) / n) as usize);
        let todo: Vec<usize> = (ty0..ty1)
            .flat_map(|y| (tx0..tx1).map(move |x| y * self.tw + x))
            .filter(|&i| self.tiles[i].get().is_none() && self.is_present(i))
            .collect();
        todo.par_iter().for_each(|&i| {
            self.load(i);
        });
    }

    /// Drops the rasterised tiles more than a tile away from every point
    /// of `paths` (world units): after a route is planned, what is left of
    /// its search window. The tiles along the route stay for the safe zone
    /// and for planning again nearby. Only a grid with a loader can.
    pub fn keep_near(&mut self, paths: &[&[[f64; 2]]]) {
        if self.loader.is_none() {
            return;
        }
        let mut keep = vec![0u64; self.tiles.len().div_ceil(64)];
        let (tw, th) = (self.tw as i64, self.th as i64);
        let mut mark = |w: [f64; 2]| {
            let (tx, ty) = ((w[0] / TILE).floor() as i64 - self.origin.0, (w[1] / TILE).floor() as i64 - self.origin.1);
            for y in ty - 1..=ty + 1 {
                for x in tx - 1..=tx + 1 {
                    if x >= 0 && y >= 0 && x < tw && y < th {
                        let i = (y * tw + x) as usize;
                        keep[i / 64] |= 1 << (i % 64);
                    }
                }
            }
        };
        for path in paths {
            for (i, &p) in path.iter().enumerate() {
                mark(p);
                if let Some(&q) = path.get(i + 1) {
                    // Every half tile along the leg.
                    let n = ((q[0] - p[0]).hypot(q[1] - p[1]) / (TILE / 2.0)).ceil() as usize;
                    for k in 1..n {
                        let t = k as f64 / n as f64;
                        mark([p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t]);
                    }
                }
            }
        }
        let mut bytes = 0;
        for (i, t) in self.tiles.iter_mut().enumerate() {
            if self.present[i / 64] & (1 << (i % 64)) == 0 {
                continue;
            }
            if keep[i / 64] & (1 << (i % 64)) == 0 {
                t.take();
            } else if let Some(t) = t.get() {
                bytes += t.bytes();
            }
        }
        *self.loaded.get_mut() = bytes;
    }

    /// Bytes held: rasterised tiles plus the per-tile table.
    pub fn bytes(&self) -> usize {
        self.loaded.load(std::sync::atomic::Ordering::Relaxed)
            + self.tiles.len() * std::mem::size_of::<std::sync::OnceLock<GridTile>>()
            + self.patches.values().map(|p| p.len() * 8).sum::<usize>()
    }

    /// Tiles rasterised so far, of those the chart has.
    #[cfg(test)]
    pub fn tiles_loaded(&self) -> (usize, usize) {
        let present = self.present.iter().map(|b| b.count_ones() as usize).sum();
        let loaded = (0..self.tiles.len()).filter(|&i| self.is_present(i) && self.tiles[i].get().is_some()).count();
        (loaded, present)
    }

    pub fn width(&self) -> i64 {
        (self.tw * self.cells) as i64
    }
    pub fn height(&self) -> i64 {
        (self.th * self.cells) as i64
    }

    /// World units per cell.
    pub fn cell_size() -> f64 {
        TILE / CELLS as f64
    }

    #[inline]
    pub fn at(&self, x: i64, y: i64) -> u8 {
        if x < 0 || y < 0 || x >= self.width() || y >= self.height() {
            return 0;
        }
        let (x, y) = (x as usize, y as usize);
        // Shifts and masks: the hot path of the planner.
        let (sh, m) = (self.shift, self.cells - 1);
        self.tile((y >> sh) * self.tw + (x >> sh)).get(((y & m) << sh) + (x & m))
    }

    /// The cell has charted water deeper than its own value somewhere
    /// inside it: an edge of a deeper depth area passes through it, or a
    /// thin shoreline construction blocks it. A passage narrower than the
    /// grid can show is made of such cells; the planner may try them when
    /// asked to look for narrow passages, and checks on a finer grid.
    #[inline]
    pub fn candidate(&self, x: i64, y: i64) -> bool {
        if x < 0 || y < 0 || x >= self.width() || y >= self.height() {
            return false;
        }
        let (x, y) = (x as usize, y as usize);
        let (sh, m) = (self.shift, self.cells - 1);
        self.tile((y >> sh) * self.tw + (x >> sh)).cand.as_ref().is_some_and(|b| {
            let i = ((y & m) << sh) + (x & m);
            b[i / 64] & (1 << (i % 64)) != 0
        })
    }

    /// Sets `bits` on the cells of an area known only by its outline (world
    /// units), e.g. a two-way route part, whose tiles publish just the
    /// boundary. Returns false (and marks nothing) if the outline does not
    /// close.
    pub fn mark_area(&mut self, outline: &[Vec<[f64; 2]>], bits: u8) -> bool {
        let s = Self::cell_size();
        let cells: Vec<Vec<[f64; 2]>> = outline.iter().map(|l| l.iter().map(|p| [p[0] / s, p[1] / s]).collect()).collect();
        let Some(area) = area_cells(&cells) else { return false };
        for (x, y) in area {
            self.patch(x, y, Patch::Or(bits));
        }
        true
    }

    /// The cell is in a lock chamber.
    pub fn is_lock(&self, x: i64, y: i64) -> bool {
        !self.lock_cells.is_empty() && self.lock_cells.contains_key(&(x, y))
    }

    /// Changes cell (x, y) now if its tile is rasterised, and whenever it
    /// is later. False where the chart has no tile.
    fn patch(&mut self, x: i64, y: i64, p: Patch) -> bool {
        if x < 0 || y < 0 || x >= self.width() || y >= self.height() {
            return false;
        }
        let (xu, yu) = (x as usize, y as usize);
        let n = self.cells;
        let i = (yu / n) * self.tw + xu / n;
        if !self.is_present(i) {
            return false;
        }
        let c = ((yu % n) * n + xu % n) as u32;
        if let Some(t) = self.tiles[i].get_mut() {
            let before = t.bytes();
            t.update(c as usize, n, |v| p.apply(v));
            *self.loaded.get_mut() += t.bytes() - before;
        }
        self.patches.entry(i).or_default().push((c, p));
        true
    }

    /// Opens up lock chambers. Gates (world units) within 300 m of each
    /// other form one lock; the cells within one cell of the lines joining
    /// its gates, and within three cells (~30 m) of each gate, become water —
    /// the tiles chart no depth in a chamber, and its walls rasterise as
    /// land at this cell size. Locks are named after the nearest gate or
    /// place with "sluss"/"lock" in its name (bridge names excluded), else
    /// a canal name, within 600 m.
    pub fn add_locks(&mut self, gates: &[[f64; 2]], names: &[(String, [f64; 2])], metres_per_unit: impl Fn([f64; 2]) -> f64) {
        let n = gates.len();
        let mut parent: Vec<usize> = (0..n).collect();
        fn find(p: &mut [usize], mut i: usize) -> usize {
            while p[i] != i {
                p[i] = p[p[i]];
                i = p[i];
            }
            i
        }
        for i in 0..n {
            let m = metres_per_unit(gates[i]);
            for j in i + 1..n {
                if (gates[i][0] - gates[j][0]).hypot(gates[i][1] - gates[j][1]) * m < 300.0 {
                    let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                    parent[a] = b;
                }
            }
        }
        let mut groups: std::collections::BTreeMap<usize, Vec<[f64; 2]>> = Default::default();
        for i in 0..n {
            let r = find(&mut parent, i);
            groups.entry(r).or_default().push(gates[i]);
        }
        let s = Self::cell_size();
        for pts in groups.values() {
            let id = self.locks.len() as u16;
            let mark = |g: &mut DepthGrid, x: i64, y: i64| {
                // Water of unknown depth (0 m code), keeping the waterway flag.
                if g.patch(x, y, Patch::Lock) {
                    g.lock_cells.entry((x, y)).or_insert(id);
                }
            };
            for (i, a) in pts.iter().enumerate() {
                for b in &pts[i + 1..] {
                    let len = (b[0] - a[0]).hypot(b[1] - a[1]) / s;
                    let k = (len / 0.4).ceil().max(1.0) as usize;
                    for t in 0..=k {
                        let t = t as f64 / k as f64;
                        let (cx, cy) = (((a[0] + (b[0] - a[0]) * t) / s).floor() as i64, ((a[1] + (b[1] - a[1]) * t) / s).floor() as i64);
                        for dy in -1..=1 {
                            for dx in -1..=1 {
                                mark(self, cx + dx, cy + dy);
                            }
                        }
                    }
                }
                let (cx, cy) = ((a[0] / s).floor() as i64, (a[1] / s).floor() as i64);
                for dy in -3..=3i64 {
                    for dx in -3..=3i64 {
                        if dx * dx + dy * dy <= 10 {
                            mark(self, cx + dx, cy + dy);
                        }
                    }
                }
            }
            let pos = [pts.iter().map(|p| p[0]).sum::<f64>() / pts.len() as f64, pts.iter().map(|p| p[1]).sum::<f64>() / pts.len() as f64];
            let m = metres_per_unit(pos);
            let rank = |name: &str| -> Option<u8> {
                let l = name.to_lowercase();
                if l.ends_with("bro") || l.ends_with("bron") || l.contains("bridge") {
                    None
                } else if l.contains("sluss") || l.contains("lock") {
                    Some(0)
                } else if l.contains("kanal") || l.contains("canal") {
                    Some(1)
                } else {
                    None
                }
            };
            let name = names
                .iter()
                .filter_map(|(nm, p)| {
                    let d = (p[0] - pos[0]).hypot(p[1] - pos[1]) * m;
                    (d < 600.0).then_some(())?;
                    Some((rank(nm)?, d, nm))
                })
                .min_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))
                .map(|(_, _, nm)| {
                    nm.split_whitespace()
                        .filter(|w| !matches!(w.to_lowercase().as_str(), "nedre" | "övre" | "mellersta"))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_else(|| "Lock".into());
            self.locks.push(Lock { name, pos });
        }
    }

    /// The buoys and posts within `d` of the box `lo`..`hi` (world units).
    fn marks_near(&self, lo: [f64; 2], hi: [f64; 2], d: f64) -> Vec<[f64; 2]> {
        let mut out = Vec::new();
        let t = |v: f64| (v / TILE).floor() as i64;
        let inside = |p: &&[f64; 2]| p[0] >= lo[0] - d && p[0] <= hi[0] + d && p[1] >= lo[1] - d && p[1] <= hi[1] + d;
        for ty in t(lo[1] - d)..=t(hi[1] + d) {
            for tx in t(lo[0] - d)..=t(hi[0] + d) {
                let (x, y) = (tx - self.origin.0, ty - self.origin.1);
                if x >= 0 && y >= 0 && (x as usize) < self.tw && (y as usize) < self.th {
                    out.extend(self.tile(y as usize * self.tw + x as usize).marks.iter().filter(inside));
                }
            }
        }
        out
    }

    /// World units per cell of this grid.
    pub fn cs(&self) -> f64 {
        TILE / self.cells as f64
    }

    /// Cells per ~19 m in this grid (2 at `CELLS`): scales distances
    /// given in cells.
    pub fn k(&self) -> i64 {
        (self.cells / 64) as i64
    }

    /// Cells per tile side.
    pub fn cells_per_tile(&self) -> usize {
        self.cells
    }

    /// The cell of this grid holding world point `w`.
    pub fn cell_of(&self, w: [f64; 2]) -> (i64, i64) {
        let s = self.cs();
        let n = self.cells as i64;
        ((w[0] / s).floor() as i64 - self.origin.0 * n, (w[1] / s).floor() as i64 - self.origin.1 * n)
    }

    /// World position of the centre of cell `c` of this grid.
    pub fn center_of(&self, c: (i64, i64)) -> [f64; 2] {
        let s = self.cs();
        let n = self.cells as i64;
        [((c.0 + self.origin.0 * n) as f64 + 0.5) * s, ((c.1 + self.origin.1 * n) as f64 + 0.5) * s]
    }

    /// Any lock chamber cell in the cell rectangle [x0, x1) × [y0, y1).
    pub fn has_lock_in(&self, x0: i64, y0: i64, x1: i64, y1: i64) -> bool {
        self.lock_cells.keys().any(|&(x, y)| x >= x0 && x < x1 && y >= y0 && y < y1)
    }

    pub fn to_cell(w: [f64; 2]) -> (i64, i64) {
        let s = Self::cell_size();
        ((w[0] / s).floor() as i64, (w[1] / s).floor() as i64)
    }

    /// Copies cells [x0, x0 + out.len()) of row `y` into `out` (0 outside
    /// the data), a tile's run at a time.
    fn row_into(&self, x0: i64, y: i64, out: &mut [u8]) {
        out.fill(0);
        if y < 0 || y >= self.height() {
            return;
        }
        let n = self.cells as i64;
        let (ty, ry) = ((y / n) as usize, (y % n) as usize);
        let end = (x0 + out.len() as i64).min(self.width());
        let mut x = x0.max(0);
        while x < end {
            let (tx, off) = ((x / n) as usize, x % n);
            let take = (n - off).min(end - x) as usize;
            let o = (x - x0) as usize;
            match &self.tile(ty * self.tw + tx).cells {
                Cells::Uniform(v) => out[o..o + take].fill(*v),
                Cells::Full(c) => {
                    let base = ry * self.cells + off as usize;
                    out[o..o + take].copy_from_slice(&c[base..base + take]);
                }
            }
            x += take as i64;
        }
    }

    /// Water at least `need` deep (depth code), a lock chamber or an opened
    /// cell joins
    /// cells `a` and `b`, 4-connected (which is what the planner can reach).
    /// Floods from both ends in turn and stops when either side runs out,
    /// so a point in a small basin is settled quickly however big the grid.
    /// With `banned`, candidate cells other than those join them too.
    fn water_connected(&self, a: (i64, i64), b: (i64, i64), need: u8, open: &Opened, banned: Option<&Opened>) -> bool {
        let (w, h) = (self.width(), self.height());
        let ok = |x: i64, y: i64| {
            self.at(x, y) & DEPTH >= need
                || self.is_lock(x, y)
                || (!open.is_empty() && open.contains(&(x, y)))
                || banned.is_some_and(|b| self.candidate(x, y) && !b.contains(&(x, y)))
        };
        if !ok(a.0, a.1) || !ok(b.0, b.1) {
            return false;
        }
        let bits = (w * h) as usize;
        let mut seen = [vec![0u64; bits.div_ceil(64)], vec![0u64; bits.div_ceil(64)]];
        let mut stacks = [vec![(a.0, a.1)], vec![(b.0, b.1)]];
        for (s, c) in [a, b].into_iter().enumerate() {
            let i = (c.1 * w + c.0) as usize;
            seen[s][i / 64] |= 1 << (i % 64);
        }
        let mut side = 0;
        loop {
            // A few thousand cells from one side, then the other.
            for _ in 0..4096 {
                let Some((x, y)) = stacks[side].pop() else { return false };
                for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
                    if nx < 0 || ny < 0 || nx >= w || ny >= h {
                        continue;
                    }
                    let j = (ny * w + nx) as usize;
                    if seen[1 - side][j / 64] & (1 << (j % 64)) != 0 {
                        return true;
                    }
                    if seen[side][j / 64] & (1 << (j % 64)) == 0 && ok(nx, ny) {
                        seen[side][j / 64] |= 1 << (j % 64);
                        stacks[side].push((nx, ny));
                    }
                }
            }
            side = 1 - side;
        }
    }
}

// ------------------------------------------------- area outlines --------

/// The pieces of a polyline inside the square [0, ext]² (Liang–Barsky per
/// segment, joined where consecutive).
pub fn clip_polyline(line: &[[f64; 2]], ext: f64) -> Vec<Vec<[f64; 2]>> {
    let mut out: Vec<Vec<[f64; 2]>> = Vec::new();
    for w in line.windows(2) {
        let (a, b) = (w[0], w[1]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let (mut t0, mut t1) = (0.0f64, 1.0f64);
        let mut inside = true;
        for (p, q) in [(-dx, a[0]), (dx, ext - a[0]), (-dy, a[1]), (dy, ext - a[1])] {
            if p == 0.0 {
                if q < 0.0 {
                    inside = false;
                }
            } else {
                let r = q / p;
                if p < 0.0 { t0 = t0.max(r) } else { t1 = t1.min(r) }
            }
        }
        if !inside || t0 > t1 {
            continue;
        }
        let (p0, p1) = ([a[0] + t0 * dx, a[1] + t0 * dy], [a[0] + t1 * dx, a[1] + t1 * dy]);
        match out.last_mut() {
            Some(l) if t0 == 0.0 && l.last() == Some(&p0) => l.push(p1),
            _ => out.push(vec![p0, p1]),
        }
    }
    out
}

/// The cells of an area given only its outline (polylines in cell units):
/// the outline is drawn as an 8-connected barrier, the outside flooded
/// 4-connected from the bounding box edge, and what the flood can't reach is
/// the area (outline included). None if the outline has a gap (the flood
/// gets in) or the area is implausibly large.
pub fn area_cells(lines: &[Vec<[f64; 2]>]) -> Option<Vec<(i64, i64)>> {
    let pts = lines.iter().flatten();
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for p in pts {
        (x0, y0, x1, y1) = (x0.min(p[0]), y0.min(p[1]), x1.max(p[0]), y1.max(p[1]));
    }
    if x0 > x1 {
        return None;
    }
    let (ox, oy) = (x0.floor() as i64 - 2, y0.floor() as i64 - 2);
    let (w, h) = ((x1.ceil() as i64 + 3 - ox) as usize, (y1.ceil() as i64 + 3 - oy) as usize);
    if w * h > 50_000_000 {
        return None;
    }
    // 0 = unknown, 1 = barrier, 2 = outside.
    let mut m = vec![0u8; w * h];
    for l in lines {
        for seg in l.windows(2) {
            let (a, b) = (seg[0], seg[1]);
            let k = ((b[0] - a[0]).hypot(b[1] - a[1]) / 0.25).ceil().max(1.0) as usize;
            for s in 0..=k {
                let t = s as f64 / k as f64;
                let (x, y) = ((a[0] + (b[0] - a[0]) * t).floor() as i64 - ox, (a[1] + (b[1] - a[1]) * t).floor() as i64 - oy);
                m[y as usize * w + x as usize] = 1;
            }
        }
    }
    let mut stack = vec![0usize];
    m[0] = 2;
    while let Some(i) = stack.pop() {
        let (x, y) = (i % w, i / w);
        let mut push = |j: usize, m: &mut Vec<u8>| {
            if m[j] == 0 {
                m[j] = 2;
                stack.push(j);
            }
        };
        if x > 0 {
            push(i - 1, &mut m)
        }
        if x + 1 < w {
            push(i + 1, &mut m)
        }
        if y > 0 {
            push(i - w, &mut m)
        }
        if y + 1 < h {
            push(i + w, &mut m)
        }
    }
    if !m.contains(&0) {
        return None; // nothing enclosed: the outline doesn't close
    }
    Some((0..w * h).filter(|&i| m[i] != 2).map(|i| ((i % w) as i64 + ox, (i / w) as i64 + oy)).collect())
}

// ------------------------------------------------- route planner --------
//
// The route planner: an A* search over this grid (16 directions), guided
// by a lower bound on the cost to B worked out on a coarse grid of blocks
// (`Coarse`), so it heads along open water and fairways and round land
// without searching the dead ends. A cell costs more the closer it is to
// land or shallows, out to the chosen shore margin, and less if it is a
// charted waterway (when fairways are preferred). With no margin
// and no fairway preference every cell costs the same and the result is the
// shortest path. The cell path is then straightened with line-of-sight
// shortcuts that are no more expensive than the stretch they replace.

pub struct Route {
    /// Waypoints in world units, from A to B.
    pub points: Vec<[f64; 2]>,
    /// Cells expanded by the search.
    pub expanded: usize,
    /// Start / end were on land or in shallow water and were moved to the
    /// nearest navigable cell (the first / last leg is then a connector).
    pub snapped: (bool, bool),
    /// Share of the route length on charted waterways (0..1).
    pub on_waterway: f64,
    /// Locks passed, in order (indices into `DepthGrid::locks`).
    pub locks: Vec<u16>,
    /// Stretches through land, structures or too-shallow water, in order.
    /// Only a fallback route (when no water route exists) has any.
    pub crossings: Vec<Crossing>,
    /// Stretches through passages too narrow for the grid, found open on a
    /// finer one (only when asked to look for them: `Prefs::narrow`).
    pub narrow: Vec<Crossing>,
    /// Buoys and posts the route still passes within `MARK_MIN` cells of
    /// (there was no room to move it further off): where, and how close
    /// (world units). Not a fault, so nothing warns of it.
    pub close: Vec<([f64; 2], f64)>,
    /// The blocked cells (of the grid planned on) under `crossings`.
    used: Vec<(i64, i64)>,
}

/// A stretch of a fallback route that is not navigable at the asked depth.
#[derive(Clone)]
pub struct Crossing {
    /// Ends, in world units.
    pub from: [f64; 2],
    pub to: [f64; 2],
    /// It passes land or a shoreline construction (else only shallow water).
    pub land: bool,
    /// Shallowest charted depth on it (m), if it passes charted water.
    pub depth_m: Option<f64>,
    /// A narrow passage checked against the chart's outlines: how wide it
    /// is at its narrowest (world units).
    pub width: Option<f64>,
}

#[derive(Clone, Copy)]
pub struct Prefs {
    /// Minimum depth in metres, judged by each depth area's shallowest depth.
    pub min_depth: f64,
    /// Keep-away distance from land and shallows, in grid cells (0 = none).
    /// Water this far out counts as open; closer costs more, fading in
    /// quadratically towards the shore.
    pub shore_cells: f32,
    /// Which charted waterways count (`FAIRWAY`, `TRACK`; 0 = none)…
    pub waterway: u8,
    /// …and their cost factor (< 1: preferred; 1 = no preference).
    pub waterway_factor: f32,
    /// A straightening shortcut may cost this much more than the stretch
    /// it replaces (1.05 = 5%): fewer corners, slightly less on fairways.
    pub slack: f32,
    /// Preferred depth (m; 0 = off): water charted shallower than this,
    /// though deep enough, costs more, fading in quadratically from
    /// `DEPTH_COST` extra at `min_depth`.
    pub pref_depth: f64,
    /// Extra cost (in cells of open water) for passing a lock: its wait
    /// time at the boat's speed.
    pub lock_cost: f32,
    /// Also try passages too narrow for the grid to show (`plan_narrow`).
    /// Off: the planner as it was before that (`plan_both` gives both).
    pub narrow: bool,
    /// …which must be this wide, measured on a triangulation of the chart's
    /// outlines (`mesh`; world units; 0 = any).
    pub min_width: f64,
}

impl Prefs {
    /// No shore margin, no fairway preference: the shortest path.
    #[cfg(test)]
    pub fn shortest(min_depth: f64) -> Prefs {
        Prefs {
            min_depth,
            shore_cells: 0.0,
            waterway: 0,
            waterway_factor: 1.0,
            slack: DEFAULT_SLACK,
            pref_depth: 0.0,
            lock_cost: 0.0,
            narrow: false,
            min_width: 0.0,
        }
    }
}

/// Largest shore margin in cells (keeps the clearance map in a byte).
pub const MAX_SHORE_CELLS: f32 = 60.0;
/// Extra cost right at the shore (fades out quadratically to the margin).
const SHORE_COST: f32 = 1.5;
/// Extra cost of water at the minimum depth when a deeper depth is
/// preferred (fades to 0 at the preferred depth).
const DEPTH_COST: f32 = 0.5;
/// Smoothing may pass this much closer to obstacles than the path it
/// replaces (chamfer units: 3 per cell).
const CLEAR_TOL: u8 = 1;
/// On charted waterways the shore cost counts half: the channel is marked.
const WATERWAY_SHORE: f32 = 0.5;
/// Default shortcut allowance: trades a little cost for far fewer legs
/// where the path curves gently or steps between waterways (the app's
/// default is the 5 % corner smoothing in its settings).
#[cfg(test)]
pub const DEFAULT_SLACK: f32 = 1.05;
/// Largest search window, in cells (1 byte each, plus search state only
/// where the search goes). A 14k-tile data set is ~240M cells.
const MAX_CELLS: usize = 400_000_000;

/// Fallback when no water route exists: blocked cells (land, structures or
/// too-shallow water alike) become passable at a high cost (in cells of open
/// water), so the route crosses as short a stretch as possible. One cost for
/// all: thin structures such as fenders block whole cells, and a dearer
/// "land" would send the route around them through longer shallows…
const CROSS: f32 = 50.0;
/// …and no crossing may be longer than this (in units of `DepthGrid::k`,
/// ~19 m: ~150 m at 59°N)…
const MAX_CROSS_K: usize = 8;
/// …which is this many cells of the normal grid.
#[cfg(test)]
const MAX_CROSS_CELLS: usize = MAX_CROSS_K * SCALE as usize;

/// Looking for narrow passages: what a candidate cell (`DepthGrid::
/// candidate`) costs until a finer grid has shown it open, in cells of open
/// water. Dear enough that a route only tries one where it saves a real
/// detour (~200 m a cell) and not to cut a corner in a canal the grid shows
/// anyway; cheap enough that a canal lost for a few cells is still found.
const NARROW: f32 = 20.0;
/// Rounds of planning with candidates, checking them, and planning again…
const NARROW_ROUNDS: usize = 6;
/// …each ruling out the candidates this close (cells) to those it tried.
const BAN_R: i64 = 12;

/// 16 directions: the 8 neighbours and the 8 knight moves.
const DIRS: [(i32, i32); 16] = [
    (1, 0),
    (-1, 0),
    (0, 1),
    (0, -1),
    (1, 1),
    (1, -1),
    (-1, 1),
    (-1, -1),
    (2, 1),
    (2, -1),
    (-2, 1),
    (-2, -1),
    (1, 2),
    (1, -2),
    (-1, 2),
    (-1, -2),
];

/// Rows per strip when building a window's clearance in parallel.
const STRIP: usize = 256;

/// Two-pass 3-4 chamfer distance to the 0 cells of `d` (`w`×`h`), in
/// place: other cells start at the cap.
fn chamfer(d: &mut [u8], w: usize, h: usize) {
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let mut v = d[i];
            if x > 0 {
                v = v.min(d[i - 1].saturating_add(3))
            }
            if y > 0 {
                v = v.min(d[i - w].saturating_add(3));
                if x > 0 {
                    v = v.min(d[i - w - 1].saturating_add(4))
                }
                if x + 1 < w {
                    v = v.min(d[i - w + 1].saturating_add(4))
                }
            }
            d[i] = v;
        }
    }
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            let i = y * w + x;
            let mut v = d[i];
            if x + 1 < w {
                v = v.min(d[i + 1].saturating_add(3))
            }
            if y + 1 < h {
                v = v.min(d[i + w].saturating_add(3));
                if x + 1 < w {
                    v = v.min(d[i + w + 1].saturating_add(4))
                }
                if x > 0 {
                    v = v.min(d[i + w - 1].saturating_add(4))
                }
            }
            d[i] = v;
        }
    }
}

/// The grid around A and B with per-cell cost.
struct Window<'a> {
    grid: &'a DepthGrid,
    x0: i64,
    y0: i64,
    w: usize,
    h: usize,
    /// Chamfer distance to the nearest blocked cell (3 per cell, capped);
    /// 0 = blocked.
    clear: Vec<u8>,
    /// Cost by [waterway][clearance]…
    lut: [[f32; 256]; 2],
    /// …plus by [waterway][depth code] (depth preference).
    dlut: [[f32; 64]; 2],
    /// Depth code of the preferred depth (0 = no preference).
    pref_code: u8,
    /// Flags that count as waterway.
    way: u8,
    slack: f32,
    min_cost: f32,
    /// Window cells in a lock chamber → lock.
    locks: std::collections::HashMap<usize, u16>,
    lock_bits: Vec<u64>,
    lock_cost: f32,
    /// Fallback search: blocked cells are passable at `CROSS_*` cost.
    cross: bool,
    /// Looking for narrow passages: candidate cells are passable at
    /// `NARROW` cost, except these (ruled out on a finer grid).
    banned: Option<&'a Opened>,
    /// Cells found open on a finer grid, and the depth code asked for.
    open: &'a Opened,
    need: u8,
}

impl<'a> Window<'a> {
    /// The window [x0, x1) × [y0, y1) of `grid`, with `open` cells
    /// navigable whatever their depth (passages found on a finer grid).
    fn new(grid: &'a DepthGrid, x0: i64, y0: i64, x1: i64, y1: i64, p: Prefs, open: &'a Opened) -> Window<'a> {
        // A lazy grid rasterises the window's tiles now, in parallel, rather
        // than one by one as the rows below reach them.
        grid.prefetch(x0, y0, x1, y1);
        let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let need = depth_code(p.min_depth).max(1);
        // Two-pass 3-4 chamfer distance to blocked cells, capped (fits u8).
        let clear_cells = p.shore_cells.clamp(0.0, MAX_SHORE_CELLS);
        let factor = p.waterway_factor.clamp(0.1, 1.0);
        let prefer = p.waterway != 0 && factor < 1.0;
        let cap = (clear_cells * 3.0) as u8 + 4;
        // In strips of rows, in parallel: a capped distance only looks
        // `cap / 3` cells away, so each strip with that many rows of its
        // neighbours' around it comes out exactly as the whole would.
        let halo = cap as usize / 3 + 1;
        let mut d = vec![0u8; w * h];
        if w > 0 {
            d.par_chunks_mut(STRIP * w).enumerate().for_each(|(k, out)| {
                let (c0, c1) = (k * STRIP, k * STRIP + out.len() / w);
                let (r0, r1) = (c0.saturating_sub(halo), (c1 + halo).min(h));
                let mut buf = vec![0u8; (r1 - r0) * w];
                for (r, row) in buf.chunks_mut(w).enumerate() {
                    grid.row_into(x0, y0 + (r0 + r) as i64, row);
                    for c in row.iter_mut() {
                        *c = if *c & DEPTH >= need { cap } else { 0 };
                    }
                }
                for &(x, y) in open {
                    let (lx, ly) = (x - x0, y - y0 - r0 as i64);
                    if lx >= 0 && ly >= 0 && (lx as usize) < w && (ly as usize) < r1 - r0 {
                        buf[ly as usize * w + lx as usize] = cap;
                    }
                }
                chamfer(&mut buf, w, r1 - r0);
                out.copy_from_slice(&buf[(c0 - r0) * w..(c1 - r0) * w]);
            });
        }
        // Lock chambers are navigable whatever the depth asked for (their
        // depth is not charted).
        let mut locks = std::collections::HashMap::new();
        let mut lock_bits = vec![0u64; (w * h).div_ceil(64)];
        for (&(x, y), &id) in &grid.lock_cells {
            let (lx, ly) = (x - x0, y - y0);
            if lx >= 0 && ly >= 0 && (lx as usize) < w && (ly as usize) < h {
                let i = ly as usize * w + lx as usize;
                locks.insert(i, id);
                lock_bits[i / 64] |= 1 << (i % 64);
                d[i] = d[i].max(1);
            }
        }
        let clear = d;
        let mut lut = [[1.0f32; 256]; 2];
        for c in 0..256 {
            let shore = if clear_cells > 0.0 {
                let near = (1.0 - (c as f32 / 3.0) / clear_cells).max(0.0);
                SHORE_COST * near * near
            } else {
                0.0
            };
            lut[0][c] = 1.0 + shore;
            lut[1][c] = if prefer { (1.0 + shore * WATERWAY_SHORE) * factor } else { 1.0 + shore };
        }
        let min_cost = if prefer { factor } else { 1.0 };
        let mut dlut = [[0.0f32; 64]; 2];
        if p.pref_depth > p.min_depth.max(0.0) {
            let lo = p.min_depth.max(0.0);
            for (c, v) in dlut[0].iter_mut().enumerate().skip(1) {
                let d = (c - 1) as f64 / 2.0; // code → depth (m)
                if d < p.pref_depth {
                    let t = ((p.pref_depth - d) / (p.pref_depth - lo)).clamp(0.0, 1.0) as f32;
                    *v = DEPTH_COST * t * t;
                }
            }
            for c in 0..64 {
                dlut[1][c] = dlut[0][c] * if prefer { factor } else { 1.0 };
            }
        }
        let pref_code = if p.pref_depth > p.min_depth.max(0.0) { depth_code(p.pref_depth) } else { 0 };
        Window {
            grid,
            x0,
            y0,
            w,
            h,
            clear,
            lut,
            dlut,
            pref_code,
            way: p.waterway,
            slack: p.slack.max(1.0),
            min_cost,
            locks,
            lock_bits,
            lock_cost: p.lock_cost.max(0.0),
            cross: false,
            banned: None,
            open,
            need,
        }
    }

    #[inline]
    fn in_lock(&self, i: usize) -> bool {
        self.lock_bits[i / 64] & (1 << (i % 64)) != 0
    }

    #[inline]
    fn raw(&self, i: usize) -> u8 {
        self.grid.at(self.x0 + (i % self.w) as i64, self.y0 + (i / self.w) as i64)
    }

    #[inline]
    fn idx(&self, x: i32, y: i32) -> Option<usize> {
        (x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h).then(|| y as usize * self.w + x as usize)
    }
    /// Navigable water at the asked depth.
    #[inline]
    fn water(&self, x: i32, y: i32) -> bool {
        self.idx(x, y).is_some_and(|i| self.clear[i] != 0)
    }
    /// The search may enter the cell (any cell in a fallback search).
    #[inline]
    fn passable(&self, i: usize) -> bool {
        self.clear[i] != 0 || self.cross || self.maybe(i)
    }
    /// Looking for narrow passages: a blocked cell that may hold one.
    #[inline]
    fn maybe(&self, i: usize) -> bool {
        self.banned.is_some_and(|banned| {
            let c = (self.x0 + (i % self.w) as i64, self.y0 + (i / self.w) as i64);
            self.grid.candidate(c.0, c.1) && !banned.contains(&c)
        })
    }
    /// Water, or a cell that may hold a narrow passage.
    #[inline]
    fn maybe_at(&self, x: i32, y: i32) -> bool {
        self.idx(x, y).is_some_and(|i| self.clear[i] != 0 || self.maybe(i))
    }
    /// A cell that is navigable only because a finer grid found it open.
    fn opened(&self, x: i32, y: i32) -> bool {
        !self.open.is_empty()
            && self.idx(x, y).is_some_and(|i| {
                self.raw(i) & DEPTH < self.need && !self.in_lock(i) && self.open.contains(&(self.x0 + x as i64, self.y0 + y as i64))
            })
    }
    /// Cost of a cell that is not navigable water.
    #[inline]
    fn blocked_cost(&self) -> f32 {
        if self.banned.is_some() && !self.cross { NARROW } else { CROSS }
    }
    #[inline]
    fn cost(&self, i: usize) -> f32 {
        self.cost_raw(i, self.raw(i))
    }
    /// `cost` given the cell's raw grid byte.
    #[inline]
    fn cost_raw(&self, i: usize, raw: u8) -> f32 {
        if self.clear[i] == 0 {
            return self.blocked_cost();
        }
        let w = (raw & self.way != 0) as usize;
        self.lut[w][self.clear[i] as usize] + self.dlut[w][(raw & DEPTH) as usize]
    }
    fn local(&self, c: (i64, i64)) -> (i32, i32) {
        ((c.0 - self.x0) as i32, (c.1 - self.y0) as i32)
    }

    fn nearest_ok(&self, c: (i32, i32), radius: i32) -> Option<(i32, i32)> {
        if self.water(c.0, c.1) {
            return Some(c);
        }
        for r in 1..=radius {
            let mut best: Option<((i32, i32), i32)> = None;
            for dy in -r..=r {
                for dx in -r..=r {
                    if dx.abs() != r && dy.abs() != r {
                        continue;
                    }
                    let p = (c.0 + dx, c.1 + dy);
                    let d = dx * dx + dy * dy;
                    if self.water(p.0, p.1) && best.is_none_or(|b| d < b.1) {
                        best = Some((p, d));
                    }
                }
            }
            if let Some((p, _)) = best {
                return Some(p);
            }
        }
        None
    }

    /// Cost of the straight line between two cell centres and the least
    /// clearance along it, or None if it leaves navigable water.
    /// Also the least depth code along it, capped at the preferred depth,
    /// and the part of the cost spent crossing blocked cells (fallback).
    fn line_cost(&self, a: (i32, i32), b: (i32, i32)) -> Option<(f32, u8, u8, f32)> {
        let (dx, dy) = ((b.0 - a.0) as f32, (b.1 - a.1) as f32);
        let len = dx.hypot(dy);
        let n = (len * 3.0).ceil().max(1.0) as i32;
        let seg = len / n as f32;
        let mut total = 0.0;
        let mut crossing = 0.0;
        let mut min_clear = u8::MAX;
        let mut min_depth = self.pref_code;
        let mut last = usize::MAX;
        for s in 0..=n {
            let t = s as f32 / n as f32;
            let (x, y) = ((a.0 as f32 + 0.5 + dx * t).floor() as i32, (a.1 as f32 + 0.5 + dy * t).floor() as i32);
            let i = self.idx(x, y)?;
            if i != last {
                if !self.passable(i) {
                    return None;
                }
                // A diagonal step needs both side cells clear, as in the
                // search: thin walls are only 8-connected.
                if last != usize::MAX {
                    let (lx, ly) = ((last % self.w) as i32, (last / self.w) as i32);
                    if lx != x && ly != y && !(self.water(x, ly) && self.water(lx, y)) {
                        if !self.cross && !(self.maybe_at(x, ly) && self.maybe_at(lx, y)) {
                            return None;
                        }
                        // Squeezing past a blocked corner is a crossing too.
                        total += self.blocked_cost();
                        crossing += self.blocked_cost();
                    }
                }
                last = i;
                min_clear = min_clear.min(self.clear[i]);
                min_depth = min_depth.min(self.raw(i) & DEPTH);
            }
            // Endpoints count half (trapezoid).
            let wgt = if s == 0 || s == n { 0.5 } else { 1.0 };
            let c = self.cost(i) * seg * wgt;
            total += c;
            if self.clear[i] == 0 {
                crossing += c;
            }
        }
        Some((total, min_clear, min_depth, crossing))
    }

    /// A*. Returns the cell path and the cost to reach each cell on it.
    fn search(&self, sa: (i32, i32), sb: (i32, i32), coarse: &Coarse) -> Result<(Vec<(i32, i32)>, Vec<f32>, usize), String> {
        let mut st = State::new(self.w, self.h);
        let mut open: BinaryHeap<Reverse<(u32, u32)>> = BinaryHeap::new();
        let goal = self.idx(sb.0, sb.1).unwrap();
        let hk = self.min_cost;
        // The straight line at the cheapest cost, or the coarse grid's
        // bound if higher (it sees land to go round, shores and fairways).
        let h = |x: i32, y: i32| (((x - sb.0) as f32).hypot((y - sb.1) as f32) * hk).max(coarse.h(x, y));
        let s = self.idx(sa.0, sa.1).unwrap();
        st.set(s, 0.0, 16);
        open.push(Reverse((h(sa.0, sa.1).to_bits(), s as u32)));
        let mut expanded = 0;
        while let Some(Reverse((_, i))) = open.pop() {
            let i = i as usize;
            if st.closed(i) {
                continue;
            }
            st.close(i);
            if i == goal {
                break;
            }
            expanded += 1;
            let (x, y) = ((i % self.w) as i32, (i / self.w) as i32);
            let ci = self.cost(i);
            let gi = st.g(i);
            for (di, &(dx, dy)) in DIRS.iter().enumerate() {
                let (nx, ny) = (x + dx, y + dy);
                let Some(ni) = self.idx(nx, ny) else { continue };
                if !self.passable(ni) || st.closed(ni) {
                    continue;
                }
                // Don't cut corners: cells the move passes must be water too
                // (in a fallback search, passing them costs a crossing).
                let (sx, sy) = (dx.signum(), dy.signum());
                let sides = match (dx.abs(), dy.abs()) {
                    (1, 1) => [(x + sx, y), (x, y + sy)],
                    (2, 1) => [(x + sx, y), (x + sx, y + sy)],
                    (1, 2) => [(x, y + sy), (x + sx, y + sy)],
                    _ => [(x, y), (x, y)],
                };
                let mut squeeze = 0.0f32;
                for (cx, cy) in sides {
                    if !self.water(cx, cy) {
                        if self.cross {
                            if let Some(si) = self.idx(cx, cy) {
                                squeeze = squeeze.max(self.cost(si));
                            }
                        } else if self.maybe_at(cx, cy) {
                            squeeze = squeeze.max(NARROW);
                        } else {
                            squeeze = f32::INFINITY;
                        }
                    }
                }
                if squeeze.is_infinite() {
                    continue;
                }
                let len = ((dx * dx + dy * dy) as f32).sqrt();
                let mut ng = gi + len * 0.5 * (ci + self.cost(ni)) + squeeze;
                // Entering a lock chamber costs the wait.
                if self.lock_cost > 0.0 && self.in_lock(ni) && (!self.in_lock(i) || self.locks.get(&i) != self.locks.get(&ni)) {
                    ng += self.lock_cost;
                }
                if ng < st.g(ni) {
                    let hn = h(nx, ny);
                    if hn.is_infinite() {
                        continue; // cut off from the goal
                    }
                    st.set(ni, ng, di as u8);
                    open.push(Reverse(((ng + hn).to_bits(), ni as u32)));
                }
            }
        }
        if !st.closed(goal) {
            return Err(NO_ROUTE.into());
        }
        let mut cells = vec![sb];
        let mut costs = vec![st.g(goal)];
        let mut i = goal;
        loop {
            let d = st.from(i) & 0x7f;
            if d == 16 {
                break;
            }
            let (dx, dy) = DIRS[d as usize];
            let (x, y) = ((i % self.w) as i32 - dx, (i / self.w) as i32 - dy);
            i = self.idx(x, y).unwrap();
            cells.push((x, y));
            costs.push(st.g(i));
        }
        cells.reverse();
        costs.reverse();
        Ok((cells, costs, expanded))
    }
}

/// Coarse block side, in units of `DepthGrid::k` (~19 m): 8 → ~150 m, i.e.
/// 16×16 cells of the normal grid.
const COARSE_K: usize = 4;
/// Coarse distances join block centres along the 16 directions of `DIRS`,
/// which can be up to 1/cos(13.3°) ≈ 1.028 times the straight line: scale
/// back by that.
const OCTILE: f32 = 0.972;

/// A lower bound on the cost to the goal from every block of a coarse grid
/// over the window, for the A* heuristic. Each block costs the cheapest of
/// its cells (so fairways, open water and deep water are seen from afar, as
/// are land and shores to go round), and a reverse Dijkstra from the goal's
/// block spreads that over the window. Blocks the goal can't be reached from
/// even on the coarse grid (a block is open if any of its cells is) can't
/// reach it on the fine grid either: the search skips them.
struct Coarse {
    /// Block side in cells.
    s: i32,
    cw: usize,
    /// Cost to the goal's block from each block (∞ = cut off).
    d: Vec<f32>,
    /// Allowance for a cell anywhere in its block: one block diagonal at
    /// the cheapest cost.
    slack: f32,
}

impl Coarse {
    #[inline]
    fn at(&self, x: i32, y: i32) -> f32 {
        self.d[(y / self.s) as usize * self.cw + (x / self.s) as usize]
    }
    /// Lower bound on the cost from cell (x, y) to the goal (window cells),
    /// interpolated bilinearly between block centres: a value that jumped
    /// at block edges would make A* (which never reopens a cell) settle
    /// cells by worse paths.
    #[inline]
    fn h(&self, x: i32, y: i32) -> f32 {
        let own = self.at(x, y);
        if own.is_infinite() {
            return own;
        }
        let s = self.s as f32;
        let ch = (self.d.len() / self.cw) as i32;
        let (fx, fy) = ((x as f32 + 0.5) / s - 0.5, (y as f32 + 0.5) / s - 0.5);
        let (ix, iy) = (fx.floor() as i32, fy.floor() as i32);
        let (tx, ty) = (fx - ix as f32, fy - iy as f32);
        let v = |bx: i32, by: i32| {
            let (bx, by) = (bx.clamp(0, self.cw as i32 - 1), by.clamp(0, ch - 1));
            let d = self.d[by as usize * self.cw + bx as usize];
            if d.is_finite() { d } else { own }
        };
        let top = v(ix, iy) * (1.0 - tx) + v(ix + 1, iy) * tx;
        let bot = v(ix, iy + 1) * (1.0 - tx) + v(ix + 1, iy + 1) * tx;
        let d = top * (1.0 - ty) + bot * ty;
        (d * OCTILE - self.slack).max(0.0)
    }
}

impl Window<'_> {
    /// Navigable water joins `a` and `b` (window cells). The search can
    /// step diagonally (or a knight's move) only past open side cells, so
    /// what it can reach is exactly the 4-connected water: a flood fill
    /// answers this far faster than a search that fails by exhausting it.
    fn connected(&self, a: (i32, i32), b: (i32, i32)) -> bool {
        let (Some(s), Some(g)) = (self.idx(a.0, a.1), self.idx(b.0, b.1)) else { return false };
        if self.clear[s] == 0 || self.clear[g] == 0 {
            return false;
        }
        // (Candidate cells too, when looking for narrow passages.)
        let w = self.w;
        let mut seen = vec![0u64; (w * self.h).div_ceil(64)];
        let mut stack = vec![s as u32];
        seen[s / 64] |= 1 << (s % 64);
        while let Some(i) = stack.pop() {
            let i = i as usize;
            if i == g {
                return true;
            }
            let (x, y) = (i % w, i / w);
            for (ok, j) in [(x > 0, i.wrapping_sub(1)), (x + 1 < w, i + 1), (y > 0, i.wrapping_sub(w)), (y + 1 < self.h, i + w)] {
                if ok && seen[j / 64] & (1 << (j % 64)) == 0 && self.passable(j) {
                    seen[j / 64] |= 1 << (j % 64);
                    stack.push(j as u32);
                }
            }
        }
        false
    }

    /// The coarse heuristic towards `goal` (window cells).
    fn coarse(&self, goal: (i32, i32)) -> Coarse {
        let s = (COARSE_K * self.grid.k() as usize).max(1);
        let (cw, ch) = (self.w.div_ceil(s), self.h.div_ceil(s));
        // Cheapest cell of each block (∞ = no cell the search may enter),
        // a row of blocks per task.
        let mut cmin = vec![f32::INFINITY; cw * ch];
        cmin.par_chunks_mut(cw).enumerate().for_each(|(by, out)| {
            let mut raw = vec![0u8; self.w];
            for y in by * s..((by + 1) * s).min(self.h) {
                self.grid.row_into(self.x0, self.y0 + y as i64, &mut raw);
                for (x, &r) in raw.iter().enumerate() {
                    let i = y * self.w + x;
                    if self.passable(i) {
                        let c = self.cost_raw(i, r);
                        let b = &mut out[x / s];
                        if c < *b {
                            *b = c;
                        }
                    }
                }
            }
        });
        let mut d = vec![f32::INFINITY; cw * ch];
        let g = (goal.1 as usize / s) * cw + goal.0 as usize / s;
        let mut open: BinaryHeap<Reverse<(u32, u32)>> = BinaryHeap::new();
        d[g] = 0.0;
        open.push(Reverse((0f32.to_bits(), g as u32)));
        let sf = s as f32;
        while let Some(Reverse((dk, i))) = open.pop() {
            let i = i as usize;
            let di = f32::from_bits(dk);
            if di > d[i] {
                continue;
            }
            let (x, y) = ((i % cw) as i32, (i / cw) as i32);
            let blk = |x: i32, y: i32| (x >= 0 && y >= 0 && (x as usize) < cw && (y as usize) < ch).then(|| y as usize * cw + x as usize);
            for &(dx, dy) in &DIRS {
                let Some(j) = blk(x + dx, y + dy) else { continue };
                if cmin[j].is_infinite() {
                    continue;
                }
                // The cheapest block the move passes (a knight's move
                // passes two more): a lower bound whichever way it goes.
                let (sx, sy) = (dx.signum(), dy.signum());
                let mut c = cmin[i].min(cmin[j]);
                if dx.abs() + dy.abs() == 3 {
                    for (bx, by) in [(x + sx, y), (x, y + sy), (x + sx, y + sy)] {
                        if let Some(b) = blk(bx, by) {
                            c = c.min(cmin[b]);
                        }
                    }
                }
                let len = ((dx * dx + dy * dy) as f32).sqrt();
                let nd = di + len * sf * c;
                if nd < d[j] {
                    d[j] = nd;
                    open.push(Reverse((nd.to_bits(), j as u32)));
                }
            }
        }
        Coarse { s: s as i32, cw, d, slack: sf * std::f32::consts::SQRT_2 * self.min_cost }
    }
}

/// A* state (cost so far, arrival direction) in 64×64 pages allocated as
/// the search reaches them, so a large window costs memory only where the
/// search goes.
struct State {
    pw: usize,
    w: usize,
    g: Vec<Option<Box<[f32]>>>,
    /// Arrival direction (0..16, 16 = start), +0x80 once closed; 0xff = unseen.
    from: Vec<Option<Box<[u8]>>>,
}

const PAGE: usize = 64;

impl State {
    fn new(w: usize, h: usize) -> State {
        let (pw, ph) = (w.div_ceil(PAGE), h.div_ceil(PAGE));
        State { pw, w, g: (0..pw * ph).map(|_| None).collect(), from: (0..pw * ph).map(|_| None).collect() }
    }
    #[inline]
    fn loc(&self, i: usize) -> (usize, usize) {
        let (x, y) = (i % self.w, i / self.w);
        ((y / PAGE) * self.pw + x / PAGE, (y % PAGE) * PAGE + x % PAGE)
    }
    #[inline]
    fn g(&self, i: usize) -> f32 {
        let (p, o) = self.loc(i);
        self.g[p].as_ref().map_or(f32::INFINITY, |pg| pg[o])
    }
    #[inline]
    fn from(&self, i: usize) -> u8 {
        let (p, o) = self.loc(i);
        self.from[p].as_ref().map_or(0xff, |pg| pg[o])
    }
    #[inline]
    fn closed(&self, i: usize) -> bool {
        let f = self.from(i);
        f != 0xff && f & 0x80 != 0
    }
    fn set(&mut self, i: usize, g: f32, from: u8) {
        let (p, o) = self.loc(i);
        self.g[p].get_or_insert_with(|| vec![f32::INFINITY; PAGE * PAGE].into_boxed_slice())[o] = g;
        self.from[p].get_or_insert_with(|| vec![0xff; PAGE * PAGE].into_boxed_slice())[o] = from;
    }
    fn close(&mut self, i: usize) {
        let (p, o) = self.loc(i);
        if let Some(pg) = self.from[p].as_mut() {
            pg[o] |= 0x80;
        }
    }
}

const NO_ROUTE: &str = "No water route found at this depth";

/// Plans a route from `a` to `b` (world units) with the grid planner.
/// If there is no water route at the asked depth, it falls back to one that
/// crosses as little land, structure or too-shallow water as possible (each
/// crossing at most ~150 m long) and lists the crossings, so a gap in the
/// chart data does not make a route impossible. Each crossing is then
/// planned again on a finer grid (`refine`), which finds passages narrower
/// than a cell of this one (e.g. a bridge opening between fenders) or
/// measures the crossing more closely.
///
/// A passage the finer grid finds open (a bridge opening, say) is then
/// opened on this grid too, and the route planned again: with it open there
/// may be a water route after all, and the fallback's pricing of crossings
/// (cheap next to a long detour or a lock's wait) must not shape a route
/// that has none.
///
/// Last, the route is moved off the buoys and posts it would run over or
/// brush past (`keep_off`).
pub fn plan(grid: &DepthGrid, a: [f64; 2], b: [f64; 2], prefs: Prefs) -> Result<Route, String> {
    let mut r = if prefs.narrow { plan_narrow(grid, a, b, prefs) } else { plan_wide(grid, a, b, prefs) }?;
    let legs = r.points.len();
    keep_off(grid, &mut r, prefs);
    if crate::debug::debug().narrow {
        eprintln!("  kept off buoys and posts: {} corners added, {} still close", r.points.len() - legs, r.close.len());
        eprintln!(
            "  final {:?}",
            r.points.iter().map(|q| [(q[0] * 10.0).round() / 10.0, (q[1] * 10.0).round() / 10.0]).collect::<Vec<_>>()
        );
    }
    Ok(r)
}

/// `plan` looking for narrow passages, and, if the route it finds uses any,
/// also the route that keeps to water the grid shows: an alternative for
/// whoever would rather not squeeze through. There is none if that route
/// takes the same passages after all (there being no other way), or has to
/// cross land or shallows.
#[cfg(test)]
pub fn plan_both(grid: &DepthGrid, a: [f64; 2], b: [f64; 2], prefs: Prefs) -> Result<(Route, Option<Route>), String> {
    let main = plan(grid, a, b, Prefs { narrow: true, ..prefs })?;
    let alt = alternative(grid, a, b, prefs, &main);
    Ok((main, alt))
}

/// The alternative to `main`, a route planned looking for narrow passages
/// (see `plan_both`; apart, so that `main` can be shown while this is
/// still being planned).
pub fn alternative(grid: &DepthGrid, a: [f64; 2], b: [f64; 2], prefs: Prefs, main: &Route) -> Option<Route> {
    if main.narrow.is_empty() {
        return None;
    }
    let near = 3.0 * grid.cs();
    let avoids = |alt: &Route, n: &Crossing| {
        let mid = [(n.from[0] + n.to[0]) / 2.0, (n.from[1] + n.to[1]) / 2.0];
        alt.points.windows(2).all(|w| seg_dist(mid, w[0], w[1]) > near)
    };
    plan(grid, a, b, Prefs { narrow: false, ..prefs })
        .ok()
        .filter(|alt| alt.crossings.is_empty() && main.narrow.iter().any(|n| avoids(alt, n)))
}

/// How far a route keeps from a buoy or a post where there is room (grid
/// cells), or half the way to the next one where two stand closer…
const MARK_KEEP: f64 = 1.0;
/// …and how close counts as close (`Route::close`).
const MARK_MIN: f64 = 0.5;

/// Moves the finished route off the buoys, beacons, piles and mooring posts
/// it passes too close to: `MARK_KEEP` cells off where there is water for
/// it, on the side it already passes on if it can. The planning grid does
/// not show them: a cell is as wide as many a pair of buoys stands apart,
/// so blocking the cells they are in would shut the very passages they
/// mark, and still let a route brush past one at the edge of its cell.
///
/// A leg passing one too close gets a corner beside it; a corner too close
/// to one is moved out. The new legs may only run over cells that are deep
/// enough or that the old ones ran over. Ones at the route's ends are let
/// be (a mooring is somewhere to go). What is left closer than `MARK_MIN`
/// cells is listed in `Route::close`.
fn keep_off(grid: &DepthGrid, r: &mut Route, prefs: Prefs) {
    let n = r.points.len();
    if !grid.any_marks.load(std::sync::atomic::Ordering::Relaxed) || n < 2 {
        return;
    }
    let cs = grid.cs();
    let (keep, least) = (MARK_KEEP * cs, MARK_MIN * cs);
    let need = depth_code(prefs.min_depth).max(1);
    let (a, b) = (r.points[0], r.points[n - 1]);
    let dist = |p: [f64; 2], q: [f64; 2]| (p[0] - q[0]).hypot(p[1] - q[1]);
    // Every mark near the route, with the distance to keep from it.
    let mut marks: Vec<([f64; 2], f64)> = Vec::new();
    for w in r.points.windows(2) {
        let (lo, hi) = ([w[0][0].min(w[1][0]), w[0][1].min(w[1][1])], [w[0][0].max(w[1][0]), w[0][1].max(w[1][1])]);
        for m in grid.marks_near(lo, hi, 2.0 * keep) {
            if seg_dist(m, w[0], w[1]) < 2.0 * keep && dist(m, a) > keep && dist(m, b) > keep && !marks.iter().any(|(o, _)| *o == m) {
                marks.push((m, keep));
            }
        }
    }
    if marks.is_empty() {
        return;
    }
    for i in 0..marks.len() {
        let m = marks[i].0;
        let next = grid.marks_near(m, m, 2.0 * keep).into_iter().filter(|o| *o != m).map(|o| dist(o, m)).fold(f64::MAX, f64::min);
        marks[i].1 = keep.min(next / 2.0);
    }
    // The cells under a leg, and whether a leg runs only over water deep
    // enough or over `old` cells.
    let cells = |p: [f64; 2], q: [f64; 2], f: &mut dyn FnMut((i64, i64)) -> bool| {
        let steps = (dist(p, q) / (cs / 4.0)).ceil().max(1.0) as usize;
        (0..=steps).all(|k| {
            let t = k as f64 / steps as f64;
            f(grid.cell_of([p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t]))
        })
    };
    let fits = |legs: &[([f64; 2], [f64; 2])], old: &[([f64; 2], [f64; 2])]| {
        let mut under = Vec::new();
        for &(p, q) in old {
            cells(p, q, &mut |c| {
                if under.last() != Some(&c) {
                    under.push(c);
                }
                true
            });
        }
        legs.iter().all(|&(p, q)| cells(p, q, &mut |c| grid.at(c.0, c.1) & DEPTH >= need || grid.is_lock(c.0, c.1) || under.contains(&c)))
    };
    // No closer to any other mark than it has to be.
    let clear = |legs: &[([f64; 2], [f64; 2])], but: [f64; 2]| {
        marks.iter().all(|&(o, k)| o == but || legs.iter().all(|&(p, q)| seg_dist(o, p, q) >= 0.9 * k))
    };
    // Connector legs to a start or end off the water are not under way.
    let (first, last) = (r.snapped.0 as usize, |pts: &Vec<[f64; 2]>| pts.len() - 1 - r.snapped.1 as usize);
    let mut budget = 8 * marks.len() + 16;
    'again: while budget > 0 {
        budget -= 1;
        let end = last(&r.points);
        for i in first..end {
            let (p, q) = (r.points[i], r.points[i + 1]);
            for &(m, k) in &marks {
                let d = seg_dist(m, p, q);
                if d >= 0.9 * k {
                    continue;
                }
                let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
                let len = dx.hypot(dy);
                let t = if len > 0.0 { ((m[0] - p[0]) * dx + (m[1] - p[1]) * dy) / (len * len) } else { 0.0 };
                // Away from the mark, on the side passed on: straight out
                // from it, or across the leg where it is run over.
                let out = |c: [f64; 2]| {
                    let e = dist(c, m);
                    if e > 0.01 * cs {
                        [(c[0] - m[0]) / e, (c[1] - m[1]) / e]
                    } else if len > 0.0 {
                        [-dy / len, dx / len]
                    } else {
                        [1.0, 0.0]
                    }
                };
                // A corner of the route nearest: move it. (Not an end.)
                let corner = if t <= 0.0 { i } else { i + 1 };
                if t <= 0.0 || t >= 1.0 {
                    if corner <= first || corner >= end {
                        continue;
                    }
                    let (c, before, after) = (r.points[corner], r.points[corner - 1], r.points[corner + 1]);
                    let u = out(c);
                    for side in [1.0, -1.0] {
                        let v = [m[0] + u[0] * k * side, m[1] + u[1] * k * side];
                        let legs = [(before, v), (v, after)];
                        if clear(&legs, m) && fits(&legs, &[(before, c), (c, after)]) {
                            r.points[corner] = v;
                            continue 'again;
                        }
                    }
                    continue;
                }
                // Else a new corner beside it.
                let c = [p[0] + dx * t, p[1] + dy * t];
                let u = out(c);
                for side in [1.0, -1.0] {
                    let v = [m[0] + u[0] * k * side, m[1] + u[1] * k * side];
                    let legs = [(p, v), (v, q)];
                    if clear(&legs, m) && fits(&legs, &[(p, q)]) {
                        r.points.insert(i + 1, v);
                        continue 'again;
                    }
                }
            }
        }
        break;
    }
    let end = last(&r.points);
    for &(m, _) in &marks {
        let d = r.points[first..=end].windows(2).map(|w| seg_dist(m, w[0], w[1])).fold(f64::MAX, f64::min);
        if d < 0.9 * least {
            r.close.push((m, d));
        }
    }
}

/// `plan` without the experimental search for narrow passages.
fn plan_wide(grid: &DepthGrid, a: [f64; 2], b: [f64; 2], prefs: Prefs) -> Result<Route, String> {
    let mut open = Opened::new();
    let mut r = plan_grid(grid, a, b, prefs, &open, None)?;
    for _ in 0..MAX_REPLANS {
        if r.crossings.is_empty() {
            return Ok(r);
        }
        let (refined, proven, _) = refine(grid, r, prefs);
        let n = open.len();
        open.extend(proven);
        if open.len() == n {
            return Ok(refined);
        }
        match plan_grid(grid, a, b, prefs, &open, None) {
            Ok(next) => r = next,
            Err(_) => return Ok(refined),
        }
    }
    Ok(if r.crossings.is_empty() { r } else { refine(grid, r, prefs).0 })
}

/// `plan`, also looking for passages too narrow for the grid to show
/// (experimental). The grid samples each cell at its centre, so a canal or
/// a gap between skerries narrower than a cell and a half can come out
/// closed, and `plan` then takes whatever detour exists without noticing.
///
/// Here the search may also pass through blocked cells that have charted
/// water somewhere inside (`DepthGrid::candidate`), at `NARROW` cost each.
/// That route is a guess: every stretch of it through such cells is planned
/// again on the finer grid (`refine`). Where the finer grid has a water
/// route, the cells along it are opened (and remembered for later routes);
/// the candidates tried are then ruled out, with those around them, and the
/// route is planned again, until it uses only water and opened cells. Its
/// stretches through opened cells are last checked on the finer grid once
/// more, and follow the path found there.
///
/// With no water route even so, or if the rounds run out, the answer is
/// `plan`'s without this.
fn plan_narrow(grid: &DepthGrid, a: [f64; 2], b: [f64; 2], prefs: Prefs) -> Result<Route, String> {
    let key = (depth_code(prefs.min_depth).max(1), prefs.min_width.to_bits());
    let mut open: Opened = grid.proven.lock().ok().and_then(|m| m.get(&key).cloned()).unwrap_or_default();
    let remember = |open: &Opened| {
        if let Ok(mut m) = grid.proven.lock() {
            m.insert(key, open.clone());
        }
    };
    let mut banned = Opened::new();
    let mut expanded = 0;
    let mut guess = true;
    for round in 0..NARROW_ROUNDS + 2 {
        guess &= round < NARROW_ROUNDS;
        let mut r = match plan_grid(grid, a, b, prefs, &open, guess.then_some(&banned)) {
            Ok(r) => r,
            // Not even through candidates: see what the water alone gives.
            Err(e) if guess => {
                if crate::debug::debug().narrow {
                    eprintln!("narrow round {round}: guess failed: {e}");
                }
                guess = false;
                continue;
            }
            Err(_) => break,
        };
        r.expanded += expanded;
        if crate::debug::debug().narrow {
            eprintln!(
                "narrow round {round}: guess {guess}, {} unproven, {} proven stretches, {} open, {} banned",
                r.crossings.len(),
                r.narrow.len(),
                open.len(),
                banned.len()
            );
        }
        if r.crossings.is_empty() {
            if r.narrow.is_empty() {
                remember(&open);
                return Ok(r);
            }
            // Water and opened cells only: check the opened stretches once
            // more, as they are used now, and follow the finer grid there.
            r.crossings = r.narrow.clone();
            let (mut f, _, widths) = refine(grid, r, prefs);
            if f.crossings.is_empty() {
                for n in &mut f.narrow {
                    n.width = widths.iter().find(|(p, _)| *p == n.from).map(|w| w.1);
                }
                remember(&open);
                return Ok(f);
            }
            // Opened cells from different checks let the route through
            // where the finer grid has no way: close them again.
            let reach = REFINE_MARGIN_K * grid.k() as f64 * grid.cs();
            let gone: Vec<(i64, i64)> =
                open.iter().copied().filter(|&c| f.crossings.iter().any(|x| seg_dist(grid.center_of(c), x.from, x.to) <= reach)).collect();
            if gone.is_empty() {
                break;
            }
            for c in gone {
                open.remove(&c);
                banned.insert(c);
            }
            expanded = f.expanded;
        } else if guess {
            let used = std::mem::take(&mut r.used);
            let (f, proven, _) = refine(grid, r, prefs);
            expanded = f.expanded;
            let before = (open.len(), banned.len());
            open.extend(proven);
            for (x, y) in used {
                for dy in -BAN_R..=BAN_R {
                    for dx in -BAN_R..=BAN_R {
                        if grid.candidate(x + dx, y + dy) {
                            banned.insert((x + dx, y + dy));
                        }
                    }
                }
            }
            // Nothing learnt: the same guess would come again.
            guess = before != (open.len(), banned.len());
        } else {
            break; // no water route: the fallback, as without this
        }
    }
    remember(&open);
    plan_wide(grid, a, b, Prefs { narrow: false, ..prefs })
}

/// Distance from `p` to segment `a`–`b`.
fn seg_dist(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 0.0 { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
    (a[0] + dx * t - p[0]).hypot(a[1] + dy * t - p[1])
}

/// Cells of the grid found open on a finer one (grid cells).
type Opened = std::collections::HashSet<(i64, i64)>;

/// Times to plan again with newly opened passages.
const MAX_REPLANS: usize = 3;

/// The grid cells under polyline `pts` (world units), 4-connected: where
/// two cells in a row touch only at a corner, one side cell too.
fn line_cells(grid: &DepthGrid, pts: &[[f64; 2]]) -> Vec<(i64, i64)> {
    let s = grid.cs();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let n = (((b[0] - a[0]).abs().max((b[1] - a[1]).abs()) / s * 3.0).ceil() as usize).max(1);
        for k in 0..=n {
            let t = k as f64 / n as f64;
            let c = grid.cell_of([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
            match out.last() {
                Some(&l) if l == c => continue,
                Some(&l) if l.0 != c.0 && l.1 != c.1 => out.push((c.0, l.1)),
                _ => {}
            }
            out.push(c);
        }
    }
    out
}

/// Fine grid cells per tile for refining crossings (~2.4 m at 59°N).
const FINE_CELLS: usize = 4 * CELLS;
/// Refine from this far before each crossing to this far after it (in
/// units of `DepthGrid::k`, ~19 m: ~115 m).
const REFINE_MARGIN_K: f64 = 6.0;
/// Largest refining grid, in tiles (each ~1.2 km square).
const REFINE_MAX_TILES: usize = 9;

/// Plans each crossing of a fallback route again on a finer grid, from a
/// little before it to a little after (crossings whose stretches overlap
/// together), and splices the result in if it crosses less: a passage
/// narrower than a grid cell is then found, or the crossing is measured at
/// the finer resolution. Stretches near a lock are left alone (the finer
/// grid has no lock chambers). Also returns the cells of this grid along
/// each stretch the finer grid found a water route through.
fn refine(grid: &DepthGrid, mut r: Route, prefs: Prefs) -> (Route, Vec<(i64, i64)>, Vec<([f64; 2], f64)>) {
    let mut proven = Vec::new();
    // Narrow passages checked against the outlines: (where the stretch's
    // crossings start, the passage's width).
    let mut widths = Vec::new();
    let mesh = prefs.narrow;
    if if mesh { grid.shapes.is_none() } else { grid.refine.is_none() } {
        return (r, proven, widths);
    }
    let unit = grid.k() as f64 * grid.cs();
    let ratio = (FINE_CELLS / grid.cells_per_tile()).max(1) as f32;
    let fine_prefs = Prefs { shore_cells: prefs.shore_cells * ratio, lock_cost: prefs.lock_cost * ratio, narrow: false, ..prefs };
    let crossings = std::mem::take(&mut r.crossings);
    // Stretches [from, to] along the route to refine, merged where they
    // overlap, each with its crossings.
    let total = arc_len(&r.points);
    // (Looking for narrow passages: only the part under way, not the legs
    // joining an end that was off the water to it.)
    let leg = |i: usize| (r.points[i + 1][0] - r.points[i][0]).hypot(r.points[i + 1][1] - r.points[i][1]);
    let n = r.points.len();
    let ends = prefs.narrow && n > 3;
    let lo = if ends && r.snapped.0 { leg(0) } else { 0.0 };
    let hi = if ends && r.snapped.1 { total - leg(n - 2) } else { total };
    let mut groups: Vec<(f64, f64, Vec<Crossing>)> = Vec::new();
    for c in crossings {
        let (s0, s1) = (arc_pos(&r.points, c.from), arc_pos(&r.points, c.to));
        let sa = (s0.min(s1) - REFINE_MARGIN_K * unit).max(lo);
        let sb = (s0.max(s1) + REFINE_MARGIN_K * unit).min(hi).max(sa);
        match groups.last_mut() {
            Some(g) if sa <= g.1 => {
                g.1 = g.1.max(sb);
                g.2.push(c);
            }
            _ => groups.push((sa, sb, vec![c])),
        }
    }
    let len = |cs: &[Crossing]| cs.iter().map(|c| (c.to[0] - c.from[0]).hypot(c.to[1] - c.from[1]) + grid.cs()).sum::<f64>();
    let mut kept: Vec<Crossing> = Vec::new();
    // Last stretch first, so the positions of earlier ones stay valid.
    for (sa, sb, cs) in groups.into_iter().rev() {
        let (pa, ia) = point_at(&r.points, sa);
        let (pb, ib) = point_at(&r.points, sb);
        let refined = (|| {
            // Tiles around the stretch, ~40 m beyond it (~150 m for the
            // outlines, which are only looked at that far).
            let pad = if mesh { 8.0 } else { 2.0 } * unit;
            let pts = std::iter::once(pa).chain(r.points[ia + 1..=ib].iter().copied()).chain(std::iter::once(pb));
            let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
            for p in pts {
                lo = [lo[0].min(p[0] - pad), lo[1].min(p[1] - pad)];
                hi = [hi[0].max(p[0] + pad), hi[1].max(p[1] + pad)];
            }
            let (c0, c1) = (grid.cell_of(lo), grid.cell_of(hi));
            if grid.has_lock_in(c0.0, c0.1, c1.0 + 1, c1.1 + 1) {
                return None;
            }
            let t0 = ((lo[0] / TILE).floor().max(0.0) as i64, (lo[1] / TILE).floor().max(0.0) as i64);
            let t1 = ((hi[0] / TILE).floor() as i64).min(grid.tw as i64 - 1);
            let t1 = (t1, ((hi[1] / TILE).floor() as i64).min(grid.th as i64 - 1));
            let (w, h) = ((t1.0 - t0.0 + 1).max(1) as usize, (t1.1 - t0.1 + 1).max(1) as usize);
            if w * h > REFINE_MAX_TILES {
                return None;
            }
            if mesh {
                // Rocks and wrecks keep the width they have on the normal
                // grid: half a cell around them.
                let half = TILE / CELLS as f64 / 2.0;
                let shapes = (grid.shapes.as_ref()?)(t0, w, h)?;
                let ask = crate::mesh::Ask {
                    need: depth_code(prefs.min_depth).max(1),
                    min_width: prefs.min_width.max(0.0),
                    // Half the width asked for, and the shore margin up to
                    // a cell of the normal grid: more would hold the path to
                    // the middle of every triangle edge in open water too,
                    // which is no smoother and can lead past the end.
                    margin: (prefs.shore_cells as f64 * grid.cs()).min(2.0 * half).max(prefs.min_width / 2.0),
                    hazard_r: half,
                    // About a metre.
                    mark_r: half / 5.0,
                    snap: 4.0 * half,
                };
                let p = crate::mesh::passage(&shapes, pa, pb, lo, hi, &ask);
                if crate::debug::debug().narrow {
                    let widest = crate::mesh::widest(&shapes, pa, pb, lo, hi, &ask);
                    eprintln!(
                        "  outlines: passage {} (width {:?}), widest way {:?} world units",
                        if p.is_some() { "found" } else { "not found" },
                        p.as_ref().map(|p| p.width),
                        widest
                    );
                }
                let p = p?;
                if crate::debug::debug().narrow {
                    eprintln!(
                        "  outlines path {:?}",
                        p.points.iter().map(|q| [(q[0] * 10.0).round() / 10.0, (q[1] * 10.0).round() / 10.0]).collect::<Vec<_>>()
                    );
                }
                let f = Route {
                    points: p.points,
                    expanded: 0,
                    snapped: (false, false),
                    on_waterway: 0.0,
                    locks: Vec::new(),
                    crossings: Vec::new(),
                    narrow: Vec::new(),
                    close: Vec::new(),
                    used: Vec::new(),
                };
                return Some((f, Some(p.width)));
            }
            let fine = (grid.refine.as_ref()?)(t0, w, h, FINE_CELLS)?;
            let f = plan_grid(&fine, pa, pb, fine_prefs, &Opened::new(), None).ok()?;
            (len(&f.crossings) <= len(&cs) + 1e-9).then_some((f, None))
        })();
        match refined {
            Some((f, width)) => {
                if let Some(w) = width {
                    widths.extend(cs.iter().map(|c| (c.from, w)));
                }
                if f.crossings.is_empty() {
                    proven.extend(line_cells(grid, &f.points));
                }
                let mut pts: Vec<[f64; 2]> = r.points[..=ia].to_vec();
                pts.extend_from_slice(&f.points);
                pts.extend_from_slice(&r.points[ib + 1..]);
                pts.dedup();
                r.points = pts;
                r.expanded += f.expanded;
                kept.extend(f.crossings.into_iter().rev());
            }
            None => kept.extend(cs.into_iter().rev()),
        }
    }
    kept.reverse();
    r.crossings = kept;
    (r, proven, widths)
}

/// Length of a polyline.
fn arc_len(pts: &[[f64; 2]]) -> f64 {
    pts.windows(2).map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1])).sum()
}

/// Distance along polyline `pts` to the point on it nearest `p`.
fn arc_pos(pts: &[[f64; 2]], p: [f64; 2]) -> f64 {
    let (mut best, mut best_d, mut acc) = (0.0, f64::MAX, 0.0);
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let l2 = dx * dx + dy * dy;
        let t = if l2 > 0.0 { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
        let d = (a[0] + dx * t - p[0]).hypot(a[1] + dy * t - p[1]);
        if d < best_d {
            (best, best_d) = (acc + t * l2.sqrt(), d);
        }
        acc += l2.sqrt();
    }
    best
}

/// The point at distance `s` along polyline `pts`, and the index of the
/// vertex starting its segment.
fn point_at(pts: &[[f64; 2]], s: f64) -> ([f64; 2], usize) {
    let mut acc = 0.0;
    for (i, w) in pts.windows(2).enumerate() {
        let l = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
        if acc + l >= s || i + 2 == pts.len() {
            let t = if l > 0.0 { ((s - acc) / l).clamp(0.0, 1.0) } else { 0.0 };
            return ([w[0][0] + (w[1][0] - w[0][0]) * t, w[0][1] + (w[1][1] - w[0][1]) * t], i);
        }
        acc += l;
    }
    (pts[0], 0)
}

/// `plan` on one grid, without refining. With `banned`, a search for narrow
/// passages instead: through water and candidate cells other than those,
/// with the candidate stretches listed as crossings (and no fallback).
fn plan_grid(grid: &DepthGrid, a: [f64; 2], b: [f64; 2], prefs: Prefs, open: &Opened, banned: Option<&Opened>) -> Result<Route, String> {
    let (ca, cb) = (grid.cell_of(a), grid.cell_of(b));
    let k = grid.k();
    let inside = |c: (i64, i64)| c.0 >= 0 && c.1 >= 0 && c.0 < grid.width() && c.1 < grid.height();
    if !inside(ca) || !inside(cb) {
        return Err("A or B is outside the detailed chart data".into());
    }
    // Search a window around A and B first (routes rarely stray far), then
    // the whole grid if that fails and it isn't too big.
    let span = (ca.0 - cb.0).abs().max((ca.1 - cb.1).abs());
    let pad = (span / 2).max(256 * k);
    let full = (0, 0, grid.width(), grid.height());
    let near = (
        (ca.0.min(cb.0) - pad).max(0),
        (ca.1.min(cb.1) - pad).max(0),
        (ca.0.max(cb.0) + pad + 1).min(grid.width()),
        (ca.1.max(cb.1) + pad + 1).min(grid.height()),
    );
    let fits = |r: (i64, i64, i64, i64)| (r.2 - r.0) as usize * (r.3 - r.1) as usize <= MAX_CELLS;
    let need = depth_code(prefs.min_depth).max(1);
    // Water joins A and B somewhere in the whole grid (once checked).
    let mut joined: Option<bool> = None;
    let mut last_err = String::new();
    for (x0, y0, x1, y1) in [near, full] {
        if !fits((x0, y0, x1, y1)) {
            if last_err.is_empty() {
                last_err = "Points too far apart for the planner".into();
            }
            break;
        }
        let is_full = (x0, y0, x1, y1) == full;
        // The window doesn't depend on the fallback flag: build it once.
        let timing = crate::debug::debug().timing;
        let t0 = std::time::Instant::now();
        let mut win = Window::new(grid, x0, y0, x1, y1, prefs, open);
        win.banned = banned;
        let t_window = t0.elapsed();
        // ~1 km search radius for moving a point off land into the water.
        let sa = win.nearest_ok(win.local(ca), 50 * k as i32).ok_or("No navigable water near A at this depth")?;
        let sb = win.nearest_ok(win.local(cb), 50 * k as i32).ok_or("No navigable water near B at this depth")?;
        let passes: &[bool] = if banned.is_some() { &[false] } else { &[false, true] };
        for &cross in passes {
            win.cross = cross;
            // A search that fails does so by exhausting all the water it
            // can reach: rule that out with a flood fill first.
            if !cross && (joined == Some(false) || !win.connected(sa, sb)) {
                last_err = NO_ROUTE.into();
                if !is_full && joined.is_none() && fits(full) {
                    let g = |c: (i32, i32)| (c.0 as i64 + win.x0, c.1 as i64 + win.y0);
                    joined = Some(grid.water_connected(g(sa), g(sb), need, open, banned));
                }
                if joined == Some(true) {
                    // A water route goes outside this window: look for it
                    // before settling for crossings in here.
                    break;
                }
                continue;
            }
            let t1 = std::time::Instant::now();
            let coarse = win.coarse(sb);
            let t_coarse = t1.elapsed();
            let t2 = std::time::Instant::now();
            let found = win.search(sa, sb, &coarse);
            let t_search = t2.elapsed();
            match found {
                Ok((cells, costs, expanded)) => {
                    let t3 = std::time::Instant::now();
                    let path = smooth(&win, &cells, &costs);
                    if timing {
                        eprintln!(
                            "  timing: window {}x{} {:.0} ms, heuristic {:.0} ms, search {:.0} ms ({expanded} nodes, {} on the path), smoothing {:.0} ms",
                            win.w,
                            win.h,
                            t_window.as_secs_f64() * 1e3,
                            t_coarse.as_secs_f64() * 1e3,
                            t_search.as_secs_f64() * 1e3,
                            cells.len(),
                            t3.elapsed().as_secs_f64() * 1e3
                        );
                    }
                    let world = |c: (i32, i32)| grid.center_of((c.0 as i64 + win.x0, c.1 as i64 + win.y0));
                    let snapped = (win.local(ca) != sa, win.local(cb) != sb);
                    let mut points = vec![a];
                    if snapped.0 {
                        points.push(world(sa));
                    }
                    points.extend(path.iter().map(|&c| world(c)));
                    if snapped.1 {
                        points.push(world(sb));
                    }
                    points.push(b);
                    points.dedup();
                    let on_waterway = waterway_share(&win, &path);
                    let mut locks: Vec<u16> = Vec::new();
                    let mut last = None;
                    for c in &cells {
                        let id = win.idx(c.0, c.1).and_then(|i| win.locks.get(&i).copied());
                        if let Some(l) = id
                            && last != Some(l)
                            && locks.last() != Some(&l)
                        {
                            locks.push(l);
                        }
                        last = id;
                    }
                    let mut used = Vec::new();
                    let crossings = if cross {
                        crossings_of(&win, &path, |x, y| !win.water(x, y), &mut used)
                    } else if banned.is_some() {
                        // Only the candidates: a blocked cell the path
                        // merely clips is no guess to check.
                        crossings_of(&win, &path, |x, y| !win.water(x, y) && win.maybe_at(x, y), &mut used)
                    } else {
                        Vec::new()
                    };
                    let longest = crossings.iter().map(|c| (c.to[0] - c.from[0]).hypot(c.to[1] - c.from[1])).fold(0.0, f64::max);
                    if cross && longest / grid.cs() > (MAX_CROSS_K as i64 * k) as f64 {
                        last_err = NO_ROUTE.into();
                        continue;
                    }
                    let narrow =
                        if prefs.narrow { crossings_of(&win, &path, |x, y| win.opened(x, y), &mut Vec::new()) } else { Vec::new() };
                    return Ok(Route { points, expanded, snapped, on_waterway, locks, crossings, narrow, close: Vec::new(), used });
                }
                Err(e) => last_err = e,
            }
        }
        if is_full || (banned.is_some() && joined == Some(false)) {
            break;
        }
    }
    Err(last_err)
}

/// Stretches of a (fallback) path through cells that are not navigable at
/// the asked depth, including squeezing diagonally past a blocked corner.
/// `blocked_at` says which cells those are; they are added to `used` (grid
/// cells).
fn crossings_of(win: &Window, path: &[(i32, i32)], blocked_at: impl Fn(i32, i32) -> bool, used: &mut Vec<(i64, i64)>) -> Vec<Crossing> {
    let world = |c: (i32, i32)| win.grid.center_of((c.0 as i64 + win.x0, c.1 as i64 + win.y0));
    let mut out: Vec<Crossing> = Vec::new();
    // The crossing being walked: (first cell, last cell, land, shallowest depth code).
    let mut cur: Option<((i32, i32), (i32, i32), bool, u8)> = None;
    let mut end = |cur: &mut Option<((i32, i32), (i32, i32), bool, u8)>| {
        if let Some((f, t, land, d)) = cur.take() {
            out.push(Crossing { from: world(f), to: world(t), land, depth_m: (d != u8::MAX).then(|| (d - 1) as f64 / 2.0), width: None });
        }
    };
    let mut last: Option<(i32, i32)> = None;
    for w in path.windows(2) {
        let (a, b) = (w[0], w[1]);
        let n = ((b.0 - a.0).abs().max((b.1 - a.1).abs()) * 3).max(1);
        for s in 0..=n {
            let t = s as f64 / n as f64;
            let c =
                ((a.0 as f64 + 0.5 + (b.0 - a.0) as f64 * t).floor() as i32, (a.1 as f64 + 0.5 + (b.1 - a.1) as f64 * t).floor() as i32);
            if last == Some(c) {
                continue;
            }
            let mut blocked: Vec<(i32, i32)> = Vec::new();
            if let Some(l) = last
                && l.0 != c.0
                && l.1 != c.1
            {
                blocked.extend([(c.0, l.1), (l.0, c.1)].into_iter().filter(|s| blocked_at(s.0, s.1)));
            }
            if blocked_at(c.0, c.1) {
                blocked.push(c);
            }
            last = Some(c);
            if blocked.is_empty() {
                end(&mut cur);
                continue;
            }
            used.extend(blocked.iter().map(|&(x, y)| (x as i64 + win.x0, y as i64 + win.y0)));
            let e = cur.get_or_insert((blocked[0], c, false, u8::MAX));
            e.1 = c;
            for &(x, y) in &blocked {
                match win.idx(x, y).map_or(0, |i| win.raw(i) & DEPTH) {
                    0 => e.2 = true,
                    code => e.3 = e.3.min(code),
                }
            }
        }
    }
    end(&mut cur);
    // Crossings a few cells apart are one place: report them as one.
    let gap = 3.0 * win.grid.k() as f64 * win.grid.cs();
    let mut merged: Vec<Crossing> = Vec::new();
    for c in out {
        match merged.last_mut() {
            Some(p) if (c.from[0] - p.to[0]).hypot(c.from[1] - p.to[1]) <= gap => {
                p.to = c.to;
                p.land |= c.land;
                p.depth_m = match (p.depth_m, c.depth_m) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
            _ => merged.push(c),
        }
    }
    merged
}

fn waterway_share(win: &Window, path: &[(i32, i32)]) -> f64 {
    let (mut on, mut all) = (0.0f64, 0.0f64);
    for w in path.windows(2) {
        let (a, b) = (w[0], w[1]);
        let n = ((b.0 - a.0).abs().max((b.1 - a.1).abs()) * 2).max(1);
        let seg = ((b.0 - a.0) as f64).hypot((b.1 - a.1) as f64) / n as f64;
        for s in 0..n {
            let t = (s as f64 + 0.5) / n as f64;
            let (x, y) = ((a.0 as f64 + 0.5 + (b.0 - a.0) as f64 * t) as i32, (a.1 as f64 + 0.5 + (b.1 - a.1) as f64 * t) as i32);
            if let Some(i) = win.idx(x, y) {
                all += seg;
                if win.raw(i) & win.way != 0 {
                    on += seg;
                }
            }
        }
    }
    if all > 0.0 { on / all } else { 0.0 }
}

/// Greedy line-of-sight string pulling: from each waypoint jump to the
/// furthest path cell whose straight line costs no more than the path
/// stretch it replaces; then drop waypoints whose neighbours can be joined
/// as cheaply.
fn smooth(win: &Window, cells: &[(i32, i32)], g: &[f32]) -> Vec<(i32, i32)> {
    if cells.len() <= 2 {
        return cells.to_vec();
    }
    // A shortcut must not pass closer to land or obstacles than the path
    // it replaces (within a third of a cell): smoothing removes kinks, it
    // doesn't trade away the shore margin.
    // Nor into shallower water than it (down to the preferred depth).
    let clear: Vec<u8> = cells.iter().map(|&(x, y)| win.idx(x, y).map_or(0, |i| win.clear[i])).collect();
    let depth: Vec<u8> = cells.iter().map(|&(x, y)| win.idx(x, y).map_or(0, |i| (win.raw(i) & DEPTH).min(win.pref_code))).collect();
    // In a fallback route a shortcut may not cross more blocked cells than
    // the stretch it replaces, and the slack only applies to the rest: with
    // crossings in the stretch, a few percent would buy whole extra cells.
    let mut px = vec![0.0f32; cells.len()];
    if win.cross || win.banned.is_some() {
        for k in 1..cells.len() {
            px[k] = px[k - 1] + win.line_cost(cells[k - 1], cells[k]).map_or(0.0, |l| l.3);
        }
    }
    let ok = |i: usize, j: usize| {
        let need = clear[i..=j].iter().copied().min().unwrap_or(0);
        let need_d = depth[i..=j].iter().copied().min().unwrap_or(0);
        let cross = px[j] - px[i];
        win.line_cost(cells[i], cells[j]).is_some_and(|(c, mc, md, cr)| {
            cr <= cross + 1e-3
                && c - cr <= (g[j] - g[i] - cross).max(0.0) * win.slack + 1e-3
                && mc.saturating_add(CLEAR_TOL) >= need
                && md >= need_d
        })
    };
    let last = cells.len() - 1;
    let mut out = vec![cells[0]];
    let mut i = 0;
    while i < last {
        // Furthest acceptable j by doubling then bisection.
        let mut lo = i + 1;
        let mut step = 1;
        let mut hi = None;
        while lo < last {
            let probe = (lo + step).min(last);
            if ok(i, probe) {
                lo = probe;
                step *= 2;
            } else {
                hi = Some(probe);
                break;
            }
        }
        if let Some(mut hi) = hi {
            while hi - lo > 1 {
                let mid = (lo + hi) / 2;
                if ok(i, mid) { lo = mid } else { hi = mid }
            }
        }
        out.push(cells[lo]);
        i = lo;
    }
    for _ in 0..8 {
        let mut changed = false;
        let mut k = 1;
        while k + 1 < out.len() {
            let (a, m, b) = (out[k - 1], out[k], out[k + 1]);
            let (am, mb) = (win.line_cost(a, m), win.line_cost(m, b));
            let via = am.map_or(f32::INFINITY, |l| l.0) + mb.map_or(f32::INFINITY, |l| l.0);
            let need = am.map_or(0, |l| l.1).min(mb.map_or(0, |l| l.1));
            let need_d = am.map_or(0, |l| l.2).min(mb.map_or(0, |l| l.2));
            let cross = am.map_or(0.0, |l| l.3) + mb.map_or(0.0, |l| l.3);
            if win.line_cost(a, b).is_some_and(|(c, mc, md, cr)| {
                cr <= cross + 1e-3 && c - cr <= (via - cross) * win.slack + 1e-3 && mc.saturating_add(CLEAR_TOL) >= need && md >= need_d
            }) {
                out.remove(k);
                changed = true;
            } else {
                k += 1;
            }
        }
        if !changed {
            break;
        }
    }
    simplify(win, &out)
}

/// Douglas–Peucker: drop waypoints within ~30 m (1.6 × `DepthGrid::k`
/// cells) of the line joining their neighbours, if that line stays in
/// navigable water. Removes the many small kinks from following track
/// polylines.
fn simplify(win: &Window, pts: &[(i32, i32)]) -> Vec<(i32, i32)> {
    fn rec(win: &Window, pts: &[(i32, i32)], keep: &mut Vec<bool>, lo: usize, hi: usize) {
        if hi <= lo + 1 {
            return;
        }
        let simplify_cells = 1.6 * win.grid.k() as f32;
        let (a, b) = (pts[lo], pts[hi]);
        let (dx, dy) = ((b.0 - a.0) as f32, (b.1 - a.1) as f32);
        let len = dx.hypot(dy).max(1e-6);
        let (mut far, mut fd) = (lo, -1.0f32);
        for (k, p) in pts.iter().enumerate().take(hi).skip(lo + 1) {
            let d = ((p.0 - a.0) as f32 * dy - (p.1 - a.1) as f32 * dx).abs() / len;
            if d > fd {
                (far, fd) = (k, d);
            }
        }
        let segs: Vec<_> = pts[lo..=hi].windows(2).filter_map(|w| win.line_cost(w[0], w[1])).collect();
        let need = segs.iter().map(|l| l.1).min().unwrap_or(0);
        let need_d = segs.iter().map(|l| l.2).min().unwrap_or(0);
        let cross: f32 = segs.iter().map(|l| l.3).sum();
        if fd <= simplify_cells
            && win.line_cost(a, b).is_some_and(|l| l.1.saturating_add(CLEAR_TOL) >= need && l.2 >= need_d && l.3 <= cross + 1e-3)
        {
            return; // drop everything in between
        }
        keep[far] = true;
        rec(win, pts, keep, lo, far);
        rec(win, pts, keep, far, hi);
    }
    if pts.len() <= 2 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    *keep.last_mut().unwrap() = true;
    rec(win, pts, &mut keep, 0, pts.len() - 1);
    pts.iter().zip(keep).filter(|(_, k)| *k).map(|(p, _)| *p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEEP: Prefs = Prefs {
        min_depth: 2.0,
        shore_cells: 4.0,
        waterway: WATERWAY,
        waterway_factor: 0.7,
        slack: 1.03,
        pref_depth: 0.0,
        lock_cost: 0.0,
        narrow: false,
        min_width: 0.0,
    };

    #[test]
    fn prefers_deeper_water() {
        // 10 m water with a 3 m bank in the middle of the direct line: with
        // no preference the route crosses it, preferring 6 m goes round.
        let mut t = TileRaster::new();
        t.cells.fill(depth_code(10.0));
        for y in 20..44 {
            for x in 50..78 {
                t.cells[y * CELLS + x] = depth_code(3.0);
            }
        }
        let g = DepthGrid::new(1, 1, vec![((0, 0), t)]);
        let c = DepthGrid::cell_size();
        let (a, b) = ([10.5 * c, 32.5 * c], [117.5 * c, 32.5 * c]);
        // Share of the route over the bank.
        let on_bank = |r: &Route| {
            let (mut on, mut all) = (0, 0);
            for w in r.points.windows(2) {
                for k in 0..200 {
                    let t = k as f64 / 200.0;
                    let (x, y) = ((w[0][0] + (w[1][0] - w[0][0]) * t) / c, (w[0][1] + (w[1][1] - w[0][1]) * t) / c);
                    all += 1;
                    if (50.0..78.0).contains(&x) && (20.0..44.0).contains(&y) {
                        on += 1;
                    }
                }
            }
            on as f64 / all as f64
        };
        let base = Prefs { min_depth: 3.0, shore_cells: 0.0, waterway: 0, ..DEEP };
        assert!(on_bank(&plan(&g, a, b, base).unwrap()) > 0.2);
        let r = plan(&g, a, b, Prefs { pref_depth: 6.0, ..base }).unwrap();
        assert!(on_bank(&r) < 0.05, "{:?}", r.points);
    }

    #[test]
    fn area_from_outline() {
        // A square outline drawn in two pieces fills; a broken one doesn't.
        let a = vec![vec![[2.0, 2.0], [12.0, 2.0], [12.0, 12.0]], vec![[12.0, 12.0], [2.0, 12.0], [2.0, 2.0]]];
        let cells = area_cells(&a).unwrap();
        assert!(cells.contains(&(7, 7)) && !cells.contains(&(14, 7)));
        let b = vec![vec![[2.0, 2.0], [12.0, 2.0], [12.0, 12.0]], vec![[12.0, 12.0], [2.0, 12.0]]];
        assert!(area_cells(&b).is_none());
        let c = clip_polyline(&[[-10.0, 5.0], [5.0, 5.0], [5.0, 50.0]], 10.0);
        assert_eq!(c, vec![vec![[0.0, 5.0], [5.0, 5.0], [5.0, 10.0]]]);
    }

    #[test]
    fn passes_lock() {
        // Two basins of 10 m water split by a land wall; the "chamber" in
        // the wall is only open once the lock is added.
        let mut t = TileRaster::new();
        t.cells.fill(depth_code(10.0));
        for y in 0..CELLS {
            for x in 30..34 {
                t.cells[y * CELLS + x] = 0;
            }
        }
        let mut g = DepthGrid::new(1, 1, vec![((0, 0), t)]);
        let c = DepthGrid::cell_size();
        let (a, b) = ([10.5 * c, 20.5 * c], [50.5 * c, 20.5 * c]);
        // Without the lock only a fallback route over the wall exists.
        let r = plan(&g, a, b, DEEP).expect("fallback route");
        assert_eq!(r.crossings.len(), 1);
        assert!(r.crossings[0].land && r.crossings[0].depth_m.is_none());
        let gates = [[29.5 * c, 40.5 * c], [34.5 * c, 40.5 * c]];
        let names = vec![("Testslussen".to_string(), [32.0 * c, 41.0 * c])];
        g.add_locks(&gates, &names, |_| 0.1);
        let r = plan(&g, a, b, Prefs { lock_cost: 30.0, ..DEEP }).expect("route through lock");
        assert_eq!(r.locks, vec![0]);
        assert_eq!(g.locks[0].name, "Testslussen");
        assert!(r.points.iter().any(|p| (p[1] / c - 40.5).abs() < 3.0), "{:?}", r.points);
    }

    #[test]
    fn refines_crossing() {
        // A land wall across the tile with a 10 m gap: at the normal grid
        // the gap is too narrow (walls of 2 cells either side cover it), so
        // the fallback crosses; the finer grid shows the gap, so the refined
        // route goes through it with no crossing.
        let c = DepthGrid::cell_size();
        let wall = |n: usize, gap: Option<(usize, usize)>| {
            let mut t = TileRaster::with_cells(n);
            t.cells.fill(depth_code(10.0));
            let (x0, x1) = (60 * n / CELLS, 62 * n / CELLS);
            for y in 0..n {
                if gap.is_some_and(|(g0, g1)| y >= g0 && y < g1) {
                    continue;
                }
                for x in x0..x1 {
                    t.cells[y * n + x] = 0;
                }
            }
            t
        };
        let mut g = DepthGrid::new(1, 1, vec![((0, 0), wall(CELLS, None))]);
        let (a, b) = ([30.5 * c, 40.5 * c], [90.5 * c, 40.5 * c]);
        let coarse = plan(&g, a, b, Prefs::shortest(1.0)).expect("fallback route");
        assert_eq!(coarse.crossings.len(), 1);
        g.refine = Some(Box::new(move |t0, w, h, n| {
            assert_eq!((t0, w, h), ((0, 0), 1, 1));
            // Gap of 4 fine cells (~10 m) at fine rows 160..164 (coarse row 40).
            Some(DepthGrid::with_cells(1, 1, n, (0, 0), vec![((0, 0), wall(n, Some((160, 164))))]))
        }));
        let r = plan(&g, a, b, Prefs::shortest(1.0)).expect("refined route");
        assert!(r.crossings.is_empty(), "{} crossings", r.crossings.len());
        // It passes the wall in the gap.
        let fc = DepthGrid::cell_size() / 4.0;
        assert!(r.points.iter().any(|p| (p[1] / fc - 162.0).abs() < 4.0), "{:?}", r.points);
    }

    #[test]
    fn replans_once_passage_proven() {
        // Wall 1 has a gap only the finer grid shows; wall 2, nearer B, is
        // solid but for a far-off opening. Planned as a fallback the route
        // crosses both (wall 2 is cheaper to cross than to go round); once
        // the finer grid proves wall 1's gap, the route is planned again
        // and goes round wall 2 with no crossing.
        let c = DepthGrid::cell_size();
        // Tile `ty` of a 1×2-tile grid of `n` cells per tile side; wall 2
        // runs down to row 240 of 256 (normal cells).
        let walls = |n: usize, ty: usize, gap: Option<(usize, usize)>| {
            let mut t = TileRaster::with_cells(n);
            t.cells.fill(depth_code(10.0));
            let s = n / CELLS;
            for y in 0..n {
                let gy = ty * n + y;
                for x in 60 * s..62 * s {
                    if !gap.is_some_and(|(g0, g1)| gy >= g0 && gy < g1) {
                        t.cells[y * n + x] = 0;
                    }
                }
                if gy < 240 * s {
                    for x in 90 * s..92 * s {
                        t.cells[y * n + x] = 0;
                    }
                }
            }
            t
        };
        let mut g = DepthGrid::new(1, 2, (0..2).map(|ty| ((0, ty), walls(CELLS, ty, None))).collect());
        g.refine = Some(Box::new(move |t0, w, h, n| {
            let tiles = (0..h).map(|dy| ((0, dy), walls(n, t0.1 as usize + dy, Some((160, 164))))).collect();
            Some(DepthGrid::with_cells(w, h, n, t0, tiles))
        }));
        let (a, b) = ([30.5 * c, 40.5 * c], [110.5 * c, 40.5 * c]);
        let r = plan(&g, a, b, Prefs::shortest(1.0)).expect("route");
        assert!(r.crossings.is_empty(), "{} crossings", r.crossings.len());
        // Through wall 1's gap, and round wall 2 by its opening.
        assert!(r.points.iter().any(|p| (p[1] / c - 40.5).abs() < 2.0 && (p[0] / c) < 70.0), "{:?}", r.points);
        assert!(r.points.iter().any(|p| p[1] / c > 238.0), "{:?}", r.points);
    }

    /// 1×2 tiles of 10 m water with a wall (columns 60–61) down to row 240,
    /// open below. On the finer grid the wall has a gap at row 40. The wall
    /// cells of the rows in `cand` are marked as candidates.
    /// One tile of deep water with buoys at `marks` (in cells) and the
    /// cells in `shoal` too shallow.
    fn buoyed(marks: &[[f64; 2]], shoal: &[(usize, usize)]) -> DepthGrid {
        let mut t = TileRaster::new();
        t.cells.fill(depth_code(10.0));
        for &(x, y) in shoal {
            t.cells[y * CELLS + x] = depth_code(0.5);
        }
        t.marks = marks.iter().map(|m| [(m[0] / CELLS as f64) as f32, (m[1] / CELLS as f64) as f32]).collect();
        DepthGrid::new(1, 1, vec![((0, 0), t)])
    }

    /// How close `r` passes point `m` (both in cells here).
    fn passes(r: &Route, m: [f64; 2]) -> f64 {
        let c = DepthGrid::cell_size();
        r.points.windows(2).map(|w| seg_dist([m[0] * c, m[1] * c], w[0], w[1])).fold(f64::MAX, f64::min) / c
    }

    #[test]
    fn route_keeps_off_a_buoy() {
        let c = DepthGrid::cell_size();
        let (a, b) = ([20.5 * c, 60.5 * c], [100.5 * c, 60.5 * c]);
        // Open water: the route is the straight line…
        let r = plan(&buoyed(&[], &[]), a, b, Prefs::shortest(2.0)).unwrap();
        assert_eq!(r.points, vec![a, b]);
        // …also with a buoy well off it, or one at its very start or end
        // (a mooring is somewhere to go)…
        for m in [[60.0, 63.0], [20.7, 60.5], [100.4, 60.2]] {
            let r = plan(&buoyed(&[m], &[]), a, b, Prefs::shortest(2.0)).unwrap();
            assert_eq!(r.points, vec![a, b], "{m:?}");
            assert!(r.close.is_empty());
        }
        // …but round one in its way, on the side it already passed it,
        // a cell off, and barely longer for it.
        for (m, north) in [([60.0, 60.5], false), ([60.0, 60.7], true), ([47.3, 60.4], false), ([60.0, 61.2], true)] {
            let r = plan(&buoyed(&[m], &[]), a, b, Prefs::shortest(2.0)).unwrap();
            let d = passes(&r, m);
            assert!((0.9..=1.01).contains(&d), "{m:?}: passes {d} cells off");
            assert_eq!(r.points.len(), 3, "{m:?}: {:?}", r.points);
            assert_eq!(r.points[1][1] < m[1] * c, north, "{m:?}: side");
            assert!(r.close.is_empty());
            let len: f64 = r.points.windows(2).map(|w| (w[0][0] - w[1][0]).hypot(w[0][1] - w[1][1])).sum();
            assert!(len < 80.1 * c, "{m:?}: {} cells long", len / c);
        }
    }

    #[test]
    fn route_passes_between_a_pair_of_buoys() {
        let c = DepthGrid::cell_size();
        let (a, b) = ([20.5 * c, 60.5 * c], [100.5 * c, 60.5 * c]);
        // Two buoys across the route, which would pass right by one: it
        // goes between them, a cell off each if they stand that far apart,
        // else down the middle…
        for gap in [3.0, 2.2, 1.2] {
            let (n, s) = ([60.0, 60.3], [60.0, 60.3 + gap]);
            let r = plan(&buoyed(&[n, s], &[]), a, b, Prefs::shortest(2.0)).unwrap();
            let y = r.points.iter().find(|p| p[0] > 59.0 * c && p[0] < 61.0 * c).expect("a corner at the pair")[1] / c;
            assert!(y > n[1] && y < s[1], "{gap}: between ({y})");
            let keep = (gap / 2.0).min(1.0);
            for m in [n, s] {
                assert!(passes(&r, m) >= 0.9 * keep, "{gap}: passes {} cells off", passes(&r, m));
            }
            assert!(r.close.is_empty(), "{gap}");
        }
        // …and says so if that is very close.
        let (n, s) = ([60.0, 60.3], [60.0, 60.9]);
        let r = plan(&buoyed(&[n, s], &[]), a, b, Prefs::shortest(2.0)).unwrap();
        assert!((passes(&r, n) - 0.3).abs() < 0.05 && (passes(&r, s) - 0.3).abs() < 0.05);
        assert_eq!(r.close.len(), 2);
    }

    #[test]
    fn route_passes_a_buoy_on_the_side_with_water() {
        let c = DepthGrid::cell_size();
        // A buoy at the edge of a shoal, the route passing it on the shoal
        // side (close, but in water deep enough): it is moved to the
        // other side, not onto the shoal.
        let (a, b) = ([20.5 * c, 60.3 * c], [100.5 * c, 60.3 * c]);
        let m = [60.0, 60.5];
        let shoal: Vec<(usize, usize)> = (55..66).flat_map(|x| (56..60).map(move |y| (x, y))).collect();
        let g = buoyed(&[m], &shoal);
        let r = plan(&g, a, b, Prefs::shortest(2.0)).unwrap();
        assert!(passes(&r, m) >= 0.9, "passes {} cells off", passes(&r, m));
        assert!(r.points.iter().all(|p| p[1] >= 60.0 * c), "south of the shoal: {:?}", r.points);
        assert!(r.points.iter().any(|p| p[1] > m[1] * c), "and of the buoy");
        // Shoal on both sides, a cell's width of water between: no room
        // to move. The route stays, and the buoy is listed.
        let both: Vec<(usize, usize)> = shoal.iter().copied().chain((55..66).flat_map(|x| (61..65).map(move |y| (x, y)))).collect();
        let r = plan(&buoyed(&[m], &both), a, b, Prefs::shortest(2.0)).unwrap();
        assert!(r.points.iter().all(|p| p[1] >= 60.0 * c && p[1] < 61.0 * c), "in the channel: {:?}", r.points);
        assert_eq!(r.close.len(), 1);
        assert!(r.close[0].1 < 0.25 * c);
    }

    /// Two tiles of deep water with a wall of land two cells thick down
    /// column 60 to row 240, solid on the grid; cells of it in the rows
    /// `cand` are candidates for a narrow passage. In the chart's outlines
    /// the wall has a gap `gap` wide (world units) about the middle of
    /// row 40, if any.
    fn narrow_grid(cand: &'static [usize], gap: Option<f64>) -> DepthGrid {
        let c = DepthGrid::cell_size();
        let tile = |ty: usize| {
            let mut t = TileRaster::new();
            t.cells.fill(depth_code(10.0));
            for y in 0..CELLS {
                let gy = ty * CELLS + y;
                if gy < 240 {
                    for x in 60..62 {
                        t.cells[y * CELLS + x] = 0;
                        if cand.contains(&gy) {
                            t.mark(y * CELLS + x);
                        }
                    }
                }
            }
            t
        };
        let mut g = DepthGrid::new(1, 2, (0..2).map(|ty| ((0, ty), tile(ty))).collect());
        g.shapes = Some(Box::new(move |t0, w, h| {
            let rect = |x0: f64, y0: f64, x1: f64, y1: f64| vec![vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]];
            let land = match gap {
                Some(gap) => {
                    vec![rect(60.0 * c, -c, 62.0 * c, 40.5 * c - gap / 2.0), rect(60.0 * c, 40.5 * c + gap / 2.0, 62.0 * c, 240.0 * c)]
                }
                None => vec![rect(60.0 * c, -c, 62.0 * c, 240.0 * c)],
            };
            let tiles = (0..h as i64)
                .map(|dy| {
                    let o = [t0.0 as f64 * TILE, (t0.1 + dy) as f64 * TILE];
                    crate::mesh::Shapes {
                        min: o,
                        max: [o[0] + w as f64 * TILE, o[1] + TILE],
                        areas: vec![(depth_code(10.0), rect(o[0], o[1], o[0] + TILE, o[1] + TILE))],
                        land: land.clone(),
                        walls: Vec::new(),
                        hazards: Vec::new(),
                        marks: Vec::new(),
                        water: false,
                    }
                })
                .collect();
            Some(tiles)
        }));
        g
    }

    #[test]
    fn narrow_passage_found_when_asked() {
        // A detour exists (round the wall's end), so the planner as it was
        // never looks at the wall. Asked to look for narrow passages, it
        // tries the candidate cells, finds the gap in the chart's outlines
        // and goes through it.
        let c = DepthGrid::cell_size();
        let g = narrow_grid(&[40], Some(c));
        assert!(g.candidate(60, 40) && !g.candidate(60, 41) && !g.candidate(59, 40));
        let (a, b) = ([30.5 * c, 40.5 * c], [90.5 * c, 40.5 * c]);
        let round = plan(&g, a, b, Prefs::shortest(1.0)).expect("route");
        assert!(round.crossings.is_empty() && round.narrow.is_empty());
        assert!(round.points.iter().any(|p| p[1] / c > 238.0), "{:?}", round.points);
        let r = plan(&g, a, b, Prefs { narrow: true, ..Prefs::shortest(1.0) }).expect("route");
        assert!(r.crossings.is_empty(), "{} crossings", r.crossings.len());
        assert_eq!(r.narrow.len(), 1);
        assert!(r.points.iter().all(|p| p[1] / c < 60.0), "{:?}", r.points);
        assert!(length(&r) < 0.25 * length(&round));
        // The gap is row 40 (quarter rows 160 to 163): the route passes
        // the wall inside it.
        let fc = c / 4.0;
        let at_wall: Vec<f64> = r
            .points
            .windows(2)
            .filter(|w| (w[0][0] / c - 61.0) * (w[1][0] / c - 61.0) <= 0.0)
            .map(|w| {
                let t = (61.0 * c - w[0][0]) / (w[1][0] - w[0][0]).abs().max(1e-9) * (w[1][0] - w[0][0]).signum();
                (w[0][1] + (w[1][1] - w[0][1]) * t) / fc
            })
            .collect();
        assert!(at_wall.len() == 1 && (160.0..164.0).contains(&at_wall[0]), "{at_wall:?} {:?}", r.points);
        // Found once, it is remembered: the same again.
        let again = plan(&g, a, b, Prefs { narrow: true, ..Prefs::shortest(1.0) }).expect("route");
        assert!((length(&again) - length(&r)).abs() < 1e-6 && again.narrow.len() == 1);
        // And the planner without it is as before.
        let off = plan(&g, a, b, Prefs::shortest(1.0)).expect("route");
        assert_eq!(off.points, round.points);
        // Both at once: the route through the gap, and the way round as
        // the alternative.
        let (main, alt) = plan_both(&g, a, b, Prefs::shortest(1.0)).expect("routes");
        assert_eq!(main.points, r.points);
        assert_eq!(alt.expect("an alternative").points, round.points);
    }

    #[test]
    fn narrow_candidate_disproven() {
        // Candidate cells with no gap behind them in the outlines: the
        // route is the same as without looking.
        let c = DepthGrid::cell_size();
        let g = narrow_grid(&[40, 41, 100], None);
        let (a, b) = ([30.5 * c, 40.5 * c], [90.5 * c, 40.5 * c]);
        let round = plan(&g, a, b, Prefs::shortest(1.0)).expect("route");
        let r = plan(&g, a, b, Prefs { narrow: true, ..Prefs::shortest(1.0) }).expect("route");
        assert!(r.crossings.is_empty() && r.narrow.is_empty());
        assert_eq!(r.points, round.points);
        // One route, then, and no alternative.
        let (main, alt) = plan_both(&g, a, b, Prefs::shortest(1.0)).expect("routes");
        assert_eq!(main.points, round.points);
        assert!(alt.is_none());
    }

    #[test]
    fn narrow_wrong_candidate_then_right_one() {
        // The candidate nearest the straight line (row 100) is solid in the
        // outlines; the one at row 40 has the gap: that one is opened and
        // used.
        let c = DepthGrid::cell_size();
        let g = narrow_grid(&[40, 100], Some(c));
        let (a, b) = ([30.5 * c, 100.5 * c], [90.5 * c, 100.5 * c]);
        let r = plan(&g, a, b, Prefs { narrow: true, ..Prefs::shortest(1.0) }).expect("route");
        assert!(r.crossings.is_empty(), "{} crossings", r.crossings.len());
        assert_eq!(r.narrow.len(), 1);
        assert!(r.points.iter().any(|p| (p[1] / c - 40.5).abs() < 1.5), "{:?}", r.points);
        assert!(r.points.iter().all(|p| p[1] / c < 120.0), "{:?}", r.points);
    }

    #[test]
    fn narrow_passage_checked_on_outlines() {
        // The wall with a gap 0.8 of a cell wide at row 40: it is found,
        // measured, and used only by a boat it is wide enough for.
        let c = DepthGrid::cell_size();
        let gap = 0.8 * c;
        let g = narrow_grid(&[40], Some(gap));
        let (a, b) = ([30.5 * c, 40.5 * c], [90.5 * c, 40.5 * c]);
        let p = Prefs { narrow: true, min_width: 0.5 * c, ..Prefs::shortest(1.0) };
        let r = plan(&g, a, b, p).expect("route");
        assert!(r.crossings.is_empty(), "{} crossings", r.crossings.len());
        assert_eq!(r.narrow.len(), 1);
        let w = r.narrow[0].width.expect("width");
        assert!((w - gap).abs() < 0.01, "{w} for {gap}");
        assert!(r.points.iter().all(|p| p[1] / c < 60.0), "{:?}", r.points);
        // Through the gap itself: between the two pieces of land.
        for x in [60.0, 61.0, 62.0] {
            let ys: Vec<f64> = r
                .points
                .windows(2)
                .filter(|s| (s[0][0] / c - x) * (s[1][0] / c - x) <= 0.0 && s[0][0] != s[1][0])
                .map(|s| (s[0][1] + (s[1][1] - s[0][1]) * (x * c - s[0][0]) / (s[1][0] - s[0][0])) / c)
                .collect();
            assert!(ys.len() == 1 && (ys[0] - 40.5).abs() <= 0.4 + 1e-9, "{ys:?} at {x}: {:?}", r.points);
        }
        // A boat needing a whole cell's width goes round, as without.
        let round = plan(&g, a, b, Prefs::shortest(1.0)).expect("route");
        let wide = plan(&g, a, b, Prefs { min_width: c, ..p }).expect("route");
        assert!(wide.narrow.is_empty() && wide.crossings.is_empty());
        assert_eq!(wide.points, round.points);
    }

    #[test]
    fn raster_trace() {
        // A line through the corner of a cell marks it, though its centre
        // is nowhere near; pieces along the tile's edge are left out.
        let step = EXT / CELLS as f32;
        let mut t = TileRaster::new();
        t.trace(&[[0.0, 0.0], [EXT, 0.0], [EXT, 3.9 * step], [1.1 * step, 0.1 * step]], false, |c| *c = 1);
        assert_eq!(t.cells[0], 0);
        assert_eq!(t.cells[1], 1);
        assert_eq!(t.cells[3 * CELLS + CELLS - 1], 1);
        assert_eq!(t.cells[CELLS - 1], 0);
    }

    #[test]
    fn fallback_crossings() {
        // 10 m water split by a band of 1 m water and a land wall, each
        // narrow enough to cross: at 3 m the fallback route crosses the
        // shallows and says so; a wall wider than the limit stays closed.
        let c = DepthGrid::cell_size();
        let (a, b) = ([10.5 * c, 20.5 * c], [100.5 * c, 20.5 * c]);
        let split = |x0: usize, x1: usize, code: u8| {
            let mut t = TileRaster::new();
            t.cells.fill(depth_code(10.0));
            for y in 0..CELLS {
                for x in x0..x1 {
                    t.cells[y * CELLS + x] = code;
                }
            }
            DepthGrid::new(1, 1, vec![((0, 0), t)])
        };
        let p = Prefs::shortest(3.0);
        let r = plan(&split(50, 54, depth_code(1.0)), a, b, p).expect("fallback route");
        assert_eq!(r.crossings.len(), 1);
        assert!(!r.crossings[0].land);
        assert_eq!(r.crossings[0].depth_m, Some(1.0));
        // Shallow enough water is no crossing at all.
        assert!(plan(&split(50, 54, depth_code(1.0)), a, b, Prefs::shortest(0.5)).unwrap().crossings.is_empty());
        let wide = 50 + MAX_CROSS_CELLS + 2;
        assert!(plan(&split(50, wide, 0), a, b, p).is_err());
    }

    /// 2×1 tiles of open 10 m water with a land wall across the middle
    /// that has a gap at the bottom.
    fn grid() -> DepthGrid {
        let mut t0 = TileRaster::new();
        let mut t1 = TileRaster::new();
        t0.cells.fill(depth_code(10.0));
        t1.cells.fill(depth_code(10.0));
        for y in 0..CELLS - 6 {
            t1.cells[y * CELLS + 4] = 0;
        }
        DepthGrid::new(2, 1, vec![((0, 0), t0), ((1, 0), t1)])
    }

    fn length(r: &Route) -> f64 {
        r.points.windows(2).map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1])).sum()
    }

    #[test]
    fn routes_around_wall() {
        let g = grid();
        let c = DepthGrid::cell_size();
        let a = [10.0 * c, 10.0 * c];
        let b = [(CELLS as f64 + 20.0) * c, 10.0 * c];
        for p in [DEEP, Prefs::shortest(2.0)] {
            let r = plan(&g, a, b, p).expect("route");
            // Must go down through the gap, so some waypoint is near the bottom.
            assert!(r.points.iter().any(|p| p[1] > (CELLS as f64 - 8.0) * c), "{:?}", r.points);
            assert!(r.points.len() < 8, "not smoothed: {}", r.points.len());
        }
        // Too deep a draught: nothing.
        assert!(plan(&g, a, b, Prefs { min_depth: 20.0, ..DEEP }).is_err());
    }

    #[test]
    fn shortest_is_straight_in_open_water() {
        let mut t = TileRaster::new();
        t.cells.fill(depth_code(10.0));
        let g = DepthGrid::new(1, 1, vec![((0, 0), t)]);
        let c = DepthGrid::cell_size();
        // An awkward heading (≈ 27°) that an 8-direction grid zig-zags on.
        let (a, b) = ([5.5 * c, 5.5 * c], [55.5 * c, 30.5 * c]);
        let r = plan(&g, a, b, Prefs::shortest(2.0)).unwrap();
        let straight = (50.0f64).hypot(25.0) * c;
        assert!(length(&r) < straight * 1.001, "{} vs {}", length(&r), straight);
    }

    #[test]
    fn prefers_waterway_and_open_water() {
        // Open water with an island in the middle and a marked track along
        // its north side: going round by the track beats going round south.
        let mut t = TileRaster::new();
        t.cells.fill(depth_code(10.0));
        let n = CELLS;
        for y in 28..36 {
            for x in 20..44 {
                t.cells[y * n + x] = 0;
            }
        }
        for x in 4..60 {
            for y in 23..26 {
                t.cells[y * n + x] |= WATERWAY;
            }
        }
        let g = DepthGrid::new(1, 1, vec![((0, 0), t)]);
        let c = DepthGrid::cell_size();
        let (a, b) = ([4.5 * c, 34.5 * c], [59.5 * c, 34.5 * c]);
        let pref = plan(&g, a, b, DEEP).unwrap();
        assert!(pref.on_waterway > 0.3, "{}", pref.on_waterway);
        let short = plan(&g, a, b, Prefs::shortest(2.0)).unwrap();
        assert!(length(&short) < length(&pref));
    }

    #[test]
    fn wider_margin_keeps_further_off() {
        // A wall along the north edge; going along it, a bigger margin
        // pushes the route further south.
        let mut t = TileRaster::new();
        t.cells.fill(depth_code(10.0));
        for x in 0..CELLS {
            t.cells[2 * CELLS + x] = 0;
        }
        let g = DepthGrid::new(1, 1, vec![((0, 0), t)]);
        let c = DepthGrid::cell_size();
        let (a, b) = ([2.5 * c, 4.5 * c], [(CELLS as f64 - 2.5) * c, 4.5 * c]);
        let off = |cells: f32| {
            let r = plan(&g, a, b, Prefs { shore_cells: cells, waterway: 0, ..DEEP }).unwrap();
            r.points.iter().map(|p| p[1]).fold(0.0, f64::max) / c
        };
        let k = SCALE as f32;
        let (none, small, big) = (off(0.0), off(4.0 * k), off(15.0 * k));
        assert!(none < small && small < big, "{none} {small} {big}");
    }

    #[test]
    fn clearance_strips_match_whole() {
        // Scattered land over more rows than a strip, with a wide margin:
        // the clearance built in strips equals one pass over the whole.
        let tiles: Vec<_> = (0..3)
            .map(|ty| {
                let mut t = TileRaster::new();
                t.cells.fill(depth_code(10.0));
                for (i, c) in t.cells.iter_mut().enumerate() {
                    if (i * 7919 + ty * 104729) % 997 < 3 {
                        *c = 0;
                    }
                }
                ((0, ty), t)
            })
            .collect();
        let g = DepthGrid::new(1, 3, tiles);
        let p = Prefs { shore_cells: 40.0, ..DEEP };
        let (w, h) = (g.width(), g.height());
        assert!(h as usize > STRIP);
        let none = Opened::new();
        let win = Window::new(&g, 0, 0, w, h, p, &none);
        let cap = (40.0f32 * 3.0) as u8 + 4;
        let mut d: Vec<u8> = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .map(|(x, y)| if g.at(x, y) & DEPTH >= depth_code(2.0) { cap } else { 0 })
            .collect();
        chamfer(&mut d, w as usize, h as usize);
        assert!(win.clear == d);
    }

    #[test]
    fn water_route_beyond_window_beats_crossing() {
        // A thin wall between A and B whose only gap lies outside the
        // window first searched around them: the route goes round by the
        // gap rather than crossing the wall.
        let tiles: Vec<_> = (0..6)
            .flat_map(|ty| (0..3).map(move |tx| (tx, ty)))
            .map(|(tx, ty)| {
                let mut t = TileRaster::new();
                t.cells.fill(depth_code(10.0));
                if tx == 1 {
                    for y in 0..CELLS {
                        if ty * CELLS + y < 700 {
                            t.cells[y * CELLS + 72] = 0;
                            t.cells[y * CELLS + 73] = 0;
                        }
                    }
                }
                ((tx, ty), t)
            })
            .collect();
        let g = DepthGrid::new(3, 6, tiles);
        let c = DepthGrid::cell_size();
        let (a, b) = ([100.5 * c, 64.5 * c], [300.5 * c, 64.5 * c]);
        let r = plan(&g, a, b, Prefs::shortest(2.0)).expect("route");
        assert!(r.crossings.is_empty(), "{} crossings", r.crossings.len());
        assert!(r.points.iter().any(|p| p[1] / c > 690.0), "{:?}", r.points);
    }

    #[test]
    fn raster_fill() {
        let mut t = TileRaster::new();
        let sq = vec![vec![[0.0, 0.0], [2048.0, 0.0], [2048.0, 2048.0], [0.0, 2048.0]]];
        t.fill(&sq, |c| *c = 9);
        let n = t.cells.iter().filter(|&&c| c == 9).count();
        assert_eq!(n, CELLS * CELLS / 4);
    }

    /// Tile (x, y) of a 4×3 test chart: open 10 m water with a land bar
    /// across tile (1, y) that has a gap at the bottom, a fairway in row 1,
    /// and nothing in tile (3, 2).
    fn test_tile(x: i64, y: i64) -> Option<TileRaster> {
        if (x, y) == (3, 2) || !(0..4).contains(&x) || !(0..3).contains(&y) {
            return None;
        }
        let mut t = TileRaster::new();
        t.cells.fill(depth_code(10.0));
        if x == 1 {
            for r in 0..CELLS - 6 {
                t.cells[r * CELLS + 60] = 0;
            }
        }
        if y == 1 {
            for c in t.cells.iter_mut() {
                *c |= FAIRWAY;
            }
        }
        Some(t)
    }

    fn lazy_test_grid(count: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> DepthGrid {
        let present = (0..3).flat_map(|y| (0..4).map(move |x| (x, y))).filter(|&p| p != (3, 2));
        DepthGrid::lazy(
            4,
            3,
            present,
            Box::new(move |(x, y)| {
                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                test_tile(x, y)
            }),
        )
    }

    fn eager_test_grid() -> DepthGrid {
        let tiles =
            (0..3).flat_map(|y| (0..4).map(move |x| (x, y))).filter_map(|(x, y)| Some(((x as usize, y as usize), test_tile(x, y)?)));
        DepthGrid::new(4, 3, tiles.collect())
    }

    #[test]
    fn lazy_grid_reads_as_eager_one() {
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = DepthGrid::cell_size();
        let gates = [[1.5 * TILE, 0.5 * TILE], [1.5 * TILE + 3.0 * c, 0.5 * TILE]];
        let area = vec![vec![
            [0.2 * TILE, 2.2 * TILE],
            [0.8 * TILE, 2.2 * TILE],
            [0.8 * TILE, 2.8 * TILE],
            [0.2 * TILE, 2.8 * TILE],
            [0.2 * TILE, 2.2 * TILE],
        ]];
        let mut lazy = lazy_test_grid(count.clone());
        let mut eager = eager_test_grid();
        for g in [&mut lazy, &mut eager] {
            g.add_locks(&gates, &[], |_| 1.0);
            assert!(g.mark_area(&area, TRACK));
        }
        // Locks and areas were noted, not rasterised.
        assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert_eq!(lazy.tiles_loaded(), (0, 11));
        let n = CELLS as i64;
        for y in 0..3 * n {
            for x in 0..4 * n {
                assert_eq!(lazy.at(x, y), eager.at(x, y), "cell {x},{y}");
                assert_eq!(lazy.candidate(x, y), eager.candidate(x, y));
            }
        }
        // Each tile the chart has is rasterised once; the missing one never.
        assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 11);
        assert_eq!(lazy.locks.len(), 1);
        assert!(lazy.at(0 * n + 40, 2 * n + 40) & TRACK != 0);
        // Whole-water tiles keep one value.
        assert!(lazy.bytes() < 11 * CELLS * CELLS);
    }

    #[test]
    fn lazy_grid_plans_like_eager_one_rasterising_only_its_window() {
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let lazy = lazy_test_grid(count.clone());
        let eager = eager_test_grid();
        let c = DepthGrid::cell_size();
        let (a, b) = ([20.5 * c, 20.5 * c], [180.5 * c, 20.5 * c]);
        let (rl, re) = (plan(&lazy, a, b, DEEP).unwrap(), plan(&eager, a, b, DEEP).unwrap());
        assert_eq!(rl.points, re.points);
        let loaded = lazy.tiles_loaded().0;
        assert!(loaded > 0 && loaded <= 11, "{loaded}");
    }

    #[test]
    fn keep_near_drops_tiles_away_from_the_route_and_they_come_back() {
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut g = lazy_test_grid(count.clone());
        let gates = [[3.5 * TILE, 2.5 * TILE - 40.0], [3.5 * TILE, 0.5 * TILE]];
        g.add_locks(&gates[1..], &[], |_| 1.0);
        g.prefetch(0, 0, g.width(), g.height());
        assert_eq!(g.tiles_loaded(), (11, 11));
        let lock_cell = DepthGrid::to_cell(gates[1]);
        let before = g.at(lock_cell.0, lock_cell.1);
        // A route in tile (0, 0): its 3×3 neighbourhood (here 2×2) stays.
        let path = [[0.2 * TILE, 0.2 * TILE], [0.6 * TILE, 0.3 * TILE]];
        g.keep_near(&[&path]);
        assert_eq!(g.tiles_loaded(), (4, 11));
        // A dropped tile is rasterised again, with its lock opened again.
        assert_eq!(g.at(lock_cell.0, lock_cell.1), before);
        assert_eq!(g.tiles_loaded(), (5, 11));
        // Nothing to keep near: all go.
        g.keep_near(&[]);
        assert_eq!(g.tiles_loaded(), (0, 11));
    }
}
