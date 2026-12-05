//! Loads a directory of `{z}/{x}/{y}.mvt` tiles or an MBTiles file (every zoom level present)
//! and turns them into GPU-ready geometry: tessellated fills,
//! screen-space-width strokes, symbol instances and labels, all in one shared
//! world coordinate system.
//!
//! Geometry is grouped into spatial *blocks* (8×8 tiles of one zoom level) so
//! the renderer can cull off-screen blocks and pick the zoom level per frame.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use bytemuck::{Pod, Zeroable};
use lyon_tessellation::math::point;
use lyon_tessellation::path::Path as LyonPath;
use lyon_tessellation::{
    BuffersBuilder, FillOptions, FillRule, FillTessellator, FillVertex, LineCap, LineJoin, StrokeOptions, StrokeTessellator, StrokeVertex,
    VertexBuffers,
};
use rayon::prelude::*;

use crate::mbstyle::{IconStyle, Kind};
use crate::mvt::{self, GeomType};
use crate::route::{self, DepthGrid, TileRaster};
use crate::search::{self, Place};
use crate::sprites::SpriteIndex;
use crate::style::{self, Draw, TextRun};
use crate::tiles::{self, TileData};

/// World units: one unit = one tile-pixel at the *highest* zoom level loaded
/// (4096 per tile), measured from the north-west corner of the loaded data.
/// Keeping the origin local keeps f32 precise when zoomed far in.
pub const TILE: f64 = 4096.0;

mod cache;

/// A stable hash of a style's or sprite sheet's files, for telling whether
/// the load results kept for a chart were made with the same ones.
pub fn fingerprint(bytes: &[u8]) -> u64 {
    cache::fnv(bytes)
}

/// Tiles per block side, as a shift (8×8 tiles).
const BLOCK_SHIFT: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct GpuFill {
    pub pos: [f32; 2],
    pub color: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct GpuLine {
    pub pos: [f32; 2],
    pub normal: [f32; 2],
    pub advance: f32,
    pub width: f32,
    pub color: u32,
    pub dash: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct GpuSymbol {
    pub pos: [f32; 2],
    pub size: f32,
    pub min_zoom: f32,
    pub shape: u32,
    pub fill: u32,
    pub stroke: u32,
    pub _pad: u32,
}

/// A sprite-sheet icon instance.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct GpuSprite {
    pub pos: [f32; 2],
    pub uv_day: [f32; 4],
    pub uv_night: [f32; 4],
    /// Logical px at icon-size 1.
    pub size_day: [f32; 2],
    pub size_night: [f32; 2],
    /// icon-size at zoom 12, 15, 17.
    pub scale: [f32; 3],
    /// Degrees clockwise.
    pub rotate: f32,
    /// Visible zoom range.
    pub zoom_range: [f32; 2],
    /// 1: `rotate` is from north, and the icon turns with the chart; 0: it
    /// is from the screen's up.
    pub map: f32,
}

/// A vertex of an area filled with a repeating sprite (`fill-pattern`).
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct GpuPatFill {
    pub pos: [f32; 2],
    pub uv_day: [f32; 4],
    pub uv_night: [f32; 4],
    /// Pattern tile size, logical px.
    pub size_day: [f32; 2],
    pub size_night: [f32; 2],
    pub zoom_range: [f32; 2],
}

/// A vertex of a line drawn with a repeating sprite (`line-pattern`): the
/// image is stretched across the line width and repeated along it.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct GpuPatLine {
    pub pos: [f32; 2],
    pub normal: [f32; 2],
    pub advance: f32,
    /// 0 on one edge of the line, 1 on the other.
    pub side: f32,
    /// line-width (logical px) at zoom 12, 14, 15, 17.
    pub width: [f32; 4],
    pub uv_day: [f32; 4],
    pub uv_night: [f32; 4],
    pub size_day: [f32; 2],
    pub size_night: [f32; 2],
    pub zoom_range: [f32; 2],
}

/// The style's icon rules plus the sprite sheet index.
pub struct Icons {
    pub style: IconStyle,
    pub sprites: SpriteIndex,
}

/// How features are drawn.
pub enum Portrayal {
    /// Built-in S-52-style shapes and colours.
    Basic,
    /// Built-in styling with icons and patterns from a Mapbox GL style.
    Mapbox(Icons),
    /// The IHO S-101 portrayal rules.
    #[cfg(feature = "s101")]
    S101(std::sync::Arc<crate::s101::S101>),
}

impl Portrayal {
    pub fn view(&self) -> PortrayalRef<'_> {
        match self {
            Portrayal::Basic => PortrayalRef::Basic,
            Portrayal::Mapbox(ic) => PortrayalRef::Mapbox(ic),
            #[cfg(feature = "s101")]
            Portrayal::S101(s) => PortrayalRef::S101(s),
        }
    }
}

/// A borrowed [`Portrayal`].
#[derive(Clone, Copy)]
pub enum PortrayalRef<'a> {
    Basic,
    Mapbox(&'a Icons),
    #[cfg(feature = "s101")]
    S101(&'a crate::s101::S101),
}

pub struct Label {
    pub pos: [f32; 2],
    pub runs: Vec<TextRun>,
    pub color: u32,
    pub prio: u16,
    pub min_zoom: f32,
    pub offset: [f32; 2],
    /// Which point of the text sits at the offset anchor: (0, 0) top left,
    /// (0.5, 0.5) centre, (1, 1) bottom right.
    pub align: [f32; 2],
    /// Index into `Scene::levels`, so labels follow the per-frame level choice.
    pub level: u8,
    /// Rotation in radians (clockwise on screen): labels along lines.
    pub angle: f32,
}

/// A run of indices inside one geometry chunk.
#[derive(Clone)]
pub struct DrawRange {
    pub chunk: u32,
    pub indices: std::ops::Range<u32>,
}

pub struct Block {
    /// World-space bbox: x0, y0, x1, y1.
    pub bbox: [f32; 4],
    pub tiles: Vec<(u32, u32)>,
    pub fills: Vec<DrawRange>,
    pub pat_fills: Vec<DrawRange>,
    pub pat_lines: Vec<DrawRange>,
    pub lines: Vec<DrawRange>,
    /// The fills and lines above are on the GPU (streamed in).
    pub resident: bool,
    pub symbols: std::ops::Range<u32>,
    pub sprites: std::ops::Range<u32>,
    /// Instance range into `Scene::tile_rects` (for the stencil mask).
    pub rects: std::ops::Range<u32>,
}

pub struct Level {
    pub zoom: u32,
    pub tiles: HashSet<(u32, u32)>,
    pub blocks: Vec<Block>,
}

pub struct Scene {
    pub levels: Vec<Level>,
    /// The tiles, for building blocks' fills and lines on demand.
    pub source: std::sync::Arc<TileSource>,
    pub symbols: Vec<GpuSymbol>,
    pub sprites: Vec<GpuSprite>,
    /// Per sprite: 0 never hidden (marks, lights, dangers), else hidden
    /// first by the icon declutter the higher it is.
    pub sprite_prio: Vec<u8>,
    /// Tile squares in world units (x0, y0, x1, y1), for coverage masks.
    pub tile_rects: Vec<[f32; 4]>,
    /// Sorted by priority.
    pub labels: Vec<Label>,
    /// Highest zoom level loaded; defines world units.
    pub zoom: u32,
    /// Tile coordinates (at `zoom`) of the world origin.
    pub origin: (u32, u32),
    /// World-space bounding box of the loaded tiles (min, max).
    pub bounds: ([f32; 2], [f32; 2]),
    pub tile_count: usize,
    pub feature_count: usize,
    /// Named features for the search box (not yet de-duplicated).
    pub places: Vec<Place>,
    /// Minimum-depth grid of the top zoom level, for routing.
    pub depth: DepthGrid,
}

impl Scene {
    pub fn proj(&self) -> Proj {
        Proj { zoom: self.zoom, origin: self.origin }
    }

    /// World coordinates → (lon, lat) in degrees.
    pub fn to_lonlat(&self, w: [f64; 2]) -> (f64, f64) {
        self.proj().to_lonlat(w)
    }

    /// Is tile `t` of level `li` fully covered by level `by`'s tiles?
    pub fn covered(&self, li: usize, t: (u32, u32), by: usize) -> bool {
        let (z, bz) = (self.levels[li].zoom, self.levels[by].zoom);
        let set = &self.levels[by].tiles;
        if bz <= z {
            let d = z - bz;
            set.contains(&(t.0 >> d, t.1 >> d))
        } else {
            let d = bz - z;
            if d > 5 {
                return false; // too many descendants to be worth checking
            }
            let n = 1u32 << d;
            (0..n).all(|dy| (0..n).all(|dx| set.contains(&((t.0 << d) + dx, (t.1 << d) + dy))))
        }
    }
}

#[derive(Default)]
struct TileOut {
    fills: BTreeMap<u16, VertexBuffers<GpuFill, u32>>,
    /// Keyed by style layer order.
    pat_fills: BTreeMap<u16, VertexBuffers<GpuPatFill, u32>>,
    pat_lines: BTreeMap<u16, VertexBuffers<GpuPatLine, u32>>,
    lines: BTreeMap<u16, VertexBuffers<GpuLine, u32>>,
    symbols: Vec<GpuSymbol>,
    /// (style layer order, instance, declutter priority)
    sprites: Vec<(u16, GpuSprite, u8)>,
    labels: Vec<Label>,
    features: usize,
    places: Vec<Place>,
    /// The tile has depth areas.
    has_depth: bool,
    /// Lock gate positions (world units), top zoom level only.
    gates: Vec<[f64; 2]>,
    /// Two-way route part outlines (feature id, world units).
    twrtpt: Vec<(u64, Vec<Vec<[f64; 2]>>)>,
}

struct TileRef {
    level: usize,
    z: u32,
    x: u32,
    y: u32,
    data: TileData,
}

/// World units ↔ WGS 84, without the rest of the scene (cheap to copy into
/// a background thread).
#[derive(Clone, Copy)]
pub struct Proj {
    pub zoom: u32,
    pub origin: (u32, u32),
}

impl Proj {
    pub fn to_lonlat(&self, w: [f64; 2]) -> (f64, f64) {
        let n = (1u64 << self.zoom) as f64;
        let x = self.origin.0 as f64 + w[0] / TILE;
        let y = self.origin.1 as f64 + w[1] / TILE;
        let lon = x / n * 360.0 - 180.0;
        let lat = (std::f64::consts::PI * (1.0 - 2.0 * y / n)).sinh().atan().to_degrees();
        (lon, lat)
    }
    pub fn to_world(&self, lon: f64, lat: f64) -> [f64; 2] {
        let n = (1u64 << self.zoom) as f64;
        let x = (lon + 180.0) / 360.0 * n;
        let y = (1.0 - lat.to_radians().tan().asinh() / std::f64::consts::PI) / 2.0 * n;
        [(x - self.origin.0 as f64) * TILE, (y - self.origin.1 as f64) * TILE]
    }
}

/// Position of a tile in world units, and world units per tile-pixel.
#[derive(Clone, Copy)]
struct Xf {
    off: [f32; 2],
    k: f32,
}

impl Xf {
    fn apply(&self, p: [f32; 2]) -> [f32; 2] {
        [self.off[0] + p[0] * self.k, self.off[1] + p[1] * self.k]
    }
}

/// What `process_tile` produces: the fills and lines (streamed in per
/// block), or everything else (labels, icons, places, routing data; for the
/// whole chart at load).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Want {
    Geometry,
    Extras,
}

