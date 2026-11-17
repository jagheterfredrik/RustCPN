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

pub struct Label {
    pub pos: [f32; 2],
    pub runs: Vec<TextRun>,
    pub color: u32,
    pub prio: u16,
    pub min_zoom: f32,
    pub offset: [f32; 2],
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
    /// Geometry chunks (GPUs cap single buffer size; wgpu's default is
    /// 256 MB). Blocks reference ranges inside them.
    pub fills: Vec<Mesh<GpuFill>>,
    pub pat_fills: Vec<Mesh<GpuPatFill>>,
    pub pat_lines: Vec<Mesh<GpuPatLine>>,
    pub lines: Vec<Mesh<GpuLine>>,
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

pub fn load(src: &Path, icons: Option<&Icons>) -> anyhow::Result<Scene> {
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

    let outs: Vec<(usize, TileOut)> = refs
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
            let d = zmax - t.z;
            let xf = Xf {
                off: [
                    (((t.x << d) - ox) as f64 * TILE) as f32,
                    (((t.y << d) - oy) as f64 * TILE) as f32,
                ],
                k: (1u32 << d) as f32,
            };
            match process_tile(&data, xf, t.level as u8, icons, t.z == zmax) {
                Ok(o) => Some((i, o)),
                Err(e) => {
                    eprintln!("skipping {}: {e}", t.data.describe(t.z, t.x, t.y));
                    None
                }
            }
        })
        .collect();

    // Group tiles into blocks per level.
    let mut block_map: BTreeMap<(usize, u32, u32), Vec<usize>> = BTreeMap::new();
    let mut out_of: HashMap<usize, usize> = HashMap::new(); // ref index -> outs index
    for (oi, (ri, _)) in outs.iter().enumerate() {
        let t = &refs[*ri];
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
    let mut fills = Chunks::new();
    let mut pat_fills = Chunks::new();
    let mut pat_lines = Chunks::new();
    let mut lines = Chunks::new();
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
        let mut fill_prios: BTreeMap<u16, Vec<VertexBuffers<GpuFill, u32>>> = BTreeMap::new();
        let mut pf_prios: BTreeMap<u16, Vec<VertexBuffers<GpuPatFill, u32>>> = BTreeMap::new();
        let mut pl_prios: BTreeMap<u16, Vec<VertexBuffers<GpuPatLine, u32>>> = BTreeMap::new();
        let mut line_prios: BTreeMap<u16, Vec<VertexBuffers<GpuLine, u32>>> = BTreeMap::new();
        let sym_start = symbols.len() as u32;
        let mut block_sprites: Vec<(u16, GpuSprite)> = Vec::new();
        let rect_start = tile_rects.len() as u32;
        let mut tiles = Vec::new();
        for ri in members {
            let t = &refs[ri];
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
            symbols.extend(o.symbols);
            block_sprites.extend(o.sprites);
            labels.extend(o.labels);
        }
        // Draw icons in style order (stable, so feature order is kept).
        block_sprites.sort_by_key(|s| s.0);
        let spr_start = sprites.len() as u32;
        sprites.extend(block_sprites.into_iter().map(|s| s.1));
        levels[li].blocks.push(Block {
            bbox,
            tiles,
            fills: fills.append(fill_prios),
            pat_fills: pat_fills.append(pf_prios),
            pat_lines: pat_lines.append(pl_prios),
            lines: lines.append(line_prios),
            symbols: sym_start..symbols.len() as u32,
            sprites: spr_start..sprites.len() as u32,
            rects: rect_start..tile_rects.len() as u32,
        });
    }
    labels.sort_by_key(|l| l.prio);

    // Depth grid, with lock chambers opened up between lock gates.
    let mut depth = DepthGrid::new((mx - ox) as usize, (my - oy) as usize, rasters);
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
    // Keep the top level's tile bytes (MBTiles: still compressed) so the
    // route planner can rasterise a few of them finer on demand.
    let tile_count = refs.len();
    let top: HashMap<(i64, i64), TileData> = refs
        .into_iter()
        .filter(|t| t.z == zmax)
        .map(|t| (((t.x - ox) as i64, (t.y - oy) as i64), t.data))
        .collect();
    depth.refine = Some(Box::new(move |(tx, ty), w, h, n| {
        let rasters: Vec<((usize, usize), TileRaster)> = (0..h as i64)
            .flat_map(|dy| (0..w as i64).map(move |dx| (dx, dy)))
            .collect::<Vec<_>>()
            .par_iter()
            .filter_map(|&(dx, dy)| {
                let data = top.get(&(tx + dx, ty + dy))?.read().ok()?;
                Some(((dx as usize, dy as usize), raster_tile(&data, n).ok()?))
            })
            .collect();
        (!rasters.is_empty()).then(|| DepthGrid::with_cells(w, h, n, (tx, ty), rasters))
    }));

    Ok(Scene {
        levels,
        fills: fills.chunks,
        pat_fills: pat_fills.chunks,
        pat_lines: pat_lines.chunks,
        lines: lines.chunks,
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
    let mut d = Depths::default();
    for layer in &mvt::decode_tile(data)? {
        let k = EXT / layer.extent as f32;
        for f in &layer.features {
            let parts: Vec<Vec<[f32; 2]>> =
                f.parts.iter().map(|p| p.iter().map(|q| [q[0] as f32 * k, q[1] as f32 * k]).collect()).collect();
            d.collect(&layer.name, f, &parts);
        }
    }
    Ok(d.rasterize(n))
}

fn process_tile(data: &[u8], xf: Xf, level: u8, icons: Option<&Icons>, raster: bool) -> anyhow::Result<TileOut> {
    let layers = mvt::decode_tile(data)?;
    let mut out = TileOut::default();
    let mut depth = raster.then(Depths::default);
    let mut fill_tess = FillTessellator::new();
    let mut stroke_tess = StrokeTessellator::new();

    for layer in &layers {
        // Normalise to 4096 units per tile whatever the layer's extent.
        let k = EXT / layer.extent as f32;
        for f in &layer.features {
            let mut draws = style::style(&layer.name, f);
            let parts: Vec<Vec<[f32; 2]>> = f
                .parts
                .iter()
                .map(|p| p.iter().map(|q| [q[0] as f32 * k, q[1] as f32 * k]).collect())
                .collect();
            if let Some(d) = depth.as_mut() {
                d.collect(&layer.name, f, &parts);
            }
            if let Some(name) = f.str("OBJNAM").map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(p) = place_anchor(f.geom_type, &parts) {
                    out.places.push(Place { name: name.to_string(), kind: search::kind_of(&layer.name), pos: xf.apply(p) });
                }
            }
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
                    if let (false, Some(path)) = (hits.is_empty(), line_path(&parts, false, xf)) {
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
                    if let (false, Some(path)) = (hits.is_empty(), polygon_path(&parts, xf)) {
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
    }
    Ok(out)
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
            // Fixed structures (lighthouses and beacons, often standing in
            // the water off a point) block their cell like islets do.
            "UWTROC" | "OBSTRN" | "WRECKS" | "LNDARE_POINT" | "SLCONS" | "LIGHTHOUSES" | "BEACONS" if gt == GeomType::Point => {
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

    /// The tile's depth raster at `n`×`n` cells.
    fn rasterize(&self, n: usize) -> TileRaster {
        let mut r = TileRaster::with_cells(n);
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
            for p in parts {
                r.stroke(p, *poly, |c| *c = 0);
            }
        }
        for (code, p) in &self.hazards {
            r.point(*p, |c| {
                let d = (*c & route::DEPTH).min(*code);
                *c = if d == 0 { 0 } else { d | (*c & route::WATERWAY) };
            });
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
