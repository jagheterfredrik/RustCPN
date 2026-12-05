//! Cutting features into XYZ tiles: projection to Web Mercator, clipping to
//! each tile square plus a buffer, rounding to tile units, MVT winding.

use std::collections::BTreeMap;

use super::geom::{Polygon, Pt, Rect, bounds, clip_polyline, clip_ring, mercator, signed_area};
use super::mvt_enc::{EXTENT, TileEnc, TileGeom};
use super::s57map::{Feature, Geom};

/// Buffer around each tile, in tile units.
pub const BUFFER: f64 = 64.0;

/// Geometry in world coordinates ([0, 1]², y down).
#[derive(Clone)]
enum WGeom {
    Point(Pt),
    Lines(Vec<Vec<Pt>>),
    Polygons(Vec<Polygon>),
}

fn project(g: &Geom) -> WGeom {
    let m = |p: &Pt| mercator(p[0], p[1]);
    match g {
        Geom::Point(p) => WGeom::Point(m(p)),
        Geom::Lines(ls) => WGeom::Lines(ls.iter().map(|l| l.iter().map(m).collect()).collect()),
        Geom::Polygons(ps) => {
            WGeom::Polygons(ps.iter().map(|p| p.iter().map(|r| r.iter().map(m).collect()).collect()).collect())
        }
    }
}

fn clip(g: &WGeom, r: &Rect) -> Option<WGeom> {
    match g {
        WGeom::Point(p) => r.contains(*p).then_some(WGeom::Point(*p)),
        WGeom::Lines(ls) => {
            let out: Vec<Vec<Pt>> = ls.iter().flat_map(|l| clip_polyline(l, r)).map(|p| p.pts).collect();
            (!out.is_empty()).then_some(WGeom::Lines(out))
        }
        WGeom::Polygons(ps) => {
            let mut out = Vec::new();
            for p in ps {
                let ext = clip_ring(&p[0], r);
                if ext.len() < 3 {
                    continue;
                }
                let mut poly = vec![ext];
                for h in &p[1..] {
                    let h = clip_ring(h, r);
                    if h.len() >= 3 {
                        poly.push(h);
                    }
                }
                out.push(poly);
            }
            (!out.is_empty()).then_some(WGeom::Polygons(out))
        }
    }
}

fn wbounds(g: &WGeom) -> Option<Rect> {
    match g {
        WGeom::Point(p) => bounds([p]),
        WGeom::Lines(ls) => bounds(ls.iter().flatten()),
        WGeom::Polygons(ps) => bounds(ps.iter().flat_map(|p| p.first()).flatten()),
    }
}

fn tile_rect(z: u8, x: u32, y: u32, buffer: f64) -> Rect {
    let s = 1.0 / (1u64 << z) as f64;
    Rect { x0: x as f64 * s, y0: y as f64 * s, x1: (x + 1) as f64 * s, y1: (y + 1) as f64 * s }.expand(buffer)
}

/// Pieces of a geometry per tile at zoom `z`, by recursive quadrant
/// clipping from tile 0/0/0 (so big polygons are not clipped against every
/// tile in full).
fn split(g: &WGeom, z: u8, out: &mut Vec<(u32, u32, WGeom)>) {
    let buf = BUFFER / EXTENT as f64 / (1u64 << z) as f64;
    if let WGeom::Point(p) = g {
        let n = (1u64 << z) as f64;
        let (x, y) = ((p[0] * n).floor(), (p[1] * n).floor());
        if x >= 0.0 && y >= 0.0 && x < n && y < n {
            out.push((x as u32, y as u32, g.clone()));
        }
        return;
    }
    fn rec(g: WGeom, cz: u8, x: u32, y: u32, z: u8, buf: f64, out: &mut Vec<(u32, u32, WGeom)>) {
        if cz == z {
            out.push((x, y, g));
            return;
        }
        let Some(b) = wbounds(&g) else { return };
        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let (cx, cy) = (x * 2 + dx, y * 2 + dy);
            let r = tile_rect(cz + 1, cx, cy, buf);
            if !r.intersects(&b) {
                continue;
            }
            // A piece entirely inside the child needs no clipping.
            let inside = r.x0 <= b.x0 && b.x1 <= r.x1 && r.y0 <= b.y0 && b.y1 <= r.y1;
            let piece = if inside { Some(g.clone()) } else { clip(&g, &r) };
            if let Some(p) = piece {
                rec(p, cz + 1, cx, cy, z, buf, out);
            }
        }
    }
    rec(g.clone(), 0, 0, 0, z, buf, out);
}

fn to_tile(p: Pt, z: u8, x: u32, y: u32) -> [i32; 2] {
    let n = (1u64 << z) as f64 * EXTENT as f64;
    [(p[0] * n - x as f64 * EXTENT as f64).round() as i32, (p[1] * n - y as f64 * EXTENT as f64).round() as i32]
}

