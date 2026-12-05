//! Land polygons from OSM `natural=coastline` ways.
//!
//! OSM coastline ways run with the land on their left and the water on their
//! right. The ways are joined end to end into chains; closed chains are
//! islands (or, running clockwise, enclosed water). Open chains, and closed
//! ones that cross the box, are clipped to the box, and the pieces are joined
//! into rings by walking the box boundary counter-clockwise from where a piece
//! leaves the box to where the next one enters, which keeps the land on the
//! left all the way round.
//!
//! Coordinates are longitude/latitude (x east, y north). Output exteriors run
//! counter-clockwise, holes clockwise.
//!
//! Without any coastline in or around the box there is nothing to tell land
//! from sea; such a box is taken to be sea. A box lying entirely inside a
//! closed coastline ring (an island larger than the box) is detected as land
//! only when that whole ring was fetched.

use std::collections::HashMap;

use super::geom::{Polygon, Pt, Rect, clip_polyline, point_in_ring, signed_area};

fn key(p: Pt) -> (i64, i64) {
    ((p[0] * 1e7).round() as i64, (p[1] * 1e7).round() as i64)
}

/// Joins ways end to end. Returns (closed rings without the repeated last
/// point, open chains).
pub fn join_chains(ways: &[Vec<Pt>]) -> (Vec<Vec<Pt>>, Vec<Vec<Pt>>) {
    let mut chains: Vec<Option<Vec<Pt>>> = Vec::new();
    let mut rings = Vec::new();
    for w in ways {
        let mut w = w.clone();
        w.dedup();
        if w.len() < 2 {
            continue;
        }
        if key(w[0]) == key(*w.last().unwrap()) {
            if w.len() >= 4 {
                w.pop();
                rings.push(w);
            }
        } else {
            chains.push(Some(w));
        }
    }
    let mut by_start: HashMap<(i64, i64), usize> = HashMap::new();
    for (i, c) in chains.iter().enumerate() {
        by_start.entry(key(c.as_ref().unwrap()[0])).or_insert(i);
    }
    for i in 0..chains.len() {
        let Some(mut c) = chains[i].take() else { continue };
        loop {
            let end = key(*c.last().unwrap());
            if end == key(c[0]) {
                break;
            }
            match by_start.get(&end).copied() {
                Some(j) if j != i && chains[j].is_some() => {
                    let next = chains[j].take().unwrap();
                    by_start.remove(&end);
                    c.extend_from_slice(&next[1..]);
                }
                _ => break,
            }
        }
        if key(c[0]) == key(*c.last().unwrap()) {
            c.pop();
            if c.len() >= 3 {
                rings.push(c);
            }
        } else {
            // Put it back, still findable by its start, for a later chain
            // that ends where this one begins.
            by_start.insert(key(c[0]), i);
            chains[i] = Some(c);
        }
    }
    let open = chains.into_iter().flatten().collect();
    (rings, open)
}

/// Position along the box boundary, counter-clockwise from the lower-left
/// corner: 0..1 bottom, 1..2 right, 2..3 top, 3..4 left.
fn boundary_t(p: Pt, r: &Rect) -> f64 {
    let (w, h) = (r.x1 - r.x0, r.y1 - r.y0);
    let d = [(p[1] - r.y0).abs() / h, (p[0] - r.x1).abs() / w, (p[1] - r.y1).abs() / h, (p[0] - r.x0).abs() / w];
    let edge = (0..4).min_by(|&a, &b| d[a].total_cmp(&d[b])).unwrap();
    let t = match edge {
        0 => (p[0] - r.x0) / w,
        1 => 1.0 + (p[1] - r.y0) / h,
        2 => 2.0 + (r.x1 - p[0]) / w,
        _ => 3.0 + (r.y1 - p[1]) / h,
    };
    t.clamp(0.0, 4.0).rem_euclid(4.0)
}

fn corner(i: i64, r: &Rect) -> Pt {
    match i.rem_euclid(4) {
        0 => [r.x0, r.y0],
        1 => [r.x1, r.y0],
        2 => [r.x1, r.y1],
        _ => [r.x0, r.y1],
    }
}