/// A chart object found by `TileSource::features_at`.
pub struct Hit {
    pub layer: String,
    pub feature: mvt::Feature,
    /// World units from the point (0 inside an area).
    pub dist: f64,
    /// Where it is: a point object's own position, else the point asked.
    pub at: [f64; 2],
}

fn dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn seg_dist(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 0.0 { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
    dist(p, [a[0] + t * dx, a[1] + t * dy])
}

/// The chart's tiles, kept so blocks' geometry can be built when they come
/// into view (read again from the file or MBTiles each time).
pub struct TileSource {
    refs: Vec<TileRef>,
    zmax: u32,
    origin: (u32, u32),
    /// Per level, per block: indices into `refs`, in drawing order.
    blocks: Vec<Vec<Vec<usize>>>,
    /// Top-level tiles by position relative to the origin, for routing.
    top: HashMap<(i64, i64), usize>,
}

/// One block's fills and lines, ready for the GPU. Draw ranges index the
/// block's own meshes.
pub struct BlockGeo {
    pub fills: Chunked<GpuFill>,
    pub pat_fills: Chunked<GpuPatFill>,
    pub pat_lines: Chunked<GpuPatLine>,
    pub lines: Chunked<GpuLine>,
}

impl BlockGeo {
    pub fn bytes(&self) -> usize {
        self.fills.bytes() + self.pat_fills.bytes() + self.pat_lines.bytes() + self.lines.bytes()
    }
}

pub struct Chunked<V> {
    pub meshes: Vec<Mesh<V>>,
    pub ranges: Vec<DrawRange>,
}

impl<V> Chunked<V> {
    fn bytes(&self) -> usize {
        self.meshes.iter().map(Mesh::bytes).sum()
    }
}

impl TileSource {
    fn xf(&self, t: &TileRef) -> Xf {
        let d = self.zmax - t.z;
        Xf {
            off: [(((t.x << d) - self.origin.0) as f64 * TILE) as f32, (((t.y << d) - self.origin.1) as f64 * TILE) as f32],
            k: (1u32 << d) as f32,
        }
    }

    /// Chart objects at world point `w`, from the most detailed tiles there:
    /// points and lines within `tol` world units, and areas containing the
    /// point. Nearest first within each kind (points, lines, areas).
    pub fn features_at(&self, w: [f64; 2], tol: f64) -> Vec<Hit> {
        let span = |t: &TileRef| {
            let xf = self.xf(t);
            let size = TILE * xf.k as f64;
            [xf.off[0] as f64, xf.off[1] as f64, xf.off[0] as f64 + size, xf.off[1] as f64 + size]
        };
        let inside = |r: [f64; 4], m: f64| w[0] >= r[0] - m && w[0] < r[2] + m && w[1] >= r[1] - m && w[1] < r[3] + m;
        let Some(z) = self.refs.iter().filter(|t| inside(span(t), 0.0)).map(|t| t.z).max() else { return Vec::new() };
        let mut hits: Vec<Hit> = Vec::new();
        for t in self.refs.iter().filter(|t| t.z == z && inside(span(t), tol)) {
            let Ok(data) = t.data.read() else { continue };
            let Ok(layers) = mvt::decode_tile(&data) else { continue };
            let xf = self.xf(t);
            for layer in layers {
                let k = xf.k as f64 * TILE / layer.extent.max(1) as f64;
                let to_w = |p: [i32; 2]| [xf.off[0] as f64 + p[0] as f64 * k, xf.off[1] as f64 + p[1] as f64 * k];
                for f in layer.features {
                    let mut at = w;
                    let dist = match f.geom_type {
                        GeomType::Point => {
                            let mut best = f64::INFINITY;
                            for &p in f.parts.iter().flatten() {
                                let d = dist(w, to_w(p));
                                if d < best {
                                    best = d;
                                    at = to_w(p);
                                }
                            }
                            best
                        }
                        GeomType::Line => f
                            .parts
                            .iter()
                            .flat_map(|l| l.windows(2))
                            .map(|s| seg_dist(w, to_w(s[0]), to_w(s[1])))
                            .fold(f64::INFINITY, f64::min),
                        GeomType::Polygon => {
                            // Even-odd over all rings, so holes count.
                            let mut odd = false;
                            for ring in &f.parts {
                                for i in 0..ring.len() {
                                    let (a, b) = (to_w(ring[i]), to_w(ring[(i + 1) % ring.len()]));
                                    if (a[1] > w[1]) != (b[1] > w[1]) && w[0] < a[0] + (w[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]) {
                                        odd = !odd;
                                    }
                                }
                            }
                            if odd { 0.0 } else { f64::INFINITY }
                        }
                        GeomType::Unknown => f64::INFINITY,
                    };
                    if dist > tol {
                        continue;
                    }
                    // A feature cut across tiles comes once per tile.
                    if f.id != 0
                        && let Some(h) = hits.iter_mut().find(|h| h.feature.id == f.id && h.layer == layer.name)
                    {
                        h.dist = h.dist.min(dist);
                        continue;
                    }
                    hits.push(Hit { layer: layer.name.clone(), feature: f, dist, at });
                }
            }
        }
        let rank = |g: GeomType| match g {
            GeomType::Point => 0,
            GeomType::Line => 1,
            _ => 2,
        };
        hits.sort_by(|a, b| rank(a.feature.geom_type).cmp(&rank(b.feature.geom_type)).then(a.dist.total_cmp(&b.dist)));
        hits
    }

    /// Every feature in the most detailed tiles over world rect `r` (x0, y0,
    /// x1, y1), or None when that is more than `max_tiles` tiles.
    pub fn features_in(&self, r: [f64; 4], max_tiles: usize) -> Option<Vec<(String, mvt::Feature)>> {
        let over = |t: &TileRef| {
            let xf = self.xf(t);
            let size = TILE * xf.k as f64;
            let (x0, y0) = (xf.off[0] as f64, xf.off[1] as f64);
            x0 < r[2] && x0 + size > r[0] && y0 < r[3] && y0 + size > r[1]
        };
        let z = self.refs.iter().filter(|t| over(t)).map(|t| t.z).max()?;
        let tiles: Vec<&TileRef> = self.refs.iter().filter(|t| t.z == z && over(t)).collect();
        if tiles.len() > max_tiles {
            return None;
        }
        let out = tiles
            .par_iter()
            .filter_map(|t| mvt::decode_tile(&t.data.read().ok()?).ok())
            .flatten()
            .flat_map_iter(|l| {
                let name = l.name;
                l.features.into_iter().map(move |f| (name.clone(), f))
            })
            .collect();
        Some(out)
    }

    fn top_data(&self, x: i64, y: i64) -> Option<Vec<u8>> {
        self.refs[*self.top.get(&(x, y))?].data.read().ok()
    }

    /// Tessellates the fills and lines of block `bi` of level `li`.
    pub fn build_block(&self, portrayal: PortrayalRef, li: usize, bi: usize) -> BlockGeo {
        let outs: Vec<TileOut> = self.blocks[li][bi]
            .par_iter()
            .filter_map(|&ri| {
                let t = &self.refs[ri];
                let data = t.data.read().ok()?;
                process_tile(&data, self.xf(t), t.level as u8, portrayal, false, (t.z, t.x, t.y), Want::Geometry).ok()
            })
            .collect();
        let mut fill_prios: BTreeMap<u16, Vec<VertexBuffers<GpuFill, u32>>> = BTreeMap::new();
        let mut pf_prios: BTreeMap<u16, Vec<VertexBuffers<GpuPatFill, u32>>> = BTreeMap::new();
        let mut pl_prios: BTreeMap<u16, Vec<VertexBuffers<GpuPatLine, u32>>> = BTreeMap::new();
        let mut line_prios: BTreeMap<u16, Vec<VertexBuffers<GpuLine, u32>>> = BTreeMap::new();
        for o in outs {
            for (p, vb) in o.fills {
                fill_prios.entry(p).or_default().push(vb);
            }
            for (p, vb) in o.pat_fills {
                pf_prios.entry(p).or_default().push(vb);
            }
            for (p, vb) in o.pat_lines {
                pl_prios.entry(p).or_default().push(vb);
            }
            for (p, vb) in o.lines {
                line_prios.entry(p).or_default().push(vb);
            }
        }
        fn chunked<V: Copy>(prios: BTreeMap<u16, Vec<VertexBuffers<V, u32>>>) -> Chunked<V> {
            let mut c = Chunks::new();
            let ranges = c.append(prios);
            Chunked { meshes: c.chunks, ranges }
        }
        BlockGeo { fills: chunked(fill_prios), pat_fills: chunked(pf_prios), pat_lines: chunked(pl_prios), lines: chunked(line_prios) }
    }
}

/// Reads every tile once for the chart's labels, icons, named places and
/// lock gates (or takes them from the copy kept the last time, see
/// `cache`). The routing grid is rasterised per tile as routes need it,
/// and fills and lines per block as the view needs them
/// (`TileSource::build_block`).
pub fn load_with(src: &Path, portrayal: PortrayalRef) -> anyhow::Result<Scene> {
    let mut found = tiles::find(src)?;
    let zmax = found.last().unwrap().0;

    // Origin and bounds in zmax tile coordinates over all levels.
    let (mut ox, mut oy, mut mx, mut my) = (u32::MAX, u32::MAX, 0u32, 0u32);
    for (z, tiles) in &found {
        let d = zmax - z;
        for (x, y, _) in tiles {
            ox = ox.min(x << d);
            oy = oy.min(y << d);
            mx = mx.max((x + 1) << d);
            my = my.max((y + 1) << d);
        }
    }

    let refs: Vec<TileRef> = found
        .iter_mut()
        .enumerate()
        .flat_map(|(li, (z, tiles))| {
            let z = *z;
            tiles.iter_mut().map(move |(x, y, d)| TileRef {
                level: li,
                z,
                x: *x,
                y: *y,
                data: std::mem::replace(d, TileData::File(Default::default())),
            })
        })
        .collect();
    let mut source = TileSource { refs, zmax, origin: (ox, oy), blocks: Vec::new(), top: HashMap::new() };

    // What reading every tile gives, kept from the last time this chart was
    // opened with this style; else read now and kept for next time.
    let cache_path = cache::path_for(src, portrayal);
    let cached = cache_path.as_deref().and_then(|p| {
        let t = std::time::Instant::now();
        let mut kept: HashMap<(u32, u32, u32), TileOut> = cache::read(p)?.into_iter().collect();
        let outs: Option<Vec<(usize, TileOut)>> =
            source.refs.iter().enumerate().map(|(i, t)| Some((i, kept.remove(&(t.z, t.x, t.y))?))).collect();
        let outs = outs.filter(|_| kept.is_empty());
        if outs.is_some() && crate::debug::debug().timing {
            eprintln!("load results from {} in {:.0} ms", p.display(), t.elapsed().as_secs_f64() * 1000.0);
        }
        outs
    });
    let read_all = cached.is_none();
    let outs: Vec<(usize, TileOut)> = if let Some(outs) = cached {
        outs
    } else {
        source
            .refs
            .par_iter()
            .enumerate()
            .filter_map(|(i, t)| {
                let data = match t.data.read() {
                    Ok(d) => d,
                    Err(e) => {
                        eprintln!("skipping {}: {e}", t.data.describe(t.z, t.x, t.y));
                        return None;
                    }
                };
                match process_tile(&data, source.xf(t), t.level as u8, portrayal, t.z == zmax, (t.z, t.x, t.y), Want::Extras) {
                    Ok(o) => Some((i, o)),
                    Err(e) => {
                        eprintln!("skipping {}: {e}", t.data.describe(t.z, t.x, t.y));
                        None
                    }
                }
            })
            .collect()
    };
    if read_all && let Some(p) = &cache_path {
        let t = std::time::Instant::now();
        let all: Vec<((u32, u32, u32), &TileOut)> =
            outs.iter().map(|(i, o)| ((source.refs[*i].z, source.refs[*i].x, source.refs[*i].y), o)).collect();
        // A tile that could not be read is left out, and then the next
        // load reads them all again (it might be readable by then).
        if all.len() == source.refs.len() {
            match cache::write(p, &all) {
                Ok(()) if crate::debug::debug().timing => {
                    eprintln!("kept load results in {} in {:.0} ms", p.display(), t.elapsed().as_secs_f64() * 1000.0)
                }
                Ok(()) => {}
                Err(e) => eprintln!("could not keep load results in {}: {e}", p.display()),
            }
        }
    }

    // A chart with no depth areas at all (OpenStreetMap data): route over
    // everything that isn't land, as water of unknown depth.
    let assumed_depth = !outs.iter().any(|(_, o)| o.has_depth);

    // Group tiles into blocks per level.
    let mut block_map: BTreeMap<(usize, u32, u32), Vec<usize>> = BTreeMap::new();
    let mut out_of: HashMap<usize, usize> = HashMap::new(); // ref index -> outs index
    for (oi, (ri, _)) in outs.iter().enumerate() {
        let t = &source.refs[*ri];
        block_map.entry((t.level, t.x >> BLOCK_SHIFT, t.y >> BLOCK_SHIFT)).or_default().push(*ri);
        out_of.insert(*ri, oi);
    }

    let mut levels: Vec<Level> = found
        .iter()
        .map(|(z, tiles)| Level { zoom: *z, tiles: tiles.iter().map(|(x, y, _)| (*x, *y)).collect(), blocks: Vec::new() })
        .collect();
    source.blocks = vec![Vec::new(); levels.len()];
    let mut symbols = Vec::new();
    let mut sprites = Vec::new();
    let mut sprite_prio: Vec<u8> = Vec::new();
    let mut tile_rects = Vec::new();
    let mut labels = Vec::new();
    let mut feature_count = 0;
    let mut places = Vec::new();
    let mut gates: Vec<[f64; 2]> = Vec::new();
    let mut twrtpt: BTreeMap<u64, Vec<Vec<[f64; 2]>>> = BTreeMap::new();
    let mut outs: Vec<Option<TileOut>> = outs.into_iter().map(|(_, o)| Some(o)).collect();

    for ((li, _, _), members) in block_map {
        let d = zmax - levels[li].zoom;
        let mut bbox = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        let sym_start = symbols.len() as u32;
        let mut block_sprites: Vec<(u16, GpuSprite, u8)> = Vec::new();
        let rect_start = tile_rects.len() as u32;
        let mut tiles = Vec::new();
        for &ri in &members {
            let t = &source.refs[ri];
            let mut o = outs[out_of[&ri]].take().unwrap();
            places.append(&mut o.places);
            gates.append(&mut o.gates);
            for (id, mut pieces) in o.twrtpt.drain(..) {
                twrtpt.entry(id).or_default().append(&mut pieces);
            }
            let x0 = (((t.x << d) - ox) as f64 * TILE) as f32;
            let y0 = (((t.y << d) - oy) as f64 * TILE) as f32;
            let s = ((1u32 << d) as f64 * TILE) as f32;
            let r = [x0, y0, x0 + s, y0 + s];
            bbox = [bbox[0].min(r[0]), bbox[1].min(r[1]), bbox[2].max(r[2]), bbox[3].max(r[3])];
            tile_rects.push(r);
            tiles.push((t.x, t.y));
            feature_count += o.features;
            symbols.extend(o.symbols);
            block_sprites.extend(o.sprites);
            labels.extend(o.labels);
        }
        // Draw icons in style order (stable, so feature order is kept).
        block_sprites.sort_by_key(|s| s.0);
        let spr_start = sprites.len() as u32;
        sprite_prio.extend(block_sprites.iter().map(|s| s.2));
        sprites.extend(block_sprites.into_iter().map(|s| s.1));
        source.blocks[li].push(members);
        levels[li].blocks.push(Block {
            bbox,
            tiles,
            fills: Vec::new(),
            pat_fills: Vec::new(),
            pat_lines: Vec::new(),
            lines: Vec::new(),
            resident: false,
            symbols: sym_start..symbols.len() as u32,
            sprites: spr_start..sprites.len() as u32,
            rects: rect_start..tile_rects.len() as u32,
        });
    }
    labels.sort_by_key(|l| l.prio);

    let tile_count = source.refs.len();
    source.top =
        source.refs.iter().enumerate().filter(|(_, t)| t.z == zmax).map(|(i, t)| (((t.x - ox) as i64, (t.y - oy) as i64), i)).collect();
    let source = std::sync::Arc::new(source);

    // Depth grid, rasterised a tile at a time as routes need it, with lock
    // chambers opened up between lock gates.
    let tiles = source.clone();
    let present: Vec<(usize, usize)> = source.top.keys().map(|&(x, y)| (x as usize, y as usize)).collect();
    let mut depth = DepthGrid::lazy(
        (mx - ox) as usize,
        (my - oy) as usize,
        present,
        Box::new(move |(x, y)| {
            let d = depths_of(&tiles.top_data(x, y)?).ok()?;
            Some(d.rasterize_with(route::CELLS, assumed_depth, true))
        }),
    );
    depth.assumed_depth = assumed_depth;
    {
        let proj = Proj { zoom: zmax, origin: (ox, oy) };
        let metres_per_unit = move |w: [f64; 2]| {
            let (_, lat) = proj.to_lonlat(w);
            40_075_016.686 * lat.to_radians().cos() / (1u64 << zmax) as f64 / TILE
        };
        let names: Vec<(String, [f64; 2])> = places.iter().map(|p| (p.name.clone(), [p.pos[0] as f64, p.pos[1] as f64])).collect();
        depth.add_locks(&gates, &names, metres_per_unit);
    }
    // Two-way route parts: fill each area whose outline closes.
    let filled = twrtpt.values().filter(|outline| depth.mark_area(outline, route::TRACK)).count();
    if !twrtpt.is_empty() {
        eprintln!("two-way route parts: {filled} of {} areas closed and filled", twrtpt.len());
    }
    // The route planner rasterises a few top-level tiles finer on demand…
    // …or takes their outlines, for checking a narrow passage exactly.
    let tiles = source.clone();
    depth.shapes = Some(Box::new(move |(tx, ty), w, h| {
        let shapes: Vec<crate::mesh::Shapes> = (0..h as i64)
            .flat_map(|dy| (0..w as i64).map(move |dx| (tx + dx, ty + dy)))
            .filter_map(|(x, y)| shapes_tile(&tiles.top_data(x, y)?, [x as f64 * TILE, y as f64 * TILE], assumed_depth).ok())
            .collect();
        (!shapes.is_empty()).then_some(shapes)
    }));
    let tiles = source.clone();
    depth.refine = Some(Box::new(move |(tx, ty), w, h, n| {
        let rasters: Vec<((usize, usize), TileRaster)> = (0..h as i64)
            .flat_map(|dy| (0..w as i64).map(move |dx| (dx, dy)))
            .collect::<Vec<_>>()
            .par_iter()
            .filter_map(|&(dx, dy)| {
                let data = tiles.top_data(tx + dx, ty + dy)?;
                Some(((dx as usize, dy as usize), raster_tile(&data, n).ok()?))
            })
            .collect();
        (!rasters.is_empty()).then(|| DepthGrid::with_cells(w, h, n, (tx, ty), rasters))
    }));

    Ok(Scene {
        levels,
        source,
        symbols,
        sprites,
        sprite_prio,
        tile_rects,
        labels,
        zoom: zmax,
        origin: (ox, oy),
        bounds: ([0.0, 0.0], [((mx - ox) as f64 * TILE) as f32, ((my - oy) as f64 * TILE) as f32]),
        tile_count,
        feature_count,
        places,
        depth,
    })
}

pub struct Mesh<V> {
    pub vertices: Vec<V>,
    pub indices: Vec<u32>,
}

impl<V> Mesh<V> {
    pub fn bytes(&self) -> usize {
        std::mem::size_of_val(&self.vertices[..]) + std::mem::size_of_val(&self.indices[..])
    }
}

/// Max size of one chunk's vertex (and index) buffer.
const CHUNK_BYTES: usize = 64 << 20;

struct Chunks<V> {
    chunks: Vec<Mesh<V>>,
}

impl<V: Copy> Chunks<V> {
    fn new() -> Self {
        Self { chunks: vec![Mesh { vertices: Vec::new(), indices: Vec::new() }] }
    }

    /// Append one block's buckets in priority order, starting a new chunk
    /// whenever the current one would outgrow `CHUNK_BYTES`. Returns the
    /// index ranges to draw for the block.
    fn append(&mut self, prios: BTreeMap<u16, Vec<VertexBuffers<V, u32>>>) -> Vec<DrawRange> {
        let vsize = std::mem::size_of::<V>();
        let mut ranges: Vec<DrawRange> = Vec::new();
        for (_, bufs) in prios {
            for vb in bufs {
                if vb.indices.is_empty() {
                    continue;
                }
                let cur = self.chunks.last().unwrap();
                let grow_v = (cur.vertices.len() + vb.vertices.len()) * vsize;
                let grow_i = (cur.indices.len() + vb.indices.len()) * 4;
                if !cur.vertices.is_empty() && (grow_v > CHUNK_BYTES || grow_i > CHUNK_BYTES) {
                    self.chunks.push(Mesh { vertices: Vec::new(), indices: Vec::new() });
                }
                let ci = (self.chunks.len() - 1) as u32;
                let cur = self.chunks.last_mut().unwrap();
                let base = cur.vertices.len() as u32;
                let start = cur.indices.len() as u32;
                cur.vertices.extend_from_slice(&vb.vertices);
                cur.indices.extend(vb.indices.iter().map(|i| i + base));
                let end = cur.indices.len() as u32;
                match ranges.last_mut() {
                    Some(r) if r.chunk == ci && r.indices.end == start => r.indices.end = end,
                    _ => ranges.push(DrawRange { chunk: ci, indices: start..end }),
                }
            }
        }
        ranges
    }
}

const EXT: f32 = 4096.0;

/// Just the depth raster of one top-level tile, at `n`×`n` cells (no
/// geometry, locks or two-way route areas): for refining routes.
fn raster_tile(data: &[u8], n: usize) -> anyhow::Result<TileRaster> {
    Ok(depths_of(data)?.rasterize_with(n, false, false))
}

/// The depth-relevant geometry of one top-level tile.
fn depths_of(data: &[u8]) -> anyhow::Result<Depths> {
    let mut d = Depths::default();
    for layer in &mvt::decode_tile(data)? {
        let k = EXT / layer.extent as f32;
        for f in &layer.features {
            let parts: Vec<Vec<[f32; 2]>> =
                f.parts.iter().map(|p| p.iter().map(|q| [q[0] as f32 * k, q[1] as f32 * k]).collect()).collect();
            d.collect(&layer.name, f, &parts);
        }
    }
    Ok(d)
}

/// The same as outlines in world units, for the tile whose north-west
/// corner is at `origin`: what `rasterize_with` draws, undrawn. With
/// `water`, the chart has no depths and all that is not land is water.
fn shapes_tile(data: &[u8], origin: [f64; 2], water: bool) -> anyhow::Result<crate::mesh::Shapes> {
    let d = depths_of(data)?;
    let k = TILE / EXT as f64;
    let pt = |p: &[f32; 2]| [origin[0] + p[0] as f64 * k, origin[1] + p[1] as f64 * k];
    let rings = |r: &Vec<Vec<[f32; 2]>>| -> Vec<Vec<[f64; 2]>> { r.iter().map(|l| l.iter().map(pt).collect()).collect() };
    Ok(crate::mesh::Shapes {
        min: origin,
        max: [origin[0] + TILE, origin[1] + TILE],
        areas: d.areas.iter().map(|(c, r)| (*c, rings(r))).collect(),
        land: d.land.iter().map(rings).collect(),
        walls: d.walls.iter().map(|(r, poly)| (rings(r), *poly)).collect(),
        hazards: d.hazards.iter().map(|(c, p)| (*c, pt(p))).collect(),
        marks: d.marks.iter().map(pt).collect(),
        water,
    })
}

/// How readily the icon declutter hides a feature's icons: 0 never (buoys,
/// beacons, lights, dangers), 1 harbour and navigation facilities, 2 areas'
/// information symbols, 3 the rest (buildings, seabed, land features).
fn icon_prio(layer: &str) -> u8 {
    let class = crate::identify::class_of(layer);
    if class.starts_with("BOY") || class.starts_with("BCN") || class.starts_with("LIGHT") || class.starts_with("LIT") {
        return 0;
    }
    match class {
        "BEACONS" | "TOPMAR" | "DAYMAR" | "FOGSIG" | "UWTROC" | "WRECKS" | "OBSTRN" | "PILPNT" | "RTPBCN" | "WATTUR" => 0,
        "LNDMRK" | "SMCFAC" | "HRBFAC" | "ACHBRT" | "ACHARE" | "BERTHS" | "MORFAC" | "RDOCAL" | "PILBOP" | "CRANES" | "FERYRT"
        | "SILTNK" => 1,
        "RESARE" | "CTNARE" | "MIPARE" | "MARCUL" | "DMPGRD" | "CBLARE" | "PIPARE" | "NAVLNE" | "RECTRC" | "TSSLPT" | "PRCARE" => 2,
        _ => 3,
    }
}

/// Arc radius per nautical mile of a light's range: sectors are drawn as
/// short arcs near the light (a range-long arc would cover the chart).
const SECTOR_M_PER_NM: f64 = 23.0;

/// Charts whose lights carry sector limits (SECTR1/SECTR2, as from OSM) but
/// no ready-made `LIGHT_SECTORS` layer get one: per sector an arc in the
/// light's colour (`TYPE` sector) and a ray along each limit (`TYPE` ray),
/// so every portrayal draws them like a chart that has the layer.
fn light_sectors(layers: &mut Vec<mvt::Layer>, tile: (u32, u32, u32)) {
    if layers.iter().any(|l| l.name == "LIGHT_SECTORS") {
        return;
    }
    let (z, _, y) = tile;
    let n = (1u64 << z) as f64;
    let lat = (std::f64::consts::PI * (1.0 - 2.0 * (y as f64 + 0.5) / n)).sinh().atan();
    let mut feats: Vec<mvt::Feature> = Vec::new();
    let mut extent = 4096;
    for l in layers.iter().filter(|l| l.name == "LIGHTS" || l.name == "LIGHTS_POINT") {
        extent = l.extent;
        let m_per_unit = 40_075_016.686 * lat.cos() / n / l.extent as f64;
        let mut rays: Vec<([i32; 2], i64)> = Vec::new();
        for f in &l.features {
            let (Some(s1), Some(s2), Some(&p)) = (f.num("SECTR1"), f.num("SECTR2"), f.parts.first().and_then(|q| q.first())) else {
                continue;
            };
            let sweep = (s2 - s1).rem_euclid(360.0);
            if sweep < 0.1 {
                continue;
            }
            let r = f.num("VALNMR").unwrap_or(6.0).clamp(1.0, 30.0) * SECTOR_M_PER_NM / m_per_unit;
            // Limits are bearings from seaward: from the light, the opposite.
            let at = |deg: f64, len: f64| {
                let a = (deg + 180.0).to_radians();
                [p[0] + (a.sin() * len).round() as i32, p[1] - (a.cos() * len).round() as i32]
            };
            let steps = ((sweep / 3.0).ceil() as usize).max(8);
            let arc: Vec<[i32; 2]> = (0..=steps).map(|i| at(s1 + sweep * i as f64 / steps as f64, r)).collect();
            let mut props = std::collections::HashMap::new();
            props.insert("TYPE".to_string(), mvt::Value::Str("sector".into()));
            if let Some(c) = f.props.get("COLOUR") {
                props.insert("COLOUR".to_string(), c.clone());
            }
            if let Some(v) = f.props.get("VALNMR") {
                props.insert("VALNMR".to_string(), v.clone());
            }
            feats.push(mvt::Feature { id: 0, geom_type: GeomType::Line, parts: vec![arc], props });
            for b in [s1, s2] {
                // One ray per limit, however many sectors share it.
                let key = (b * 10.0).round() as i64;
                if rays.contains(&(p, key)) {
                    continue;
                }
                rays.push((p, key));
                let mut props = std::collections::HashMap::new();
                props.insert("TYPE".to_string(), mvt::Value::Str("ray".into()));
                feats.push(mvt::Feature { id: 0, geom_type: GeomType::Line, parts: vec![vec![p, at(b, r * 2.0)]], props });
            }
        }
    }
    if !feats.is_empty() {
        layers.push(mvt::Layer { name: "LIGHT_SECTORS".into(), extent, features: feats });
    }
}

fn process_tile(
    data: &[u8],
    xf: Xf,
    level: u8,
    portrayal: PortrayalRef,
    raster: bool,
    tile: (u32, u32, u32),
    want: Want,
) -> anyhow::Result<TileOut> {
    let (geometry, extras) = (want == Want::Geometry, want == Want::Extras);
    let mut layers = mvt::decode_tile(data)?;
    // Also with S-101: RustCPN doesn't draw the arcs its rules build, and
    // its model skips this layer, so nothing is drawn twice.
    light_sectors(&mut layers, tile);
    let mut out = TileOut::default();
    let mut depth = raster.then(Depths::default);
    let mut fill_tess = FillTessellator::new();
    let mut stroke_tess = StrokeTessellator::new();
    let icons = match portrayal {
        PortrayalRef::Mapbox(ic) => Some(ic),
        _ => None,
    };
    #[cfg(feature = "s101")]
    let mut s101_outs: HashMap<(usize, usize), Vec<crate::s101::Out>> = match portrayal {
        PortrayalRef::S101(s) => s.portray(&layers, tile).into_iter().map(|(l, f, o)| ((l, f), o)).collect(),
        _ => HashMap::new(),
    };

    for (li, layer) in layers.iter().enumerate() {
        // Normalise to 4096 units per tile whatever the layer's extent.
        let k = EXT / layer.extent as f32;
        for (fi, f) in layer.features.iter().enumerate() {
            let parts: Vec<Vec<[f32; 2]>> =
                f.parts.iter().map(|p| p.iter().map(|q| [q[0] as f32 * k, q[1] as f32 * k]).collect()).collect();
            if let Some(d) = depth.as_mut() {
                d.collect(&layer.name, f, &parts);
            }
            if let Some(name) = f.str("OBJNAM").map(str::trim).filter(|s| !s.is_empty() && extras)
                && let Some(p) = place_anchor(f.geom_type, &parts)
            {
                out.places.push(Place { name: name.to_string(), kind: search::kind_of(&layer.name), pos: xf.apply(p) });
            }
            #[cfg(not(feature = "s101"))]
            let _ = (li, fi);
            let mut draws = match portrayal {
                #[cfg(feature = "s101")]
                PortrayalRef::S101(_) => match s101_outs.remove(&(li, fi)) {
                    Some(outs) => {
                        emit_s101(icon_prio(&layer.name), outs, f.geom_type, &parts, xf, level, &mut out, &mut fill_tess, &mut stroke_tess)
                    }
                    // Sector arcs (the chart's own, or made from the
                    // lights' limits): built-in style.
                    None if layer.name == "LIGHT_SECTORS" => style::style(&layer.name, f),
                    None => continue,
                },
                _ => style::style(&layer.name, f),
            };
            // With a style and sprites available, their icons and patterns
            // replace the built-in placeholder shapes and dashes.
            let mut n_icons = 0;
            if let Some(ic) = icons {
                draws.retain(|d| !matches!(d, Draw::Symbol { .. }));
                // Red restricted areas are drawn by the pattern on the
                // separate RESARE_LINE_CUT layer.
                if layer.name == "RESARE_LINE" && f.str("RENDER_GROUP") == Some("RED") {
                    draws.retain(|d| !matches!(d, Draw::Stroke { .. }));
                }
                if f.geom_type == GeomType::Line && ic.style.has_source(Kind::LinePattern, &layer.name) {
                    let mut hits = Vec::new();
                    ic.style.hits(Kind::LinePattern, &layer.name, f, |h| {
                        if let Some(icon) = ic.sprites.icons.get(h.name) {
                            hits.push((h.order, h.zoom_range, h.size, *icon));
                        }
                    });
                    if !hits.is_empty() {
                        // Keep the plain stroke when the pattern only appears
                        // close up (e.g. ACHARE_LINE: dashed outline until
                        // z15.5, anchor pattern after), so the line still
                        // shows at normal zooms.
                        if hits.iter().any(|h| h.1[0] <= 14.0) {
                            draws.retain(|d| !matches!(d, Draw::Stroke { .. }));
                        }
                        n_icons += 1;
                    }
                    if let (true, Some(path)) = (geometry && !hits.is_empty(), geometry.then(|| line_path(&parts, false, xf)).flatten()) {
                        let opts = StrokeOptions::tolerance(0.1)
                            .with_line_width(1.0)
                            .with_line_join(LineJoin::MiterClip)
                            .with_miter_limit(2.0)
                            .with_line_cap(LineCap::Butt);
                        for (order, zr, width, icon) in hits {
                            let vb = out.pat_lines.entry(order).or_insert_with(VertexBuffers::new);
                            tess_check(
                                "stroke",
                                stroke_tess.tessellate_path(
                                    &path,
                                    &opts,
                                    &mut BuffersBuilder::new(vb, |v: StrokeVertex| GpuPatLine {
                                        pos: v.position_on_path().to_array(),
                                        normal: v.normal().to_array(),
                                        advance: v.advancement(),
                                        side: if v.side() == lyon_tessellation::Side::Positive { 0.0 } else { 1.0 },
                                        width,
                                        uv_day: icon.uv_day,
                                        uv_night: icon.uv_night,
                                        size_day: icon.size_day,
                                        size_night: icon.size_night,
                                        zoom_range: zr,
                                    }),
                                ),
                            );
                        }
                    }
                }
                if f.geom_type == GeomType::Polygon && ic.style.has_source(Kind::FillPattern, &layer.name) {
                    let mut hits = Vec::new();
                    ic.style.hits(Kind::FillPattern, &layer.name, f, |h| {
                        if let Some(icon) = ic.sprites.icons.get(h.name) {
                            hits.push((h.order, h.zoom_range, *icon));
                        }
                    });
                    if !hits.is_empty() {
                        draws.retain(|d| !matches!(d, Draw::Fill { .. }));
                        n_icons += 1;
                    }
                    if let (true, Some(path)) = (geometry && !hits.is_empty(), geometry.then(|| polygon_path(&parts, xf)).flatten()) {
                        for (order, zr, icon) in hits {
                            let vb = out.pat_fills.entry(order).or_insert_with(VertexBuffers::new);
                            tess_check(
                                "fill",
                                fill_tess.tessellate_path(
                                    &path,
                                    &FillOptions::tolerance(0.25).with_fill_rule(FillRule::EvenOdd),
                                    &mut BuffersBuilder::new(vb, |v: FillVertex| GpuPatFill {
                                        pos: v.position().to_array(),
                                        uv_day: icon.uv_day,
                                        uv_night: icon.uv_night,
                                        size_day: icon.size_day,
                                        size_night: icon.size_night,
                                        zoom_range: zr,
                                    }),
                                ),
                            );
                        }
                    }
                }
                if f.geom_type == GeomType::Point && ic.style.has_source(Kind::Icon, &layer.name) {
                    let pts: Vec<[f32; 2]> = f
                        .parts
                        .iter()
                        .filter_map(|p| p.first())
                        .map(|q| [q[0] as f32 * k, q[1] as f32 * k])
                        .filter(|p| p[0] >= 0.0 && p[0] < EXT && p[1] >= 0.0 && p[1] < EXT)
                        .collect();
                    if !pts.is_empty() {
                        ic.style.hits(Kind::Icon, &layer.name, f, |hit| {
                            let Some(icon) = ic.sprites.icons.get(hit.name) else { return };
                            for p in &pts {
                                n_icons += 1;
                                if !extras {
                                    continue;
                                }
                                out.sprites.push((
                                    hit.order,
                                    GpuSprite {
                                        pos: xf.apply(*p),
                                        uv_day: icon.uv_day,
                                        uv_night: icon.uv_night,
                                        size_day: icon.size_day,
                                        size_night: icon.size_night,
                                        scale: [hit.size[0], hit.size[2], hit.size[3]],
                                        rotate: hit.rotate,
                                        zoom_range: hit.zoom_range,
                                        map: if hit.map { 1.0 } else { 0.0 },
                                    },
                                    icon_prio(&layer.name),
                                ));
                            }
                        });
                    }
                }
            }
            if draws.is_empty() {
                out.features += (n_icons > 0) as usize;
                continue;
            }
            out.features += 1;

            for draw in draws {
                match draw {
                    Draw::Fill { .. } | Draw::Stroke { .. } if !geometry => {}
                    Draw::Symbol { .. } | Draw::Label { .. } if !extras => {}
                    Draw::Fill { prio, color } if f.geom_type == GeomType::Polygon => {
                        let path = polygon_path(&parts, xf);
                        let Some(path) = path else { continue };
                        let vb = out.fills.entry(prio).or_insert_with(VertexBuffers::new);
                        tess_check(
                            "fill",
                            fill_tess.tessellate_path(
                                &path,
                                &FillOptions::tolerance(0.25).with_fill_rule(FillRule::EvenOdd),
                                &mut BuffersBuilder::new(vb, |v: FillVertex| GpuFill { pos: v.position().to_array(), color }),
                            ),
                        );
                    }
                    Draw::Fill { .. } => {}
                    Draw::Stroke { prio, color, width, dash } => {
                        let closed = f.geom_type == GeomType::Polygon;
                        let path = line_path(&parts, closed, xf);
                        let Some(path) = path else { continue };
                        let vb = out.lines.entry(prio).or_insert_with(VertexBuffers::new);
                        let opts = StrokeOptions::tolerance(0.1)
                            .with_line_width(1.0)
                            .with_line_join(LineJoin::MiterClip)
                            .with_miter_limit(2.0)
                            .with_line_cap(LineCap::Butt);
                        tess_check(
                            "stroke",
                            stroke_tess.tessellate_path(
                                &path,
                                &opts,
                                &mut BuffersBuilder::new(vb, |v: StrokeVertex| GpuLine {
                                    pos: v.position_on_path().to_array(),
                                    normal: v.normal().to_array(),
                                    advance: v.advancement(),
                                    width,
                                    color,
                                    dash: dash as u32,
                                }),
                            ),
                        );
                    }
                    Draw::Symbol { shape, fill, stroke, size, min_zoom } => {
                        for p in point_anchors(f.geom_type, &parts) {
                            out.symbols.push(GpuSymbol { pos: xf.apply(p), size, min_zoom, shape: shape as u32, fill, stroke, _pad: 0 });
                        }
                    }
                    Draw::Label { runs, color, prio, min_zoom, offset: lo } if f.geom_type == GeomType::Line => {
                        // Along the line, where it runs straight enough.
                        let chars: usize = runs.iter().map(|r| r.text.chars().count()).sum();
                        for (p, angle) in line_anchors(&parts, chars) {
                            out.labels.push(Label {
                                pos: xf.apply(p),
                                runs: runs_clone(&runs),
                                color,
                                prio,
                                min_zoom,
                                offset: lo,
                                align: [0.5, 0.5],
                                level,
                                angle,
                            });
                        }
                    }
                    Draw::Label { runs, color, prio, min_zoom, offset: lo } => {
                        for p in point_anchors(f.geom_type, &parts) {
                            out.labels.push(Label {
                                pos: xf.apply(p),
                                runs: runs_clone(&runs),
                                color,
                                prio,
                                min_zoom,
                                offset: lo,
                                align: if lo == [0.0, 0.0] { [0.5, 0.5] } else { [0.0, 0.5] },
                                level,
                                angle: 0.0,
                            });
                        }
                    }
                }
            }
        }
    }
    if let Some(d) = depth {
        out.gates = d
            .gates
            .iter()
            .map(|&p| {
                let w = xf.apply(p);
                [w[0] as f64, w[1] as f64]
            })
            .collect();
        out.twrtpt = d
            .twrtpt
            .iter()
            .map(|(id, pieces)| {
                let w = pieces
                    .iter()
                    .map(|l| {
                        l.iter()
                            .map(|q| {
                                let p = xf.apply([q[0] as f32, q[1] as f32]);
                                [p[0] as f64, p[1] as f64]
                            })
                            .collect()
                    })
                    .collect();
                (*id, w)
            })
            .collect();
        // The depth raster itself is made when a route needs the tile
        // (`DepthGrid::lazy`).
        out.has_depth = !d.areas.is_empty();
    }
    Ok(out)
}

/// Shapes lyon could not tessellate (each is left out of the chart).
static TESS_FAILED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Counts a failed tessellation (`what`: fill or stroke) and, with
/// `RUSTCPN_DEBUG_TESS=1`, says so: a polygon or line that fails is not drawn.
fn tess_check(what: &str, r: lyon_tessellation::TessellationResult) {
    if let Err(e) = r {
        let n = TESS_FAILED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if crate::debug::debug().tess {
            eprintln!("{what} tessellation failed ({n} so far): {e:?}");
        }
    }
}

/// Adds an S-101 feature's sprites, patterns and labels to `out`, and returns
/// its fills and strokes for the shared drawing code.
#[cfg(feature = "s101")]
#[allow(clippy::too_many_arguments)]
fn emit_s101(
    prio: u8,
    outs: Vec<crate::s101::Out>,
    gt: GeomType,
    parts: &[Vec<[f32; 2]>],
    xf: Xf,
    level: u8,
    out: &mut TileOut,
    fill_tess: &mut FillTessellator,
    stroke_tess: &mut StrokeTessellator,
) -> Vec<Draw> {
    use crate::s101::Out;
    let anchors = || -> Vec<[f32; 2]> {
        if gt == GeomType::Point { point_anchors(gt, parts) } else { place_anchor(gt, parts).into_iter().collect() }
    };
    let mut draws = Vec::new();
    for o in outs {
        match o {
            Out::Fill { prio, color } => draws.push(Draw::Fill { prio, color }),
            Out::Stroke { prio, color, width, dash } => draws.push(Draw::Stroke { prio, color, width, dash }),
            Out::Sprite { order, icon, rotate, map, scale, min_zoom } => {
                for p in anchors() {
                    out.sprites.push((
                        order,
                        GpuSprite {
                            pos: xf.apply(p),
                            uv_day: icon.uv_day,
                            uv_night: icon.uv_night,
                            size_day: icon.size_day,
                            size_night: icon.size_night,
                            scale: [scale; 3],
                            rotate,
                            zoom_range: [min_zoom, 30.0],
                            map: if map { 1.0 } else { 0.0 },
                        },
                        prio,
                    ));
                }
            }
            Out::Label { runs, color, prio, min_zoom, offset, align } => {
                for p in anchors() {
                    out.labels.push(Label {
                        pos: xf.apply(p),
                        runs: runs_clone(&runs),
                        color,
                        prio,
                        min_zoom,
                        offset,
                        align,
                        level,
                        angle: 0.0,
                    });
                }
            }
            Out::PatFill { order, icon, min_zoom } if gt == GeomType::Polygon => {
                let Some(path) = polygon_path(parts, xf) else { continue };
                let vb = out.pat_fills.entry(order).or_insert_with(VertexBuffers::new);
                tess_check(
                    "fill",
                    fill_tess.tessellate_path(
                        &path,
                        &FillOptions::tolerance(0.25).with_fill_rule(FillRule::EvenOdd),
                        &mut BuffersBuilder::new(vb, |v: FillVertex| GpuPatFill {
                            pos: v.position().to_array(),
                            uv_day: icon.uv_day,
                            uv_night: icon.uv_night,
                            size_day: icon.size_day,
                            size_night: icon.size_night,
                            zoom_range: [min_zoom, 30.0],
                        }),
                    ),
                );
            }
            Out::PatFill { .. } => {}
            Out::PatLine { order, icon, width, min_zoom } => {
                let Some(path) = line_path(parts, gt == GeomType::Polygon, xf) else { continue };
                let opts = StrokeOptions::tolerance(0.1)
                    .with_line_width(1.0)
                    .with_line_join(LineJoin::MiterClip)
                    .with_miter_limit(2.0)
                    .with_line_cap(LineCap::Butt);
                let vb = out.pat_lines.entry(order).or_insert_with(VertexBuffers::new);
                tess_check(
                    "stroke",
                    stroke_tess.tessellate_path(
                        &path,
                        &opts,
                        &mut BuffersBuilder::new(vb, |v: StrokeVertex| GpuPatLine {
                            pos: v.position_on_path().to_array(),
                            normal: v.normal().to_array(),
                            advance: v.advancement(),
                            side: if v.side() == lyon_tessellation::Side::Positive { 0.0 } else { 1.0 },
                            width: [width; 4],
                            uv_day: icon.uv_day,
                            uv_night: icon.uv_night,
                            size_day: icon.size_day,
                            size_night: icon.size_night,
                            zoom_range: [min_zoom, 30.0],
                        }),
                    ),
                );
            }
        }
    }
    if draws.is_empty() {
        out.features += 1;
    }
    draws
}

/// Depth-relevant geometry of one tile, in tile units.
#[derive(Default)]
struct Depths {
    /// (depth code, rings) of DEPARE areas.
    areas: Vec<(u8, Vec<Vec<[f32; 2]>>)>,
    land: Vec<Vec<Vec<[f32; 2]>>>,
    /// Shoreline constructions (piers, breakwaters): (parts, is polygon).
    walls: Vec<(Vec<Vec<[f32; 2]>>, bool)>,
    /// Point hazards with their depth code (0 = unknown / dries).
    hazards: Vec<(u8, [f32; 2])>,
    /// Buoys, piles and mooring posts: put where boats pass, so no
    /// obstacle on the planning grid (a cell is as wide as many a pair of
    /// them stands apart); the finished route is moved off them instead
    /// (`route::keep_off`), and they are in the way where a narrow passage
    /// is looked at closely.
    marks: Vec<[f32; 2]>,
    /// Beacons (also among `hazards`): kept off in the same way.
    beacons: Vec<[f32; 2]>,
    /// Fairway areas and recommended tracks / navigation lines.
    fairways: Vec<Vec<Vec<[f32; 2]>>>,
    tracks: Vec<Vec<Vec<[f32; 2]>>>,
    /// Lock gates (`GATCON`, `CATGAT` 4): every vertex.
    gates: Vec<[f32; 2]>,
    /// Two-way route part outlines (feature id, pieces clipped to the tile).
    twrtpt: Vec<(u64, Vec<Vec<[f64; 2]>>)>,
}

impl Depths {
    fn collect(&mut self, layer: &str, f: &mvt::Feature, parts: &[Vec<[f32; 2]>]) {
        let gt = f.geom_type;
        match layer {
            "DEPARE" if gt == GeomType::Polygon => {
                let code = route::depth_code(f.num("DRVAL1").unwrap_or(-1.0));
                self.areas.push((code, parts.to_vec()));
            }
            "LNDARE_POLYGON" if gt == GeomType::Polygon => self.land.push(parts.to_vec()),
            "GATCON" if f.num("CATGAT") == Some(4.0) => self.gates.extend(parts.iter().flatten().copied()),
            "FAIRWY" if gt == GeomType::Polygon => self.fairways.push(parts.to_vec()),
            // Two-way route parts come as their outline only: filled later,
            // across tiles, once the outline is joined up.
            "TWRTPT_LINE" if gt == GeomType::Line => {
                let pieces = parts
                    .iter()
                    .flat_map(|p| {
                        let l: Vec<[f64; 2]> = p.iter().map(|q| [q[0] as f64, q[1] as f64]).collect();
                        route::clip_polyline(&l, EXT as f64)
                    })
                    .collect();
                self.twrtpt.push((f.id, pieces));
            }
            "RECTRC" | "NAVLNE" | "RCRTCL" | "DWRTCL" if gt == GeomType::Line => self.tracks.push(parts.to_vec()),
            "SLCONS" if gt != GeomType::Point => self.walls.push((parts.to_vec(), gt == GeomType::Polygon)),
            // A route does not run over a buoy, a pile or a mooring post,
            // wherever it floats or stands.
            "BOYS" | "PILPNT" | "MORFAC" if gt == GeomType::Point => self.marks.extend(parts.iter().filter_map(|p| p.first().copied())),
            // Fixed structures (lighthouses and beacons, often standing in
            // the water off a point) block their cell like islets do.
            "UWTROC" | "OBSTRN" | "WRECKS" | "LNDARE_POINT" | "SLCONS" | "LIGHTHOUSES" | "BEACONS" if gt == GeomType::Point => {
                if layer == "BEACONS" {
                    self.beacons.extend(parts.iter().filter_map(|p| p.first().copied()));
                }
                let code = if matches!(layer, "LNDARE_POINT" | "SLCONS" | "LIGHTHOUSES" | "BEACONS") {
                    0
                } else {
                    route::depth_code(f.num("VALSOU").unwrap_or(-1.0))
                };
                for p in parts {
                    if let Some(&q) = p.first() {
                        self.hazards.push((code, q));
                    }
                }
            }
            _ => {}
        }
    }

    /// The tile's depth raster at `n`×`n` cells, for the planner's grid.
    #[cfg(test)]
    fn rasterize(&self, n: usize) -> TileRaster {
        self.rasterize_with(n, false, true)
    }

    /// With `water`, cells outside land start as water of unknown depth
    /// (deep enough for any draught) instead of no water. With `mark`, the
    /// cells that hold deeper water than they show are marked as candidates
    /// for narrow passages (`DepthGrid::candidate`); the cells themselves
    /// come out the same.
    fn rasterize_with(&self, n: usize, water: bool, mark: bool) -> TileRaster {
        let mut r = TileRaster::with_cells(n);
        if water {
            r.cells.fill(route::depth_code(f64::MAX));
        }
        for (code, rings) in &self.areas {
            r.fill(rings, |c| *c = (*c).max(*code));
        }
        // Waterway flag; land and hazards below clear it again.
        for rings in &self.fairways {
            r.fill(rings, |c| *c |= route::FAIRWAY);
        }
        for parts in &self.tracks {
            for p in parts {
                // About ±40 m either side of the line.
                let k = r.scale();
                r.stroke_wide(p, 2 * k, |c| *c |= route::TRACK);
            }
        }
        for rings in &self.land {
            r.fill(rings, |c| *c = 0);
        }
        for (parts, poly) in &self.walls {
            if *poly {
                r.fill(parts, |c| *c = 0);
            }
        }
        // The deepest water anywhere inside each cell, as far as cheaply
        // known: what its centre showed before thin structures were drawn
        // over it…
        let mut inside = mark.then(|| {
            let mut m = TileRaster::with_cells(n);
            for (o, c) in m.cells.iter_mut().zip(r.cells.iter()) {
                *o = c & route::DEPTH;
            }
            m
        });
        for (parts, poly) in &self.walls {
            for p in parts {
                r.stroke(p, *poly, |c| *c = 0);
            }
        }
        let hazard = |c: &mut u8, code: u8| {
            let d = (*c & route::DEPTH).min(code);
            *c = if d == 0 { 0 } else { d | (*c & route::WATERWAY) };
        };
        for (code, p) in &self.hazards {
            r.point(*p, |c| hazard(c, *code));
        }
        // Buoys and posts only on a finer raster than the planning grid,
        // and no wider than a cell of it: they stand at the edge of the
        // water they mark.
        for p in self.marks.iter().filter(|_| !mark) {
            r.point(*p, |c| hazard(c, 0));
        }
        if let Some(m) = &mut inside {
            // …or a depth area whose edge passes through it (the coast of a
            // chart with no depths, where all else is water).
            for (code, rings) in &self.areas {
                for ring in rings {
                    m.trace(ring, true, |c| *c = (*c).max(*code));
                }
            }
            if water {
                let deep = route::depth_code(f64::MAX);
                for ring in self.land.iter().flatten() {
                    m.trace(ring, true, |c| *c = deep);
                }
            }
            // Not where a rock, wreck or beacon stands.
            for (_, p) in &self.hazards {
                m.point(*p, |c| *c = 0);
            }
            for i in 0..n * n {
                if m.cells[i] > r.cells[i] & route::DEPTH {
                    r.mark(i);
                }
            }
            r.marks = self.marks.iter().chain(&self.beacons).map(|p| [p[0] / EXT, p[1] / EXT]).collect();
        }
        r
    }
}

/// Where a named feature is: the point itself, or the mean of a line's or
/// outer ring's vertices that lie in this tile.
fn place_anchor(gt: GeomType, parts: &[Vec<[f32; 2]>]) -> Option<[f32; 2]> {
    let inside = |p: &&[f32; 2]| p[0] >= 0.0 && p[0] < EXT && p[1] >= 0.0 && p[1] < EXT;
    match gt {
        GeomType::Point => parts.iter().filter_map(|p| p.first()).find(inside).copied(),
        GeomType::Line | GeomType::Polygon => {
            let pts: Vec<&[f32; 2]> = parts.first()?.iter().filter(inside).collect();
            if pts.is_empty() {
                return None;
            }
            let n = pts.len() as f32;
            Some([pts.iter().map(|p| p[0]).sum::<f32>() / n, pts.iter().map(|p| p[1]).sum::<f32>() / n])
        }
        GeomType::Unknown => None,
    }
}

fn runs_clone(r: &[TextRun]) -> Vec<TextRun> {
    r.iter().map(|t| TextRun { text: t.text.clone(), size: t.size, dy: t.dy }).collect()
}

/// Where to write a label of `chars` characters along a line, in tile
/// units: one place per ~4000 units of line (about a tile at its own zoom),
/// where the line runs straight over the text's length, with the angle that
/// keeps the text upright. Places outside the tile square are left to the
/// neighbouring tile.
fn line_anchors(parts: &[Vec<[f32; 2]>], chars: usize) -> Vec<([f32; 2], f32)> {
    // Half the text's length, in tile units at the zoom labels appear
    // (about 6 logical px per character at 16 units per px), plus margin.
    let half = (chars as f32 * 6.0 * 16.0 * 0.5 + 40.0).clamp(80.0, 600.0);
    let mut out = Vec::new();
    for line in parts {
        if line.len() < 2 {
            continue;
        }
        let mut cum = vec![0.0f32];
        for w in line.windows(2) {
            let d = ((w[1][0] - w[0][0]).powi(2) + (w[1][1] - w[0][1]).powi(2)).sqrt();
            cum.push(cum.last().unwrap() + d);
        }
        let total = *cum.last().unwrap();
        if total < half * 2.5 {
            continue;
        }
        let at = |s: f32| -> [f32; 2] {
            let s = s.clamp(0.0, total);
            let i = cum.partition_point(|&c| c <= s).clamp(1, line.len() - 1);
            let (a, b) = (line[i - 1], line[i]);
            let seg = cum[i] - cum[i - 1];
            let t = if seg > 0.0 { (s - cum[i - 1]) / seg } else { 0.0 };
            [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
        };
        let n = (total / 4000.0).ceil().max(1.0) as usize;
        for k in 0..n {
            let mid = (k as f32 + 0.5) * total / n as f32;
            // The centre first, then a little either way.
            for shift in [0.0, 1.0, -1.0, 2.0, -2.0] {
                let s = mid + shift * half;
                if s - half < 0.0 || s + half > total {
                    continue;
                }
                let (p0, p, p1) = (at(s - half), at(s), at(s + half));
                if !(p[0] >= 0.0 && p[0] < EXT && p[1] >= 0.0 && p[1] < EXT) {
                    continue;
                }
                let chord = ((p1[0] - p0[0]).powi(2) + (p1[1] - p0[1]).powi(2)).sqrt();
                if chord < 0.95 * 2.0 * half {
                    continue;
                }
                let mut a = (p1[1] - p0[1]).atan2(p1[0] - p0[0]);
                if a > std::f32::consts::FRAC_PI_2 {
                    a -= std::f32::consts::PI;
                } else if a < -std::f32::consts::FRAC_PI_2 {
                    a += std::f32::consts::PI;
                }
                out.push((p, a));
                break;
            }
        }
    }
    out
}

/// Anchor points for symbols/labels. Points outside the tile square belong to
/// the neighbouring tile's buffer and are dropped to avoid duplicates.
fn point_anchors(gt: GeomType, parts: &[Vec<[f32; 2]>]) -> Vec<[f32; 2]> {
    match gt {
        GeomType::Point => {
            parts.iter().filter_map(|p| p.first().copied()).filter(|p| p[0] >= 0.0 && p[0] < EXT && p[1] >= 0.0 && p[1] < EXT).collect()
        }
        _ => Vec::new(),
    }
}

/// Sutherland–Hodgman clip of one ring to the tile square, so overlapping
/// tile buffers don't double-draw.
fn clip_ring(ring: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut pts = ring.to_vec();
    // (axis, bound, keep_if_less)
    for (axis, bound, less) in [(0, 0.0, false), (0, EXT, true), (1, 0.0, false), (1, EXT, true)] {
        if pts.is_empty() {
            break;
        }
        let inside = |p: &[f32; 2]| if less { p[axis] <= bound } else { p[axis] >= bound };
        let mut out = Vec::with_capacity(pts.len() + 4);
        for i in 0..pts.len() {
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            let (ia, ib) = (inside(&a), inside(&b));
            if ia {
                out.push(a);
            }
            if ia != ib {
                let t = (bound - a[axis]) / (b[axis] - a[axis]);
                out.push([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
            }
        }
        pts = out;
    }
    pts
}

fn polygon_path(parts: &[Vec<[f32; 2]>], xf: Xf) -> Option<LyonPath> {
    let mut b = LyonPath::builder();
    let mut any = false;
    for ring in parts {
        let ring = clip_ring(ring);
        if ring.len() < 3 {
            continue;
        }
        let w = xf.apply(ring[0]);
        b.begin(point(w[0], w[1]));
        for p in &ring[1..] {
            let w = xf.apply(*p);
            b.line_to(point(w[0], w[1]));
        }
        b.end(true);
        any = true;
    }
    any.then(|| b.build())
}

/// Liang–Barsky clip of a segment to the tile square.
fn clip_segment(a: [f32; 2], b: [f32; 2]) -> Option<([f32; 2], [f32; 2])> {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    for (p, q) in [(-dx, a[0]), (dx, EXT - a[0]), (-dy, a[1]), (dy, EXT - a[1])] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
        }
    }
    (t0 <= t1).then(|| ([a[0] + t0 * dx, a[1] + t0 * dy], [a[0] + t1 * dx, a[1] + t1 * dy]))
}

fn line_path(parts: &[Vec<[f32; 2]>], closed: bool, xf: Xf) -> Option<LyonPath> {
    let mut b = LyonPath::builder();
    let mut any = false;
    for part in parts {
        if part.len() < 2 {
            continue;
        }
        let mut pts = part.clone();
        if closed {
            pts.push(part[0]);
        }
        // Split into runs of segments that lie (partly) inside the tile.
        let mut open = false;
        let mut last = [f32::NAN; 2];
        for w in pts.windows(2) {
            match clip_segment(w[0], w[1]) {
                Some((a, c)) => {
                    if !open || a != last {
                        if open {
                            b.end(false);
                        }
                        let w = xf.apply(a);
                        b.begin(point(w[0], w[1]));
                        open = true;
                    }
                    let w = xf.apply(c);
                    b.line_to(point(w[0], w[1]));
                    last = c;
                    any = true;
                }
                None => {
                    if open {
                        b.end(false);
                        open = false;
                    }
                }
            }
        }
        if open {
            b.end(false);
        }
    }
    any.then(|| b.build())
}

#[cfg(test)]
mod depth_tests {
    #[test]
    fn sectors_from_light_limits() {
        // A red sector 90°–180° (bearings from seaward) at the tile centre.
        let mut props = std::collections::HashMap::new();
        props.insert("SECTR1".to_string(), mvt::Value::Num(90.0));
        props.insert("SECTR2".to_string(), mvt::Value::Num(180.0));
        props.insert("COLOUR".to_string(), mvt::Value::Str("[3]".into()));
        props.insert("VALNMR".to_string(), mvt::Value::Num(10.0));
        let light = mvt::Feature { id: 1, geom_type: GeomType::Point, parts: vec![vec![[2048, 2048]]], props };
        let mut layers = vec![mvt::Layer { name: "LIGHTS".into(), extent: 4096, features: vec![light] }];
        light_sectors(&mut layers, (14, 9050, 4750));
        let ls = layers.iter().find(|l| l.name == "LIGHT_SECTORS").expect("sector layer");
        let arcs: Vec<_> = ls.features.iter().filter(|f| f.str("TYPE") == Some("sector")).collect();
        assert_eq!(arcs.len(), 1);
        assert_eq!(arcs[0].list_first("COLOUR"), Some(3));
        assert_eq!(ls.features.iter().filter(|f| f.str("TYPE") == Some("ray")).count(), 2);
        // Seen from the light the sector runs from west (270°) to north (0°):
        // starts left of the light, ends above it (y down).
        let arc = &arcs[0].parts[0];
        let (a, b) = (arc[0], *arc.last().unwrap());
        assert!(a[0] < 2048 && (a[1] - 2048).abs() < 3, "{a:?}");
        assert!(b[1] < 2048 && (b[0] - 2048).abs() < 3, "{b:?}");
        // 10 nm × 23 m = 230 m; a z14 tile here is about 1245 m.
        let r = ((a[0] - 2048) as f64).abs() * 1245.0 / 4096.0;
        assert!((r - 230.0).abs() < 20.0, "{r}");
        // A chart with its own layer is left alone.
        let before = layers.len();
        light_sectors(&mut layers, (14, 9050, 4750));
        assert_eq!(layers.len(), before);
    }

    use super::*;

    fn collect(d: &mut Depths, layer: &str, geom_type: GeomType, parts: &[Vec<[f32; 2]>]) {
        let f = mvt::Feature {
            id: 0,
            geom_type,
            parts: Vec::new(),
            props: [("DRVAL1".to_string(), mvt::Value::Num(10.0))].into_iter().collect(),
        };
        d.collect(layer, &f, parts);
    }

    #[test]
    fn buoys_and_posts_are_kept_for_the_planner() {
        // Deep water all over, with a buoy, a pile, a mooring post, a
        // beacon and a rock in it.
        let mut d = Depths::default();
        let sea = vec![vec![[0.0, 0.0], [EXT, 0.0], [EXT, EXT], [0.0, EXT]]];
        collect(&mut d, "DEPARE", GeomType::Polygon, &sea);
        let cell = EXT / route::CELLS as f32;
        let at = |x: usize, y: usize| [(x as f32 + 0.3) * cell, (y as f32 + 0.6) * cell];
        let all = [("BOYS", (10, 10)), ("PILPNT", (20, 10)), ("MORFAC", (30, 10)), ("BEACONS", (40, 10)), ("UWTROC", (45, 10))];
        for (layer, (x, y)) in all {
            collect(&mut d, layer, GeomType::Point, &[vec![at(x, y)]]);
        }
        // Only points count.
        collect(&mut d, "BOYS", GeomType::Line, &[vec![at(50, 10), at(60, 10)]]);

        // The planning grid: beacon and rock block their cell as before;
        // buoy, pile and post do not (two of them a cell or two apart
        // would shut the way between them), but all four marks are handed
        // on, for the route to be kept off them.
        let n = route::CELLS;
        let r = d.rasterize(n);
        for (layer, (x, y)) in all {
            let open = r.cells[y * n + x] & route::DEPTH != 0;
            assert_eq!(open, matches!(layer, "BOYS" | "PILPNT" | "MORFAC"), "{layer}");
        }
        let mut marks: Vec<[i32; 2]> = r.marks.iter().map(|p| [(p[0] * EXT / cell) as i32, (p[1] * EXT / cell) as i32]).collect();
        marks.sort();
        assert_eq!(marks, [[10, 10], [20, 10], [30, 10], [40, 10]]);

        // The finer raster (for measuring a crossing more closely): just
        // the cell each of the five is in.
        let k = 4;
        let f = d.rasterize_with(n * k, false, false);
        assert_eq!(f.cells.iter().filter(|c| **c & route::DEPTH == 0).count(), all.len());
    }
}
