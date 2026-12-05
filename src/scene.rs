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
use lyon::math::point;
use lyon::path::Path as LyonPath;
use lyon::tessellation::{
    BuffersBuilder, FillOptions, FillRule, FillTessellator, FillVertex, LineCap, LineJoin,
    StrokeOptions, StrokeTessellator, StrokeVertex, VertexBuffers,
};
use rayon::prelude::*;

use crate::mbstyle::{IconStyle, Kind};
use crate::route::{self, DepthGrid, TileRaster};
use crate::search::{self, Place};
use crate::mvt::{self, GeomType};
use crate::sprites::SpriteIndex;
use crate::tiles::{self, TileData};
use crate::style::{self, Draw, TextRun};

/// World units: one unit = one tile-pixel at the *highest* zoom level loaded
/// (4096 per tile), measured from the north-west corner of the loaded data.
/// Keeping the origin local keeps f32 precise when zoomed far in.
pub const TILE: f64 = 4096.0;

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
    /// (style layer order, instance)
    sprites: Vec<(u16, GpuSprite)>,
    labels: Vec<Label>,
    features: usize,
    places: Vec<Place>,
    raster: Option<TileRaster>,
    /// The tile has depth areas.
    has_depth: bool,
    /// The routing geometry of a tile without depth areas, kept so the tile
    /// can be rasterised again if the whole chart turns out to have none.
    no_depth: Option<Depths>,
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