/// Nearest point on the box boundary.
fn snap_to_boundary(p: Pt, r: &Rect) -> Pt {
    let c = [p[0].clamp(r.x0, r.x1), p[1].clamp(r.y0, r.y1)];
    let opts = [[c[0], r.y0], [r.x1, c[1]], [c[0], r.y1], [r.x0, c[1]]];
    *opts
        .iter()
        .min_by(|a, b| {
            let da = (a[0] - c[0]).hypot(a[1] - c[1]);
            let db = (b[0] - c[0]).hypot(b[1] - c[1]);
            da.total_cmp(&db)
        })
        .unwrap()
}

struct Seg {
    pts: Vec<Pt>,
    t_in: f64,
    t_out: f64,
}

/// Clipped coastline pieces inside the box, each running from one boundary
/// point to another (dangling chain ends inside the box are joined to the
/// nearest boundary point).
fn segments(rings: &[Vec<Pt>], open: &[Vec<Pt>], r: &Rect, outside: &mut Vec<Vec<Pt>>, inside: &mut Vec<Vec<Pt>>) -> Vec<Seg> {
    let mut pieces = Vec::new();
    for ring in rings {
        let Some(start) = ring.iter().position(|p| !r.contains(*p)) else {
            inside.push(ring.clone());
            continue;
        };
        let mut line: Vec<Pt> = ring[start..].iter().chain(&ring[..start]).copied().collect();
        line.push(line[0]);
        let p = clip_polyline(&line, r);
        if p.is_empty() {
            outside.push(ring.clone());
        }
        pieces.extend(p);
    }
    for c in open {
        pieces.extend(clip_polyline(c, r));
    }
    let mut segs = Vec::new();
    for mut p in pieces {
        if !p.cut_start {
            let s = snap_to_boundary(p.pts[0], r);
            if s != p.pts[0] {
                p.pts.insert(0, s);
            }
        }
        if !p.cut_end {
            let e = snap_to_boundary(*p.pts.last().unwrap(), r);
            if Some(&e) != p.pts.last() {
                p.pts.push(e);
            }
        }
        if p.pts.len() < 2 {
            continue;
        }
        let t_in = boundary_t(p.pts[0], r);
        let t_out = boundary_t(*p.pts.last().unwrap(), r);
        segs.push(Seg { pts: p.pts, t_in, t_out });
    }
    segs
}

/// Land polygons inside `bbox` from the coastline ways.
pub fn land_polygons(ways: &[Vec<Pt>], bbox: &Rect) -> Vec<Polygon> {
    let (rings, open) = join_chains(ways);
    let mut outside = Vec::new();
    let mut inside = Vec::new();
    let segs = segments(&rings, &open, bbox, &mut outside, &mut inside);

    let mut exteriors: Vec<Vec<Pt>> = Vec::new();
    let mut used = vec![false; segs.len()];
    for s0 in 0..segs.len() {
        if used[s0] {
            continue;
        }
        used[s0] = true;
        let mut ring = segs[s0].pts.clone();
        let mut cur = segs[s0].t_out;
        for _ in 0..=segs.len() {
            // The next entry counter-clockwise from here (the start piece
            // included, which closes the ring).
            let next = (0..segs.len())
                .filter(|&j| !used[j] || j == s0)
                .min_by(|&a, &b| {
                    let da = (segs[a].t_in - cur).rem_euclid(4.0);
                    let db = (segs[b].t_in - cur).rem_euclid(4.0);
                    da.total_cmp(&db)
                })
                .unwrap();
            let d = (segs[next].t_in - cur).rem_euclid(4.0);
            let mut c = cur.floor() as i64 + 1;
            while (c as f64) - cur < d - 1e-12 {
                ring.push(corner(c, bbox));
                c += 1;
            }
            if next == s0 {
                break;
            }
            used[next] = true;
            ring.extend_from_slice(&segs[next].pts);
            cur = segs[next].t_out;
        }
        ring.dedup();
        if ring.len() > 1 && ring[0] == *ring.last().unwrap() {
            ring.pop();
        }
        if ring.len() >= 3 && signed_area(&ring).abs() > 0.0 {
            exteriors.push(ring);
        }
    }

    let mut holes = Vec::new();
    for ring in inside {
        if signed_area(&ring) > 0.0 {
            exteriors.push(ring);
        } else {
            holes.push(ring);
        }
    }
    if segs.is_empty() {
        // No coastline crosses the box: it is land only if it lies inside
        // a closed counter-clockwise ring that surrounds it.
        let c = bbox.center();
        let winding: i32 = outside
            .iter()
            .filter(|r| point_in_ring(c, r))
            .map(|r| if signed_area(r) > 0.0 { 1 } else { -1 })
            .sum();
        if winding > 0 {
            exteriors.push(vec![[bbox.x0, bbox.y0], [bbox.x1, bbox.y0], [bbox.x1, bbox.y1], [bbox.x0, bbox.y1]]);
        }
    }

    let mut polys: Vec<Polygon> = exteriors.into_iter().map(|e| vec![e]).collect();
    for h in holes {
        let best = polys
            .iter()
            .enumerate()
            .filter(|(_, p)| point_in_ring(h[0], &p[0]))
            .min_by(|a, b| signed_area(&a.1[0]).total_cmp(&signed_area(&b.1[0])))
            .map(|(i, _)| i);
        if let Some(i) = best {
            polys[i].push(h);
        }
    }
    polys
}