fn ring_area(r: &[[i32; 2]]) -> i64 {
    let n = r.len();
    let mut s = 0i64;
    for i in 0..n {
        let (a, b) = (r[i], r[(i + 1) % n]);
        s += a[0] as i64 * b[1] as i64 - b[0] as i64 * a[1] as i64;
    }
    s
}

fn round_line(l: &[Pt], z: u8, x: u32, y: u32) -> Vec<[i32; 2]> {
    let mut out: Vec<[i32; 2]> = l.iter().map(|&p| to_tile(p, z, x, y)).collect();
    out.dedup();
    out
}

/// Rounds a tile piece to tile units with MVT winding, dropping degenerate
/// parts. None if nothing is left.
fn finish(g: &WGeom, z: u8, x: u32, y: u32) -> Option<TileGeom> {
    match g {
        WGeom::Point(p) => {
            let q = to_tile(*p, z, x, y);
            (0..EXTENT as i32).contains(&q[0]).then_some(())?;
            (0..EXTENT as i32).contains(&q[1]).then_some(())?;
            Some(TileGeom::Point(q))
        }
        WGeom::Lines(ls) => {
            let out: Vec<Vec<[i32; 2]>> = ls.iter().map(|l| round_line(l, z, x, y)).filter(|l| l.len() >= 2).collect();
            (!out.is_empty()).then_some(TileGeom::Lines(out))
        }
        WGeom::Polygons(ps) => {
            let mut rings = Vec::new();
            for p in ps {
                let mut ext = round_line(&p[0], z, x, y);
                if ext.len() > 1 && ext[0] == *ext.last().unwrap() {
                    ext.pop();
                }
                let a = ring_area(&ext);
                if ext.len() < 3 || a == 0 {
                    continue;
                }
                if a < 0 {
                    ext.reverse();
                }
                rings.push(ext);
                for h in &p[1..] {
                    let mut h = round_line(h, z, x, y);
                    if h.len() > 1 && h[0] == *h.last().unwrap() {
                        h.pop();
                    }
                    let a = ring_area(&h);
                    if h.len() < 3 || a == 0 {
                        continue;
                    }
                    if a > 0 {
                        h.reverse();
                    }
                    rings.push(h);
                }
            }
            (!rings.is_empty()).then_some(TileGeom::Polygons(rings))
        }
    }
}

