//! A coarse depth grid of the loaded chart.
//!
//! At load time every tile of the most detailed zoom level is rasterised into
//! a `CELLS`×`CELLS` grid of minimum depths (from `DEPARE` depth areas, minus
//! land, shoreline constructions, rocks, wrecks and obstructions), with a flag
//! on cells that lie in a fairway or on a recommended track / navigation line.
//!
//! The route planner below is an A* search over these cells.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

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
    if depth_m.is_nan() || depth_m < 0.0 {
        0
    } else {
        (1.0 + (depth_m * 2.0).floor()).min(63.0) as u8
    }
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
}

impl TileRaster {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::with_cells(CELLS)
    }

    /// A raster with `n`×`n` cells (finer than `CELLS` for refining routes).
    pub fn with_cells(n: usize) -> Self {
        TileRaster { cells: vec![0u8; n * n].into_boxed_slice(), n }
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
            for pair in xs.chunks_exact(2) {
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

    pub fn point(&mut self, p: [f32; 2], mut f: impl FnMut(&mut u8)) {
        let step = EXT / self.n as f32;
        if p[0] < 0.0 || p[1] < 0.0 || p[0] >= EXT || p[1] >= EXT {
            return;
        }
        let (c, r) = ((p[0] / step) as usize, (p[1] / step) as usize);
        f(&mut self.cells[r.min(self.n - 1) * self.n + c.min(self.n - 1)]);
    }
}

/// Depth grid over all tiles of the top zoom level, in world cell coordinates
/// (cell (0,0) is the north-west corner of the loaded data).
pub struct DepthGrid {
    /// Size in tiles.
    pub tw: usize,
    pub th: usize,
    /// Tile → slot in `data` (u32::MAX = no tile).
    slot: Vec<u32>,
    data: Vec<u8>,
    /// Lock chamber cells → index into `locks`.
    lock_cells: std::collections::HashMap<(i64, i64), u16>,
    pub locks: Vec<Lock>,
    /// Cells per tile side (`CELLS`, or more for a refining grid).
    cells: usize,
    /// Tile (top zoom, relative to the data's north-west corner) at cell
    /// (0, 0): non-zero for a refining grid over part of the data.
    origin: (i64, i64),
    /// Rasterises a rectangle of tiles at a finer resolution, for refining
    /// fallback routes: (first tile, tiles across, tiles down, cells per tile).
    pub refine: Option<Box<dyn Fn((i64, i64), usize, usize, usize) -> Option<DepthGrid> + Send + Sync>>,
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
    /// is tile `origin` of the data.
    pub fn with_cells(tw: usize, th: usize, cells: usize, origin: (i64, i64), tiles: Vec<((usize, usize), TileRaster)>) -> Self {
        let mut slot = vec![u32::MAX; tw * th];
        let mut data = Vec::with_capacity(tiles.len() * cells * cells);
        for ((x, y), r) in tiles {
            if x < tw && y < th && r.n == cells {
                slot[y * tw + x] = (data.len() / (cells * cells)) as u32;
                data.extend_from_slice(&r.cells);
            }
        }
        DepthGrid { tw, th, slot, data, lock_cells: Default::default(), locks: Vec::new(), cells, origin, refine: None }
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
        let n = self.cells;
        let s = self.slot[(y / n) * self.tw + x / n];
        if s == u32::MAX {
            return 0;
        }
        self.data[s as usize * n * n + (y % n) * n + x % n]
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
            let c = self.at(x, y);
            if c & DEPTH != 0 {
                self.set(x, y, c | bits);
            }
        }
        true
    }

    /// The cell is in a lock chamber.
    pub fn is_lock(&self, x: i64, y: i64) -> bool {
        !self.lock_cells.is_empty() && self.lock_cells.contains_key(&(x, y))
    }

    fn set(&mut self, x: i64, y: i64, v: u8) -> bool {
        if x < 0 || y < 0 || x >= self.width() || y >= self.height() {
            return false;
        }
        let (xu, yu) = (x as usize, y as usize);
        let n = self.cells;
        let s = self.slot[(yu / n) * self.tw + xu / n];
        if s == u32::MAX {
            return false;
        }
        self.data[s as usize * n * n + (yu % n) * n + xu % n] = v;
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
                let c = g.at(x, y);
                // Water of unknown depth (0 m code), keeping the waterway flag.
                if g.set(x, y, (c & DEPTH).max(1) | (c & WATERWAY)) {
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

    pub fn bytes(&self) -> usize {
        self.data.len() + self.slot.len() * 4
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
        if x > 0 { push(i - 1, &mut m) }
        if x + 1 < w { push(i + 1, &mut m) }
        if y > 0 { push(i - w, &mut m) }
        if y + 1 < h { push(i + w, &mut m) }
    }
    if !m.contains(&0) {
        return None; // nothing enclosed: the outline doesn't close
    }
    Some((0..w * h).filter(|&i| m[i] != 2).map(|i| ((i % w) as i64 + ox, (i / w) as i64 + oy)).collect())
}

// ------------------------------------------------- route planner --------
//
// The route planner: an A* search
// over this grid (16 directions, exact heuristic). A cell costs more the
// closer it is to land or shallows, out to the chosen shore margin, and less
// if it is a charted waterway (when fairways are preferred). With no margin
// and no fairway preference every cell costs the same and the result is the
// shortest path. The cell path is then straightened with line-of-sight
// shortcuts that are no more expensive than the stretch they replace.

pub struct Route {
    /// Waypoints in world units, from A to B.
    pub points: Vec<[f64; 2]>,
    /// Cells expanded by the search.
    #[allow(dead_code)]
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
}

/// A stretch of a fallback route that is not navigable at the asked depth.
pub struct Crossing {
    /// Ends, in world units.
    pub from: [f64; 2],
    pub to: [f64; 2],
    /// It passes land or a shoreline construction (else only shallow water).
    pub land: bool,
    /// Shallowest charted depth on it (m), if it passes charted water.
    pub depth_m: Option<f64>,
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
}

impl Prefs {
    /// No shore margin, no fairway preference: the shortest path.
    #[allow(dead_code)]
    pub fn shortest(min_depth: f64) -> Prefs {
        Prefs { min_depth, shore_cells: 0.0, waterway: 0, waterway_factor: 1.0, slack: DEFAULT_SLACK, pref_depth: 0.0, lock_cost: 0.0 }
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
/// where the path curves gently or steps between waterways.
pub const DEFAULT_SLACK: f32 = 1.05;
/// Largest search window, in cells (1 byte each, plus search state only
/// where the search goes). The whole 14k-tile data set is ~92M cells.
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

/// 16 directions: the 8 neighbours and the 8 knight moves.
const DIRS: [(i32, i32); 16] = [
    (1, 0), (-1, 0), (0, 1), (0, -1),
    (1, 1), (1, -1), (-1, 1), (-1, -1),
    (2, 1), (2, -1), (-2, 1), (-2, -1),
    (1, 2), (1, -2), (-1, 2), (-1, -2),
];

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
}

impl<'a> Window<'a> {
    fn new(grid: &'a DepthGrid, x0: i64, y0: i64, x1: i64, y1: i64, p: Prefs, cross: bool) -> Window<'a> {
        let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let need = depth_code(p.min_depth).max(1);
        // Two-pass 3-4 chamfer distance to blocked cells, capped (fits u8).
        let clear_cells = p.shore_cells.clamp(0.0, MAX_SHORE_CELLS);
        let factor = p.waterway_factor.clamp(0.1, 1.0);
        let prefer = p.waterway != 0 && factor < 1.0;
        let cap = (clear_cells * 3.0) as u8 + 4;
        let mut d = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                if grid.at(x0 + x as i64, y0 + y as i64) & DEPTH >= need {
                    d[y * w + x] = cap;
                }
            }
        }
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let mut v = d[i];
                if x > 0 { v = v.min(d[i - 1].saturating_add(3)) }
                if y > 0 {
                    v = v.min(d[i - w].saturating_add(3));
                    if x > 0 { v = v.min(d[i - w - 1].saturating_add(4)) }
                    if x + 1 < w { v = v.min(d[i - w + 1].saturating_add(4)) }
                }
                d[i] = v;
            }
        }
        for y in (0..h).rev() {
            for x in (0..w).rev() {
                let i = y * w + x;
                let mut v = d[i];
                if x + 1 < w { v = v.min(d[i + 1].saturating_add(3)) }
                if y + 1 < h {
                    v = v.min(d[i + w].saturating_add(3));
                    if x + 1 < w { v = v.min(d[i + w + 1].saturating_add(4)) }
                    if x > 0 { v = v.min(d[i + w - 1].saturating_add(4)) }
                }
                d[i] = v;
            }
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
        Window { grid, x0, y0, w, h, clear, lut, dlut, pref_code, way: p.waterway, slack: p.slack.max(1.0), min_cost, locks, lock_bits, lock_cost: p.lock_cost.max(0.0), cross }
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
        self.cross || self.clear[i] != 0
    }
    #[inline]
    fn cost(&self, i: usize) -> f32 {
        let raw = self.raw(i);
        if self.clear[i] == 0 {
            return CROSS;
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
                        if !self.cross {
                            return None;
                        }
                        // Squeezing past a blocked corner is a crossing too.
                        total += CROSS;
                        crossing += CROSS;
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
    fn search(&self, sa: (i32, i32), sb: (i32, i32)) -> Result<(Vec<(i32, i32)>, Vec<f32>, usize), String> {
        let mut st = State::new(self.w, self.h);
        let mut open: BinaryHeap<Reverse<(u32, u32)>> = BinaryHeap::new();
        let goal = self.idx(sb.0, sb.1).unwrap();
        let hk = self.min_cost;
        let h = |x: i32, y: i32| ((x - sb.0) as f32).hypot((y - sb.1) as f32) * hk;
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
                        if !self.cross {
                            squeeze = f32::INFINITY;
                        } else if let Some(si) = self.idx(cx, cy) {
                            squeeze = squeeze.max(self.cost(si));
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
                    st.set(ni, ng, di as u8);
                    open.push(Reverse(((ng + h(nx, ny)).to_bits(), ni as u32)));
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
pub fn plan(grid: &DepthGrid, a: [f64; 2], b: [f64; 2], prefs: Prefs) -> Result<Route, String> {
    let r = plan_grid(grid, a, b, prefs)?;
    Ok(if r.crossings.is_empty() { r } else { refine(grid, r, prefs) })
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
/// grid has no lock chambers).
fn refine(grid: &DepthGrid, mut r: Route, prefs: Prefs) -> Route {
    let Some(make) = &grid.refine else { return r };
    let unit = grid.k() as f64 * grid.cs();
    let ratio = (FINE_CELLS / grid.cells_per_tile()).max(1) as f32;
    let fine_prefs = Prefs { shore_cells: prefs.shore_cells * ratio, lock_cost: prefs.lock_cost * ratio, ..prefs };
    let crossings = std::mem::take(&mut r.crossings);
    // Stretches [from, to] along the route to refine, merged where they
    // overlap, each with its crossings.
    let total = arc_len(&r.points);
    let mut groups: Vec<(f64, f64, Vec<Crossing>)> = Vec::new();
    for c in crossings {
        let (s0, s1) = (arc_pos(&r.points, c.from), arc_pos(&r.points, c.to));
        let sa = (s0.min(s1) - REFINE_MARGIN_K * unit).max(0.0);
        let sb = (s0.max(s1) + REFINE_MARGIN_K * unit).min(total);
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
            // Tiles around the stretch, ~40 m beyond it.
            let pad = 2.0 * unit;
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
            let fine = make(t0, w, h, FINE_CELLS)?;
            let f = plan_grid(&fine, pa, pb, fine_prefs).ok()?;
            (len(&f.crossings) <= len(&cs) + 1e-9).then_some(f)
        })();
        match refined {
            Some(f) => {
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
    r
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

/// `plan` on one grid, without refining.
fn plan_grid(grid: &DepthGrid, a: [f64; 2], b: [f64; 2], prefs: Prefs) -> Result<Route, String> {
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
    let mut last_err = String::new();
    for (x0, y0, x1, y1) in [near, full] {
        if (x1 - x0) as usize * (y1 - y0) as usize > MAX_CELLS {
            if last_err.is_empty() {
                last_err = "Points too far apart for the planner".into();
            }
            break;
        }
        for cross in [false, true] {
            let win = Window::new(grid, x0, y0, x1, y1, prefs, cross);
            // ~1 km search radius for moving a point off land into the water.
            let sa = win.nearest_ok(win.local(ca), 50 * k as i32).ok_or("No navigable water near A at this depth")?;
            let sb = win.nearest_ok(win.local(cb), 50 * k as i32).ok_or("No navigable water near B at this depth")?;
            match win.search(sa, sb) {
                Ok((cells, costs, expanded)) => {
                    let path = smooth(&win, &cells, &costs);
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
                        if let Some(l) = id {
                            if last != Some(l) && locks.last() != Some(&l) {
                                locks.push(l);
                            }
                        }
                        last = id;
                    }
                    let crossings = if cross { crossings(&win, &path) } else { Vec::new() };
                    let longest = crossings.iter().map(|c| (c.to[0] - c.from[0]).hypot(c.to[1] - c.from[1])).fold(0.0, f64::max);
                    if longest / grid.cs() > (MAX_CROSS_K as i64 * k) as f64 {
                        last_err = NO_ROUTE.into();
                        continue;
                    }
                    return Ok(Route { points, expanded, snapped, on_waterway, locks, crossings });
                }
                Err(e) => last_err = e,
            }
        }
        if (x0, y0, x1, y1) == full {
            break;
        }
    }
    Err(last_err)
}

/// Stretches of a (fallback) path through cells that are not navigable at
/// the asked depth, including squeezing diagonally past a blocked corner.
fn crossings(win: &Window, path: &[(i32, i32)]) -> Vec<Crossing> {
    let world = |c: (i32, i32)| win.grid.center_of((c.0 as i64 + win.x0, c.1 as i64 + win.y0));
    let mut out: Vec<Crossing> = Vec::new();
    // The crossing being walked: (first cell, last cell, land, shallowest depth code).
    let mut cur: Option<((i32, i32), (i32, i32), bool, u8)> = None;
    let mut end = |cur: &mut Option<((i32, i32), (i32, i32), bool, u8)>| {
        if let Some((f, t, land, d)) = cur.take() {
            out.push(Crossing { from: world(f), to: world(t), land, depth_m: (d != u8::MAX).then(|| (d - 1) as f64 / 2.0) });
        }
    };
    let mut last: Option<(i32, i32)> = None;
    for w in path.windows(2) {
        let (a, b) = (w[0], w[1]);
        let n = ((b.0 - a.0).abs().max((b.1 - a.1).abs()) * 3).max(1);
        for s in 0..=n {
            let t = s as f64 / n as f64;
            let c = ((a.0 as f64 + 0.5 + (b.0 - a.0) as f64 * t).floor() as i32, (a.1 as f64 + 0.5 + (b.1 - a.1) as f64 * t).floor() as i32);
            if last == Some(c) {
                continue;
            }
            let mut blocked: Vec<(i32, i32)> = Vec::new();
            if let Some(l) = last {
                if l.0 != c.0 && l.1 != c.1 {
                    blocked.extend([(c.0, l.1), (l.0, c.1)].into_iter().filter(|s| !win.water(s.0, s.1)));
                }
            }
            if !win.water(c.0, c.1) {
                blocked.push(c);
            }
            last = Some(c);
            if blocked.is_empty() {
                end(&mut cur);
                continue;
            }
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
    if win.cross {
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
        if fd <= simplify_cells && win.line_cost(a, b).is_some_and(|l| l.1.saturating_add(CLEAR_TOL) >= need && l.2 >= need_d && l.3 <= cross + 1e-3) {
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

    const DEEP: Prefs = Prefs { min_depth: 2.0, shore_cells: 4.0, waterway: WATERWAY, waterway_factor: 0.7, slack: 1.03, pref_depth: 0.0, lock_cost: 0.0 };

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
    fn raster_fill() {
        let mut t = TileRaster::new();
        let sq = vec![vec![[0.0, 0.0], [2048.0, 0.0], [2048.0, 2048.0], [0.0, 2048.0]]];
        t.fill(&sq, |c| *c = 9);
        let n = t.cells.iter().filter(|&&c| c == 9).count();
        assert_eq!(n, CELLS * CELLS / 4);
    }
}