/// The chart's tiles, kept so blocks' geometry can be built when they come
/// into view (MBTiles tiles stay compressed in memory).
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
            off: [
                (((t.x << d) - self.origin.0) as f64 * TILE) as f32,
                (((t.y << d) - self.origin.1) as f64 * TILE) as f32,
            ],
            k: (1u32 << d) as f32,
        }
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
/// routing grid. Fills and lines are left out: `TileSource::build_block`
/// makes them per block as the view needs them.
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
                data: std::mem::replace(d, TileData::Blob(Vec::new())),
            })
        })
        .collect();
    let mut source = TileSource { refs, zmax, origin: (ox, oy), blocks: Vec::new(), top: HashMap::new() };

    let outs: Vec<(usize, TileOut)> = source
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
        .collect();

    // A chart with no depth areas at all (OpenStreetMap data): route over
    // everything that isn't land, as water of unknown depth.
    let mut outs = outs;
    let assumed_depth = !outs.iter().any(|(_, o)| o.has_depth);
    for (_, o) in outs.iter_mut() {
        if let Some(d) = o.no_depth.take().filter(|_| assumed_depth) {
            o.raster = Some(d.rasterize_with(route::CELLS, true, true));
        }
    }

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
        .map(|(z, tiles)| Level {
            zoom: *z,
            tiles: tiles.iter().map(|(x, y, _)| (*x, *y)).collect(),
            blocks: Vec::new(),
        })
        .collect();
    source.blocks = vec![Vec::new(); levels.len()];
    let mut symbols = Vec::new();
    let mut sprites = Vec::new();
    let mut tile_rects = Vec::new();
    let mut labels = Vec::new();
    let mut feature_count = 0;
    let mut places = Vec::new();
    let mut rasters = Vec::new();
    let mut gates: Vec<[f64; 2]> = Vec::new();
    let mut twrtpt: BTreeMap<u64, Vec<Vec<[f64; 2]>>> = BTreeMap::new();
    let mut outs: Vec<Option<TileOut>> = outs.into_iter().map(|(_, o)| Some(o)).collect();

    for ((li, _, _), members) in block_map {
        let d = zmax - levels[li].zoom;
        let mut bbox = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        let sym_start = symbols.len() as u32;
        let mut block_sprites: Vec<(u16, GpuSprite)> = Vec::new();
        let rect_start = tile_rects.len() as u32;
        let mut tiles = Vec::new();
        for &ri in &members {
            let t = &source.refs[ri];
            let mut o = outs[out_of[&ri]].take().unwrap();
            if let Some(r) = o.raster.take() {
                rasters.push((((t.x - ox) as usize, (t.y - oy) as usize), r));
            }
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

    // Depth grid, with lock chambers opened up between lock gates.
    let mut depth = DepthGrid::new((mx - ox) as usize, (my - oy) as usize, rasters);
    depth.assumed_depth = assumed_depth;
    {
        let proj = Proj { zoom: zmax, origin: (ox, oy) };
        let metres_per_unit = move |w: [f64; 2]| {
            let (_, lat) = proj.to_lonlat(w);
            40_075_016.686 * lat.to_radians().cos() / (1u64 << zmax) as f64 / TILE
        };
        let names: Vec<(String, [f64; 2])> =
            places.iter().map(|p| (p.name.clone(), [p.pos[0] as f64, p.pos[1] as f64])).collect();
        depth.add_locks(&gates, &names, metres_per_unit);
    }
    // Two-way route parts: fill each area whose outline closes.
    let filled = twrtpt.values().filter(|outline| depth.mark_area(outline, route::TRACK)).count();
    if !twrtpt.is_empty() {
        eprintln!("two-way route parts: {filled} of {} areas closed and filled", twrtpt.len());
    }
    // The route planner rasterises a few top-level tiles finer on demand…
    let tile_count = source.refs.len();
    source.top = source
        .refs
        .iter()
        .enumerate()
        .filter(|(_, t)| t.z == zmax)
        .map(|(i, t)| (((t.x - ox) as i64, (t.y - oy) as i64), i))
        .collect();
    let source = std::sync::Arc::new(source);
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
        tile_rects,
        labels,
        zoom: zmax,
        origin: (ox, oy),
        bounds: (
            [0.0, 0.0],
            [((mx - ox) as f64 * TILE) as f32, ((my - oy) as f64 * TILE) as f32],
        ),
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

fn process_tile(
    data: &[u8],
    xf: Xf,
    level: u8,
    portrayal: PortrayalRef,
    raster: bool,
    #[cfg_attr(not(feature = "s101"), allow(unused_variables))] tile: (u32, u32, u32),
    want: Want,
) -> anyhow::Result<TileOut> {
    let (geometry, extras) = (want == Want::Geometry, want == Want::Extras);
    let layers = mvt::decode_tile(data)?;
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
            let parts: Vec<Vec<[f32; 2]>> = f
                .parts
                .iter()
                .map(|p| p.iter().map(|q| [q[0] as f32 * k, q[1] as f32 * k]).collect())
                .collect();
            if let Some(d) = depth.as_mut() {
                d.collect(&layer.name, f, &parts);
            }
            if let Some(name) = f.str("OBJNAM").map(str::trim).filter(|s| !s.is_empty() && extras) {
                if let Some(p) = place_anchor(f.geom_type, &parts) {
                    out.places.push(Place { name: name.to_string(), kind: search::kind_of(&layer.name), pos: xf.apply(p) });
                }
            }
            #[cfg(not(feature = "s101"))]
            let _ = (li, fi);
            let mut draws = match portrayal {
                #[cfg(feature = "s101")]
                PortrayalRef::S101(_) => {
                    let Some(outs) = s101_outs.remove(&(li, fi)) else { continue };
                    emit_s101(outs, f.geom_type, &parts, xf, level, &mut out, &mut fill_tess, &mut stroke_tess)
                }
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
                            let _ = stroke_tess.tessellate_path(
                                &path,
                                &opts,
                                &mut BuffersBuilder::new(vb, |v: StrokeVertex| GpuPatLine {
                                    pos: v.position_on_path().to_array(),
                                    normal: v.normal().to_array(),
                                    advance: v.advancement(),
                                    side: if v.side() == lyon::tessellation::Side::Positive { 0.0 } else { 1.0 },
                                    width,
                                    uv_day: icon.uv_day,
                                    uv_night: icon.uv_night,
                                    size_day: icon.size_day,
                                    size_night: icon.size_night,
                                    zoom_range: zr,
                                }),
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
                            let _ = fill_tess.tessellate_path(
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
                                    },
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
                        let _ = fill_tess.tessellate_path(
                            &path,
                            &FillOptions::tolerance(0.25).with_fill_rule(FillRule::EvenOdd),
                            &mut BuffersBuilder::new(vb, |v: FillVertex| GpuFill {
                                pos: v.position().to_array(),
                                color,
                            }),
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
                        let _ = stroke_tess.tessellate_path(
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
                        );
                    }
                    Draw::Symbol { shape, fill, stroke, size, min_zoom } => {
                        for p in point_anchors(f.geom_type, &parts) {
                            out.symbols.push(GpuSymbol {
                                pos: xf.apply(p),
                                size,
                                min_zoom,
                                shape: shape as u32,
                                fill,
                                stroke,
                                _pad: 0,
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
                            });
                        }
                    }
                }
            }
        }
    }
    if let Some(d) = depth {
        out.gates = d.gates.iter().map(|&p| {
            let w = xf.apply(p);
            [w[0] as f64, w[1] as f64]
        }).collect();
        out.twrtpt = d
            .twrtpt
            .iter()
            .map(|(id, pieces)| {
                let w = pieces
                    .iter()
                    .map(|l| l.iter().map(|q| {
                        let p = xf.apply([q[0] as f32, q[1] as f32]);
                        [p[0] as f64, p[1] as f64]
                    }).collect())
                    .collect();
                (*id, w)
            })
            .collect();
        out.raster = Some(d.rasterize(route::CELLS));
        out.has_depth = !d.areas.is_empty();
        if !out.has_depth {
            out.no_depth = Some(d);
        }
    }
    Ok(out)
}