/// Encoded tiles keyed by (z, x, y) for the given zoom levels. A feature
/// goes on the lowest zoom only if `overview` is set.
pub fn make_tiles(features: &[Feature], zooms: &[u8], overview_zoom: u8) -> BTreeMap<(u8, u32, u32), Vec<u8>> {
    let mut tiles: BTreeMap<(u8, u32, u32), TileEnc> = BTreeMap::new();
    for f in features {
        let wg = project(&f.geom);
        // Drop polygon rings that project to nothing.
        if let WGeom::Polygons(ps) = &wg {
            if ps.iter().all(|p| signed_area(&p[0]) == 0.0) {
                continue;
            }
        }
        for &z in zooms {
            if z == overview_zoom && !f.overview {
                continue;
            }
            let mut pieces = Vec::new();
            split(&wg, z, &mut pieces);
            for (x, y, piece) in pieces {
                if let Some(tg) = finish(&piece, z, x, y) {
                    tiles.entry((z, x, y)).or_default().add(&f.layer, f.id, &f.attrs, &tg);
                }
            }
        }
    }
    tiles.into_iter().filter(|(_, t)| !t.is_empty()).map(|(k, t)| (k, t.finish())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::geom::inv_mercator;
    use super::super::s57map::Val;
    use crate::mvt::{self, GeomType};

    fn tile_corner(z: u8, x: u32, y: u32, fx: f64, fy: f64) -> Pt {
        let n = (1u64 << z) as f64;
        inv_mercator([(x as f64 + fx) / n, (y as f64 + fy) / n])
    }

    #[test]
    fn polygon_across_tiles_has_mvt_winding_and_stable_id() {
        let (z, x, y) = (14u8, 9000u32, 4700u32);
        // Land (counter-clockwise in lon/lat) spanning a 2×2 block of tiles.
        let ring = vec![
            tile_corner(z, x, y, 0.5, 0.5),
            tile_corner(z, x, y, 1.5, 0.5),
            tile_corner(z, x, y, 1.5, 1.5),
            tile_corner(z, x, y, 0.5, 1.5),
        ];
        let mut ring = ring;
        if signed_area(&ring) < 0.0 {
            ring.reverse();
        }
        let f = Feature {
            layer: "LNDARE_POLYGON".into(),
            id: 1234,
            geom: Geom::Polygons(vec![vec![ring]]),
            attrs: vec![],
            overview: true,
        };
        let buoy = Feature {
            layer: "BOYLAT".into(),
            id: 99,
            geom: Geom::Point(tile_corner(z, x, y, 0.25, 0.75)),
            attrs: vec![("CATLAM", Val::Int(1)), ("COLOUR", Val::Str("[3]".into()))],
            overview: false,
        };
        let tiles = make_tiles(&[f, buoy], &[10, 14], 10);
        let z14: Vec<_> = tiles.keys().filter(|k| k.0 == 14).collect();
        assert_eq!(z14.len(), 4, "{z14:?}");
        assert_eq!(tiles.keys().filter(|k| k.0 == 10).count(), 1);
        for (&(tz, tx, ty), data) in &tiles {
            let layers = mvt::decode_tile(data).unwrap();
            let land = layers.iter().find(|l| l.name == "LNDARE_POLYGON").unwrap();
            assert_eq!(land.features.len(), 1);
            let lf = &land.features[0];
            assert_eq!(lf.id, 1234);
            assert_eq!(lf.geom_type, GeomType::Polygon);
            assert!(ring_area(&lf.parts[0]) > 0, "exterior must have positive area in tile coordinates");
            if tz == 14 {
                // Clipped to the tile plus buffer.
                for p in lf.parts.iter().flatten() {
                    assert!(p[0] >= -64 && p[0] <= 4096 + 64 && p[1] >= -64 && p[1] <= 4096 + 64, "{p:?}");
                }
                let has_buoy = layers.iter().any(|l| l.name == "BOYLAT");
                assert_eq!(has_buoy, (tx, ty) == (x, y), "buoy only in its own tile");
                if (tx, ty) == (x, y) {
                    let b = &layers.iter().find(|l| l.name == "BOYLAT").unwrap().features[0];
                    assert_eq!(b.parts, vec![vec![[1024, 3072]]]);
                    assert_eq!(b.list_first("COLOUR"), Some(3));
                    // The land covers the lower-right quarter, plus buffer.
                    let xs: Vec<i32> = lf.parts[0].iter().map(|p| p[0]).collect();
                    assert_eq!(*xs.iter().min().unwrap(), 2048);
                    assert_eq!(*xs.iter().max().unwrap(), 4096 + 64);
                }
            } else {
                assert!(layers.iter().all(|l| l.name != "BOYLAT"), "buoy not on the overview");
            }
        }
    }

    #[test]
    fn hole_winding_is_opposite() {
        let (z, x, y) = (14u8, 9000u32, 4700u32);
        let c = |fx, fy| tile_corner(z, x, y, fx, fy);
        let mut ext = vec![c(0.1, 0.1), c(0.9, 0.1), c(0.9, 0.9), c(0.1, 0.9)];
        if signed_area(&ext) < 0.0 {
            ext.reverse();
        }
        let mut hole = vec![c(0.4, 0.4), c(0.6, 0.4), c(0.6, 0.6), c(0.4, 0.6)];
        if signed_area(&hole) > 0.0 {
            hole.reverse();
        }
        let f = Feature { layer: "LNDARE_POLYGON".into(), id: 1, geom: Geom::Polygons(vec![vec![ext, hole]]), attrs: vec![], overview: false };
        let tiles = make_tiles(&[f], &[14], 10);
        assert_eq!(tiles.len(), 1);
        let layers = mvt::decode_tile(tiles.values().next().unwrap()).unwrap();
        let parts = &layers[0].features[0].parts;
        assert_eq!(parts.len(), 2);
        assert!(ring_area(&parts[0]) > 0 && ring_area(&parts[1]) < 0);
    }

    #[test]
    fn tiny_geometry_dropped_and_lines_clipped() {
        let (z, x, y) = (14u8, 9000u32, 4700u32);
        let c = |fx, fy| tile_corner(z, x, y, fx, fy);
        // A sliver far below one tile unit vanishes after rounding.
        let sliver = vec![c(0.5, 0.5), c(0.50001, 0.5), c(0.50001, 0.50001)];
        let line = vec![c(-0.5, 0.5), c(1.5, 0.5)];
        let fs = [
            Feature { layer: "X".into(), id: 1, geom: Geom::Polygons(vec![vec![sliver]]), attrs: vec![], overview: false },
            Feature { layer: "COALNE".into(), id: 2, geom: Geom::Lines(vec![line]), attrs: vec![], overview: false },
        ];
        let tiles = make_tiles(&fs, &[14], 10);
        let t = &tiles[&(14, x, y)];
        let layers = mvt::decode_tile(t).unwrap();
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].name, "COALNE");
        assert_eq!(layers[0].features[0].parts, vec![vec![[-64, 2048], [4096 + 64, 2048]]]);
        assert_eq!(tiles.len(), 3, "line spans three tiles");
    }
}