/// The coastline itself, joined and clipped to the box, for `COALNE`.
pub fn coast_lines(ways: &[Vec<Pt>], bbox: &Rect) -> Vec<Vec<Pt>> {
    let (rings, open) = join_chains(ways);
    let mut out = Vec::new();
    for mut r in rings {
        r.push(r[0]);
        out.extend(clip_polyline(&r, bbox).into_iter().map(|p| p.pts));
    }
    for c in open {
        out.extend(clip_polyline(&c, bbox).into_iter().map(|p| p.pts));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: Rect = Rect { x0: 0.0, y0: 0.0, x1: 10.0, y1: 10.0 };

    fn area(polys: &[Polygon]) -> f64 {
        polys.iter().map(|p| p.iter().map(|r| signed_area(r)).sum::<f64>()).sum()
    }

    fn all_ccw(polys: &[Polygon]) -> bool {
        polys.iter().all(|p| signed_area(&p[0]) > 0.0 && p[1..].iter().all(|h| signed_area(h) < 0.0))
    }

    /// A peninsula from the south shore, x 4..6, reaching y = 5. Land on the
    /// left: north along its east side, west across the tip, south again.
    fn peninsula() -> Vec<Pt> {
        vec![[6.0, -5.0], [6.0, 5.0], [4.0, 5.0], [4.0, -5.0]]
    }

    #[test]
    fn peninsula_crossing_box() {
        let p = land_polygons(&[peninsula()], &B);
        assert_eq!(p.len(), 1);
        assert!(all_ccw(&p));
        assert!((area(&p) - 10.0).abs() < 1e-9, "area {}", area(&p));
        assert!(point_in_ring([5.0, 2.0], &p[0][0]));
        assert!(!point_in_ring([2.0, 2.0], &p[0][0]));
    }

    #[test]
    fn bay_is_the_complement() {
        let mut w = peninsula();
        w.reverse();
        let p = land_polygons(&[w], &B);
        assert_eq!(p.len(), 1);
        assert!(all_ccw(&p));
        assert!((area(&p) - 90.0).abs() < 1e-9);
        assert!(point_in_ring([2.0, 8.0], &p[0][0]));
        assert!(!point_in_ring([5.0, 2.0], &p[0][0]));
    }

    #[test]
    fn straight_shore_land_to_the_south() {
        // Running west: the left is south.
        let p = land_polygons(&[vec![[12.0, 5.0], [-2.0, 5.0]]], &B);
        assert!((area(&p) - 50.0).abs() < 1e-9);
        assert!(point_in_ring([5.0, 1.0], &p[0][0]));
    }

    #[test]
    fn island_inside_box() {
        let island = vec![[2.0, 2.0], [3.0, 2.0], [3.0, 3.0], [2.0, 3.0], [2.0, 2.0]];
        let p = land_polygons(&[island], &B);
        assert_eq!(p.len(), 1);
        assert!((area(&p) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn island_and_peninsula_together() {
        let island = vec![[8.0, 8.0], [9.0, 8.0], [9.0, 9.0], [8.0, 9.0], [8.0, 8.0]];
        let p = land_polygons(&[island, peninsula()], &B);
        assert_eq!(p.len(), 2);
        assert!((area(&p) - 11.0).abs() < 1e-9);
    }

    #[test]
    fn two_chains_joined() {
        let w = peninsula();
        let a = w[..3].to_vec();
        let b = w[2..].to_vec();
        // Given in reverse order, still joined into one chain.
        let ways = [b.clone(), a.clone()];
        let (rings, open) = join_chains(&ways);
        assert!(rings.is_empty());
        assert_eq!(open.len(), 1);
        assert_eq!(open[0], w);
        let p = land_polygons(&ways, &B);
        assert!((area(&p) - 10.0).abs() < 1e-9);
    }

    #[test]
    fn closed_ring_from_several_ways() {
        let a = vec![[2.0, 2.0], [3.0, 2.0], [3.0, 3.0]];
        let b = vec![[3.0, 3.0], [2.0, 3.0], [2.0, 2.0]];
        let (rings, open) = join_chains(&[a, b]);
        assert_eq!(rings.len(), 1);
        assert!(open.is_empty());
        assert_eq!(rings[0].len(), 4);
    }

    #[test]
    fn island_crossing_the_box_corner() {
        let island = vec![[-2.0, -2.0], [2.0, -2.0], [2.0, 2.0], [-2.0, 2.0], [-2.0, -2.0]];
        let p = land_polygons(&[island], &B);
        assert_eq!(p.len(), 1);
        assert!((area(&p) - 4.0).abs() < 1e-9);
    }

    #[test]
    fn no_coastline_is_sea() {
        assert!(land_polygons(&[], &B).is_empty());
    }

    #[test]
    fn box_inside_large_island() {
        let big = vec![[-5.0, -5.0], [15.0, -5.0], [15.0, 15.0], [-5.0, 15.0], [-5.0, -5.0]];
        let p = land_polygons(std::slice::from_ref(&big), &B);
        assert!((area(&p) - 100.0).abs() < 1e-9);
        // With a lake (clockwise ring) inside the box.
        let lake = vec![[4.0, 4.0], [4.0, 6.0], [6.0, 6.0], [6.0, 4.0], [4.0, 4.0]];
        let p = land_polygons(&[big, lake], &B);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].len(), 2);
        assert!(all_ccw(&p));
        assert!((area(&p) - 96.0).abs() < 1e-9);
        // A clockwise ring around the box is water: the box stays sea.
        let mut water = vec![[-5.0, -5.0], [15.0, -5.0], [15.0, 15.0], [-5.0, 15.0], [-5.0, -5.0]];
        water.reverse();
        assert!(land_polygons(&[water], &B).is_empty());
    }

    #[test]
    fn strait_between_two_shores() {
        // South shore running west (land south), north shore running east
        // (land north): two land polygons with water between.
        let south = vec![[12.0, 3.0], [-2.0, 3.0]];
        let north = vec![[-2.0, 7.0], [12.0, 7.0]];
        let p = land_polygons(&[south, north], &B);
        assert_eq!(p.len(), 2);
        assert!(all_ccw(&p));
        assert!((area(&p) - 60.0).abs() < 1e-9);
    }

    #[test]
    fn dangling_end_joins_boundary() {
        // A chain ending inside the box (truncated data) is closed off at
        // the nearest edge instead of being dropped.
        let p = land_polygons(&[vec![[12.0, 5.0], [5.0, 5.0], [5.0, 1.0]]], &B);
        assert_eq!(p.len(), 1);
        assert!(all_ccw(&p));
        assert!(area(&p) > 0.0);
    }

    #[test]
    fn coast_lines_clipped() {
        let l = coast_lines(&[peninsula()], &B);
        assert_eq!(l, vec![vec![[6.0, 0.0], [6.0, 5.0], [4.0, 5.0], [4.0, 0.0]]]);
    }
}