/// Adds an S-101 feature's sprites, patterns and labels to `out`, and returns
/// its fills and strokes for the shared drawing code.
#[cfg(feature = "s101")]
#[allow(clippy::too_many_arguments)]
fn emit_s101(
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
            Out::Sprite { order, icon, rotate, scale, min_zoom } => {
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
                        },
                    ));
                }
            }
            Out::Label { runs, color, prio, min_zoom, offset, align } => {
                for p in anchors() {
                    out.labels.push(Label { pos: xf.apply(p), runs: runs_clone(&runs), color, prio, min_zoom, offset, align, level });
                }
            }
            Out::PatFill { order, icon, min_zoom } if gt == GeomType::Polygon => {
                let Some(path) = polygon_path(parts, xf) else { continue };
                let vb = out.pat_fills.entry(order).or_insert_with(VertexBuffers::new);
                let _ = fill_tess.tessellate_path(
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
                let _ = stroke_tess.tessellate_path(
                    &path,
                    &opts,
                    &mut BuffersBuilder::new(vb, |v: StrokeVertex| GpuPatLine {
                        pos: v.position_on_path().to_array(),
                        normal: v.normal().to_array(),
                        advance: v.advancement(),
                        side: if v.side() == lyon::tessellation::Side::Positive { 0.0 } else { 1.0 },
                        width: [width; 4],
                        uv_day: icon.uv_day,
                        uv_night: icon.uv_night,
                        size_day: icon.size_day,
                        size_night: icon.size_night,
                        zoom_range: [min_zoom, 30.0],
                    }),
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
            "RECTRC" | "NAVLNE" | "RCRTCL" | "DWRTCL" if gt == GeomType::Line => {
                self.tracks.push(parts.to_vec())
            }
            "SLCONS" if gt != GeomType::Point => self.walls.push((parts.to_vec(), gt == GeomType::Polygon)),
            // A route does not run over a buoy, a pile or a mooring post,
            // wherever it floats or stands.
            "BOYS" | "PILPNT" | "MORFAC" if gt == GeomType::Point => {
                self.marks.extend(parts.iter().filter_map(|p| p.first().copied()))
            }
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
    r.iter()
        .map(|t| TextRun { text: t.text.clone(), size: t.size, dy: t.dy })
        .collect()
}

/// Anchor points for symbols/labels. Points outside the tile square belong to
/// the neighbouring tile's buffer and are dropped to avoid duplicates.
fn point_anchors(gt: GeomType, parts: &[Vec<[f32; 2]>]) -> Vec<[f32; 2]> {
    match gt {
        GeomType::Point => parts
            .iter()
            .filter_map(|p| p.first().copied())
            .filter(|p| p[0] >= 0.0 && p[0] < EXT && p[1] >= 0.0 && p[1] < EXT)
            .collect(),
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
    (t0 <= t1).then(|| {
        (
            [a[0] + t0 * dx, a[1] + t0 * dy],
            [a[0] + t1 * dx, a[1] + t1 * dy],
        )
    })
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
