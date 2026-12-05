//! Checking a narrow passage against the chart's own outlines.
//!
//! The planner's grid samples each cell at its centre, and so does the finer
//! grid it refines on: neither knows how wide a passage is. Here the outlines
//! themselves (depth areas, land, shoreline constructions; rocks and wrecks
//! as small octagons) around a stretch of a route are triangulated, with
//! every outline edge kept as an edge of the triangulation (a constrained
//! Delaunay triangulation). Each triangle then lies wholly in water deep
//! enough or wholly not, by the same rules as the grid, and a passage is a
//! chain of water triangles from one end to the other.
//!
//! How wide a boat fits through such a chain is known exactly enough: passing
//! a triangle from one edge to another turns round their shared corner, and
//! the room there is the distance from that corner to the nearest obstacle
//! across the third edge (Demyen & Buro, "Efficient triangulation-based
//! pathfinding", 2006). A passage counts if every such step is at least the
//! width asked for. The path is then pulled taut through the chain's edges
//! (the funnel algorithm), each edge first shortened from both ends by the
//! shore margin, so that where the chain is narrow the path keeps to its
//! middle.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use spade::{ConstrainedDelaunayTriangulation, Point2, Triangulation};

type P = [f64; 2];

/// One tile's depth-relevant outlines, in world units.
pub struct Shapes {
    /// The tile's square: the shapes say what is inside it only.
    pub min: P,
    pub max: P,
    /// (depth code, rings) of depth areas: a point has the deepest code of
    /// those it is in (even-odd over a feature's rings)…
    pub areas: Vec<(u8, Vec<Vec<P>>)>,
    /// …unless on land…
    pub land: Vec<Vec<Vec<P>>>,
    /// …or in a shoreline construction (parts, is a polygon); lines of
    /// these may not be crossed.
    pub walls: Vec<(Vec<Vec<P>>, bool)>,
    /// Point hazards with their depth code (0 = unknown / dries).
    pub hazards: Vec<(u8, P)>,
    /// Buoys and posts: in the way, but no wider than they are.
    pub marks: Vec<P>,
    /// The chart has no depths: all that is not land is deep water.
    pub water: bool,
}

/// A passage found: the path, and the least room along it (∞ if it never
/// turns past a corner).
pub struct Passage {
    pub points: Vec<P>,
    pub width: f64,
}

/// What to look for.
pub struct Ask {
    /// Depth code needed.
    pub need: u8,
    /// Least width of the passage (0 = any).
    pub min_width: f64,
    /// Keep the path this far from the corners it passes, where there is
    /// room to.
    pub margin: f64,
    /// Radius of a rock, wreck or other point hazard…
    pub hazard_r: f64,
    /// …and of a buoy or post: they stand at the edge of the water they
    /// mark, and must not take its width away.
    pub mark_r: f64,
    /// An end that is off the water may be moved this far to it.
    pub snap: f64,
}

/// A way from `a` to `b` through water of depth code `ask.need` or more and
/// at least `ask.min_width` wide, inside the box `lo`–`hi`; None if the
/// outlines leave none.
pub fn passage(tiles: &[Shapes], a: P, b: P, lo: P, hi: P, ask: &Ask) -> Option<Passage> {
    Mesh::build(tiles, lo, hi, ask)?.route(a, b, ask)
}

/// The widest any passage from `a` to `b` is at its narrowest (None: there
/// is none at all). For telling why `passage` found nothing.
pub fn widest(tiles: &[Shapes], a: P, b: P, lo: P, hi: P, ask: &Ask) -> Option<f64> {
    let m = Mesh::build(tiles, lo, hi, ask)?;
    let (ta, tb) = (m.locate(a, ask.snap)?.0, m.locate(b, ask.snap)?.0);
    if ta == tb {
        return Some(f64::INFINITY);
    }
    // Widest-path search over (triangle, edge entered by).
    let n = m.tri.len();
    let mut best = vec![-1.0f64; n * 4];
    let mut heap: BinaryHeap<(u64, usize)> = BinaryHeap::new();
    best[ta * 4 + 3] = f64::INFINITY;
    heap.push((f64::INFINITY.to_bits(), ta * 4 + 3));
    while let Some((wb, s)) = heap.pop() {
        let w = f64::from_bits(wb);
        if w < best[s] {
            continue;
        }
        let (t, e) = (s / 4, s % 4);
        if t == tb {
            return Some(w);
        }
        for j in 0..3 {
            if j == e || m.blocked[t][j] {
                continue;
            }
            let step = if e < 3 { m.width(t, e, j) } else { m.edge_len(t, j) };
            let t2 = m.nbr[t][j];
            let s2 = t2 * 4 + m.edge_to(t2, t);
            let w2 = w.min(step);
            if w2 > best[s2] {
                best[s2] = w2;
                heap.push((w2.to_bits(), s2));
            }
        }
    }
    None
}

struct Mesh {
    pos: Vec<P>,
    /// Corners of each triangle; edge `i` joins corners `i` and `i + 1`.
    tri: Vec<[usize; 3]>,
    /// The triangle across each edge (`usize::MAX`: none).
    nbr: Vec<[usize; 3]>,
    /// The edge may not be crossed: land, shallows or a hazard beyond it, a
    /// shoreline construction along it, or the end of the box.
    blocked: Vec<[bool; 3]>,
    /// Water deep enough.
    nav: Vec<bool>,
    /// The point is a corner of something in the way (an end of a blocked
    /// edge), not just of a depth contour between waters deep enough.
    solid: Vec<bool>,
}

fn sub(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1]]
}
fn dot(a: P, b: P) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}
/// > 0: `b` is to the left of the ray from `o` through `a` (y up).
fn cross(o: P, a: P, b: P) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}
fn dist(a: P, b: P) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}
fn seg_dist(p: P, a: P, b: P) -> f64 {
    let d = sub(b, a);
    let l2 = dot(d, d);
    let t = if l2 > 0.0 { (dot(sub(p, a), d) / l2).clamp(0.0, 1.0) } else { 0.0 };
    dist(p, [a[0] + d[0] * t, a[1] + d[1] * t])
}
fn mid(a: P, b: P) -> P {
    [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]
}

/// The part of segment `a`–`b` inside the box (Liang–Barsky).
fn clip(a: P, b: P, lo: P, hi: P) -> Option<(P, P)> {
    let d = sub(b, a);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [(-d[0], a[0] - lo[0]), (d[0], hi[0] - a[0]), (-d[1], a[1] - lo[1]), (d[1], hi[1] - a[1])] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 { t0 = t0.max(r) } else { t1 = t1.min(r) }
        }
    }
    (t0 < t1).then(|| ([a[0] + d[0] * t0, a[1] + d[1] * t0], [a[0] + d[0] * t1, a[1] + d[1] * t1]))
}

/// Even-odd: `p` is inside `rings`. The same rule as the grid's fill.
fn inside(rings: &[Vec<P>], p: P) -> bool {
    let mut odd = false;
    for ring in rings {
        let n = ring.len();
        if n < 3 {
            continue;
        }
        for i in 0..n {
            let (a, b) = (ring[i], ring[(i + 1) % n]);
            if (a[1] <= p[1]) != (b[1] <= p[1]) && a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]) > p[0] {
                odd = !odd;
            }
        }
    }
    odd
}

/// A feature's rings with their bounding box.
struct Feat<'a> {
    lo: P,
    hi: P,
    rings: &'a [Vec<P>],
}

impl<'a> Feat<'a> {
    fn new(rings: &'a [Vec<P>]) -> Feat<'a> {
        let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
        for p in rings.iter().flatten() {
            lo = [lo[0].min(p[0]), lo[1].min(p[1])];
            hi = [hi[0].max(p[0]), hi[1].max(p[1])];
        }
        Feat { lo, hi, rings }
    }
    fn holds(&self, p: P) -> bool {
        p[0] >= self.lo[0] && p[0] <= self.hi[0] && p[1] >= self.lo[1] && p[1] <= self.hi[1] && inside(self.rings, p)
    }
}

impl Mesh {
    fn build(tiles: &[Shapes], lo: P, hi: P, ask: &Ask) -> Option<Mesh> {
        // Merge points that differ by rounding only.
        let snap = |p: P| [(p[0] * 1024.0).round() / 1024.0, (p[1] * 1024.0).round() / 1024.0];
        let (lo, hi) = (snap(lo), snap(hi));
        if lo[0] >= hi[0] || lo[1] >= hi[1] {
            return None;
        }
        let mut cdt = ConstrainedDelaunayTriangulation::<Point2<f64>>::new();
        // The piece of an edge inside the box, as an edge of the
        // triangulation; where it crosses one already there, both are split.
        let mut add = |a: P, b: P, lo: P, hi: P| -> Option<(P, P)> {
            let (a, b) = clip(a, b, lo, hi)?;
            let (a, b) = (snap(a), snap(b));
            if a == b {
                return None;
            }
            let u = cdt.insert(Point2::new(a[0], a[1])).ok()?;
            let v = cdt.insert(Point2::new(b[0], b[1])).ok()?;
            if u != v {
                cdt.add_constraint_and_split(u, v, |p| p);
            }
            Some((a, b))
        };
        let corners = [lo, [hi[0], lo[1]], hi, [lo[0], hi[1]]];
        for i in 0..4 {
            add(corners[i], corners[(i + 1) % 4], lo, hi);
        }
        // Lines of shoreline constructions, as added: they block.
        let mut lines: Vec<(P, P)> = Vec::new();
        // Hazards too shallow to pass over, as octagons.
        let mut rocks: Vec<(u8, Vec<Vec<P>>)> = Vec::new();
        for t in tiles {
            // Each tile speaks for its own square only.
            let (tlo, thi) = ([lo[0].max(t.min[0]), lo[1].max(t.min[1])], [hi[0].min(t.max[0]), hi[1].min(t.max[1])]);
            if tlo[0] >= thi[0] || tlo[1] >= thi[1] {
                continue;
            }
            let areas = t.areas.iter().map(|(_, r)| r).chain(t.land.iter()).chain(t.walls.iter().filter(|w| w.1).map(|w| &w.0));
            for ring in areas.flatten() {
                for i in 0..ring.len() {
                    add(ring[i], ring[(i + 1) % ring.len()], tlo, thi);
                }
            }
            for line in t.walls.iter().filter(|w| !w.1).flat_map(|w| w.0.iter()) {
                for s in line.windows(2) {
                    lines.extend(add(s[0], s[1], tlo, thi));
                }
            }
            let marks = t.marks.iter().map(|p| (0, *p, ask.mark_r));
            for (code, p, r) in t.hazards.iter().map(|&(c, p)| (c, p, ask.hazard_r)).chain(marks) {
                if r <= 0.0 || code >= ask.need || p[0] < lo[0] - r || p[1] < lo[1] - r || p[0] > hi[0] + r || p[1] > hi[1] + r {
                    continue;
                }
                let ring: Vec<P> = (0..8)
                    .map(|k| {
                        let a = (k as f64 + 0.5) * std::f64::consts::FRAC_PI_4;
                        [p[0] + r * a.cos(), p[1] + r * a.sin()]
                    })
                    .collect();
                for i in 0..8 {
                    add(ring[i], ring[(i + 1) % 8], lo, hi);
                }
                rocks.push((code, vec![ring]));
            }
        }

        // Out of the library's handles into plain arrays.
        let mut id = vec![usize::MAX; cdt.num_all_faces()];
        for (k, f) in cdt.inner_faces().enumerate() {
            id[f.fix().index()] = k;
        }
        let mut pos = vec![[0.0; 2]; cdt.num_vertices()];
        for v in cdt.vertices() {
            let p = v.position();
            pos[v.fix().index()] = [p.x, p.y];
        }
        let (mut tri, mut nbr, mut cons) = (Vec::new(), Vec::new(), Vec::new());
        for f in cdt.inner_faces() {
            let es = f.adjacent_edges();
            tri.push(es.map(|e| e.from().fix().index()));
            nbr.push(es.map(|e| {
                let o = e.rev().face();
                if o.is_outer() { usize::MAX } else { id[o.fix().index()] }
            }));
            cons.push(es.map(|e| e.is_constraint_edge()));
        }
        if tri.is_empty() {
            return None;
        }

        // Water or not, a patch (triangles joined by edges that are no
        // outline) at a time: an outline never runs through a patch.
        struct Tile<'a> {
            t: &'a Shapes,
            areas: Vec<(u8, Feat<'a>)>,
            solid: Vec<Feat<'a>>,
        }
        let feats: Vec<Tile> = tiles
            .iter()
            .map(|t| Tile {
                t,
                areas: t.areas.iter().map(|(c, r)| (*c, Feat::new(r))).collect(),
                solid: t.land.iter().chain(t.walls.iter().filter(|w| w.1).map(|w| &w.0)).map(|r| Feat::new(r)).collect(),
            })
            .collect();
        let rock_feats: Vec<(u8, Feat)> = rocks.iter().map(|(c, r)| (*c, Feat::new(r))).collect();
        let deep_enough = |p: P| -> bool {
            let Some(t) = feats.iter().find(|f| p[0] >= f.t.min[0] && p[1] >= f.t.min[1] && p[0] < f.t.max[0] && p[1] < f.t.max[1]) else {
                return false;
            };
            let mut code = if t.t.water { 63 } else { 0 };
            for (c, f) in &t.areas {
                if *c > code && f.holds(p) {
                    code = *c;
                }
            }
            code >= ask.need && !t.solid.iter().any(|f| f.holds(p)) && !rock_feats.iter().any(|(_, f)| f.holds(p))
        };
        let n = tri.len();
        let mut nav = vec![false; n];
        let mut seen = vec![false; n];
        let mut stack = Vec::new();
        for t0 in 0..n {
            if seen[t0] {
                continue;
            }
            let [a, b, c] = tri[t0].map(|v| pos[v]);
            let ok = deep_enough([(a[0] + b[0] + c[0]) / 3.0, (a[1] + b[1] + c[1]) / 3.0]);
            seen[t0] = true;
            stack.push(t0);
            while let Some(t) = stack.pop() {
                nav[t] = ok;
                for e in 0..3 {
                    let o = nbr[t][e];
                    if o != usize::MAX && !cons[t][e] && !seen[o] {
                        seen[o] = true;
                        stack.push(o);
                    }
                }
            }
        }
        let on_line = |p: P| lines.iter().any(|&(a, b)| seg_dist(p, a, b) < 1e-3);
        let blocked = (0..n)
            .map(|t| {
                [0, 1, 2].map(|e| {
                    let o = nbr[t][e];
                    o == usize::MAX || !nav[t] || !nav[o] || (cons[t][e] && on_line(mid(pos[tri[t][e]], pos[tri[t][(e + 1) % 3]])))
                })
            })
            .collect();
        let blocked: Vec<[bool; 3]> = blocked;
        let mut solid = vec![false; pos.len()];
        for t in 0..n {
            for e in 0..3 {
                if blocked[t][e] {
                    solid[tri[t][e]] = true;
                    solid[tri[t][(e + 1) % 3]] = true;
                }
            }
        }
        Some(Mesh { pos, tri, nbr, blocked, nav, solid })
    }

    fn corner(&self, t: usize, i: usize) -> P {
        self.pos[self.tri[t][i % 3]]
    }
    fn edge_len(&self, t: usize, e: usize) -> f64 {
        dist(self.corner(t, e), self.corner(t, e + 1))
    }
    fn edge_mid(&self, t: usize, e: usize) -> P {
        mid(self.corner(t, e), self.corner(t, e + 1))
    }
    /// The edge of `t` that `from` is across (3: none).
    fn edge_to(&self, t: usize, from: usize) -> usize {
        (0..3).find(|&e| self.nbr[t][e] == from).unwrap_or(3)
    }

    /// The water triangle holding `p` (or the nearest within `snap`), and
    /// the point to start from in it.
    fn locate(&self, p: P, snap: f64) -> Option<(usize, P)> {
        let mut best: Option<(f64, usize)> = None;
        for t in 0..self.tri.len() {
            if !self.nav[t] {
                continue;
            }
            let [a, b, c] = [0, 1, 2].map(|i| self.corner(t, i));
            let (d0, d1, d2) = (cross(a, b, p), cross(b, c, p), cross(c, a, p));
            if (d0 >= 0.0 && d1 >= 0.0 && d2 >= 0.0) || (d0 <= 0.0 && d1 <= 0.0 && d2 <= 0.0) {
                return Some((t, p));
            }
            let d = seg_dist(p, a, b).min(seg_dist(p, b, c)).min(seg_dist(p, c, a));
            if d <= snap && best.is_none_or(|x| d < x.0) {
                best = Some((d, t));
            }
        }
        best.map(|(_, t)| {
            let [a, b, c] = [0, 1, 2].map(|i| self.corner(t, i));
            (t, [(a[0] + b[0] + c[0]) / 3.0, (a[1] + b[1] + c[1]) / 3.0])
        })
    }

    /// The room for passing triangle `t` from edge `i` to edge `j`: round
    /// the corner they share, as far as the nearest obstacle on the far
    /// side (and no more than the two edges are long).
    fn width(&self, t: usize, i: usize, j: usize) -> f64 {
        let c = if j == (i + 1) % 3 { j } else { i };
        let (cp, a, b) = (self.corner(t, c), self.corner(t, c + 1), self.corner(t, c + 2));
        let mut d = dist(cp, a).min(dist(cp, b));
        // Where the far side slopes away, its near end is a corner of
        // one of the two edges: already counted.
        let faces = |u: P, v: P| dot(sub(cp, u), sub(v, u)) > 0.0 && dot(sub(cp, v), sub(u, v)) > 0.0;
        if !faces(a, b) {
            return d;
        }
        let k = (c + 1) % 3;
        if self.blocked[t][k] {
            return d.min(seg_dist(cp, a, b));
        }
        // Open: look on through the triangles beyond it.
        let mut stack = vec![(self.nbr[t][k], t)];
        let mut steps = 0;
        while let Some((t2, from)) = stack.pop() {
            steps += 1;
            if steps > 4096 {
                break;
            }
            for e in 0..3 {
                if self.nbr[t2][e] == from {
                    continue;
                }
                let (u, v) = (self.corner(t2, e), self.corner(t2, e + 1));
                if !faces(u, v) {
                    continue;
                }
                let d2 = seg_dist(cp, u, v);
                if d2 >= d {
                    continue;
                }
                if self.blocked[t2][e] {
                    d = d2;
                } else {
                    stack.push((self.nbr[t2][e], t2));
                }
            }
        }
        d
    }

    fn route(&self, a: P, b: P, ask: &Ask) -> Option<Passage> {
        let ((ta, pa), (tb, pb)) = (self.locate(a, ask.snap)?, self.locate(b, ask.snap)?);
        let mut points = vec![a];
        let mut width = f64::INFINITY;
        if ta != tb {
            // Shortest way over (triangle, edge entered by), from edge
            // middle to edge middle; state `n * 4` is the end.
            let n = self.tri.len();
            let end = n * 4;
            let mut cost = vec![f64::INFINITY; end + 1];
            let mut prev = vec![usize::MAX; end + 1];
            let mut heap: BinaryHeap<Reverse<(u64, usize)>> = BinaryHeap::new();
            cost[ta * 4 + 3] = 0.0;
            heap.push(Reverse((0f64.to_bits(), ta * 4 + 3)));
            while let Some(Reverse((cb, s))) = heap.pop() {
                let c = f64::from_bits(cb);
                if c > cost[s] {
                    continue;
                }
                if s == end {
                    break;
                }
                let (t, e) = (s / 4, s % 4);
                let at = if e < 3 { self.edge_mid(t, e) } else { pa };
                let mut relax = |s2: usize, c2: f64, heap: &mut BinaryHeap<Reverse<(u64, usize)>>| {
                    if c2 < cost[s2] {
                        cost[s2] = c2;
                        prev[s2] = s;
                        heap.push(Reverse((c2.to_bits(), s2)));
                    }
                };
                if t == tb {
                    relax(end, c + dist(at, pb), &mut heap);
                }
                for j in 0..3 {
                    if j == e || self.blocked[t][j] {
                        continue;
                    }
                    let room = if e < 3 { self.width(t, e, j) } else { self.edge_len(t, j) };
                    if room < ask.min_width {
                        continue;
                    }
                    let t2 = self.nbr[t][j];
                    relax(t2 * 4 + self.edge_to(t2, t), c + dist(at, self.edge_mid(t, j)), &mut heap);
                }
            }
            if prev[end] == usize::MAX {
                return None;
            }
            // The chain of states, first to last.
            let mut chain = Vec::new();
            let mut s = prev[end];
            while s != usize::MAX {
                chain.push(s);
                s = prev[s];
            }
            chain.reverse();
            // The edges crossed (left end, right end as seen going through),
            // shortened from both ends by the margin.
            let mut portals: Vec<(P, P)> = Vec::new();
            for w in chain.windows(2) {
                let (t, e) = (w[0] / 4, w[0] % 4);
                let j = self.edge_to(t, w[1] / 4);
                width = width.min(if e < 3 { self.width(t, e, j) } else { self.edge_len(t, j) });
                let (p, q) = (self.corner(t, j), self.corner(t, j + 1));
                let (sp, sq) = (self.solid[self.tri[t][j]], self.solid[self.tri[t][(j + 1) % 3]]);
                // Going out of a triangle wound anticlockwise, the edge's
                // end is to the left.
                let ((l, sl), (r, sr)) = if cross(self.corner(t, 0), self.corner(t, 1), self.corner(t, 2)) > 0.0 {
                    ((q, sq), (p, sp))
                } else {
                    ((p, sp), (q, sq))
                };
                let len = dist(l, r);
                // Shortened from both ends by the margin, but never to less
                // than its middle 40%: held to the exact middle of every
                // edge, the path would jink as the banks do. And less near
                // the two ends, which are where they are: an edge held to
                // its middle right by one would lead the path past it and
                // back (so each end of the edge is cut by at most half its
                // distance to them).
                let near = |c: P| 0.5 * dist(c, pa).min(dist(c, pb));
                // Only from ends that are corners of something in the way:
                // a corner of a depth contour is nothing to keep off.
                let cut =
                    |c: P, solid: bool| if solid && len > 0.0 { (0.3 * len).min(ask.margin.max(0.0)).min(near(c)) / len } else { 0.0 };
                let (kl, kr) = (cut(l, sl), cut(r, sr));
                portals
                    .push(([l[0] + (r[0] - l[0]) * kl, l[1] + (r[1] - l[1]) * kl], [r[0] + (l[0] - r[0]) * kr, r[1] + (l[1] - r[1]) * kr]));
            }
            // Drop the small kinks from stepping edge middle to edge
            // middle, by less than a quarter of the narrowest place (where the
            // path is in the middle).
            let path = funnel(pa, pb, &portals);
            let tol = if width.is_finite() { (width / 4.0).min(ask.margin).min(ask.hazard_r) } else { ask.margin.min(ask.hazard_r) };
            points.extend(simplify(&path, tol));
        }
        points.push(b);
        points.dedup();
        Some(Passage { points, width })
    }
}

/// Douglas–Peucker: `pts` without those within `tol` of the line joining
/// the ones kept.
fn simplify(pts: &[P], tol: f64) -> Vec<P> {
    if pts.len() <= 2 || tol <= 0.0 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;
    let mut stack = vec![(0, pts.len() - 1)];
    while let Some((lo, hi)) = stack.pop() {
        let far = (lo + 1..hi).map(|k| (seg_dist(pts[k], pts[lo], pts[hi]), k)).max_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((d, k)) = far.filter(|f| f.0 > tol) {
            let _ = d;
            keep[k] = true;
            stack.push((lo, k));
            stack.push((k, hi));
        }
    }
    pts.iter().zip(keep).filter(|(_, k)| *k).map(|(p, _)| *p).collect()
}

/// The shortest path from `start` to `end` crossing each of `portals`
/// (left end, right end) in turn: the "simple stupid funnel algorithm".
fn funnel(start: P, end: P, portals: &[(P, P)]) -> Vec<P> {
    let mut ps = portals.to_vec();
    ps.push((end, end));
    let mut out = vec![start];
    let (mut apex, mut left, mut right) = (start, start, start);
    let (mut li, mut ri) = (0usize, 0usize);
    let mut i = 0;
    while i < ps.len() {
        let (l, r) = ps[i];
        // Narrow the funnel from the right…
        if cross(apex, right, r) >= 0.0 {
            if apex == right || cross(apex, left, r) < 0.0 {
                right = r;
                ri = i;
            } else {
                // …or it crosses the left side: that corner is on the path.
                out.push(left);
                apex = left;
                i = li + 1;
                (left, right, ri) = (apex, apex, li);
                continue;
            }
        }
        // …and from the left.
        if cross(apex, left, l) <= 0.0 {
            if apex == left || cross(apex, right, l) > 0.0 {
                left = l;
                li = i;
            } else {
                out.push(right);
                apex = right;
                i = ri + 1;
                (left, right, li) = (apex, apex, ri);
                continue;
            }
        }
        i += 1;
    }
    out.push(end);
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<Vec<P>> {
        vec![vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]]
    }

    /// A 400×200 tile of deep water with land across the middle (x 190 to
    /// 210) but for a gap `gap` wide centred on y = 100.
    fn strait(gap: f64) -> Shapes {
        Shapes {
            min: [0.0, 0.0],
            max: [400.0, 200.0],
            areas: vec![(21, rect(-10.0, -10.0, 410.0, 210.0))],
            land: vec![rect(190.0, -10.0, 210.0, 100.0 - gap / 2.0), rect(190.0, 100.0 + gap / 2.0, 210.0, 210.0)],
            walls: Vec::new(),
            hazards: Vec::new(),
            marks: Vec::new(),
            water: false,
        }
    }

    const A: P = [50.0, 30.0];
    const B: P = [350.0, 170.0];

    fn ask(min_width: f64) -> Ask {
        Ask { need: 5, min_width, margin: 0.0, hazard_r: 3.0, mark_r: 1.0, snap: 10.0 }
    }

    fn find(s: &Shapes, a: &Ask) -> Option<Passage> {
        passage(std::slice::from_ref(s), A, B, [0.0, 0.0], [400.0, 200.0], a)
    }

    /// Where the path crosses x.
    fn y_at(p: &Passage, x: f64) -> Vec<f64> {
        let mut ys: Vec<f64> = p
            .points
            .windows(2)
            .filter(|w| (w[0][0] - x) * (w[1][0] - x) <= 0.0 && w[0][0] != w[1][0])
            .map(|w| w[0][1] + (w[1][1] - w[0][1]) * (x - w[0][0]) / (w[1][0] - w[0][0]))
            .collect();
        ys.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
        ys
    }

    #[test]
    fn gap_width_is_measured() {
        // A 6-wide gap: found, and measured as 6 wide; not found by a boat
        // that needs 7, however fine a grid would show it open.
        let s = strait(6.0);
        let p = find(&s, &ask(4.0)).expect("passage");
        assert!((p.width - 6.0).abs() < 1e-6, "{}", p.width);
        for x in [190.0, 200.0, 210.0] {
            let ys = y_at(&p, x);
            assert!(ys.len() == 1 && (ys[0] - 100.0).abs() <= 3.0 + 1e-9, "{ys:?} at {x}: {:?}", p.points);
        }
        assert_eq!((p.points[0], *p.points.last().unwrap()), (A, B));
        assert!(find(&s, &ask(7.0)).is_none());
        let w = widest(std::slice::from_ref(&s), A, B, [0.0, 0.0], [400.0, 200.0], &ask(0.0)).unwrap();
        assert!((w - 6.0).abs() < 1e-6, "{w}");
        // No gap, no passage.
        assert!(find(&strait(0.0), &ask(0.0)).is_none());
    }

    #[test]
    fn margin_keeps_to_the_middle() {
        // Pulled taut, the path rounds the gap's corners; with a margin
        // wider than the gap it goes through the middle.
        let s = strait(20.0);
        let go = |a: &Ask| passage(std::slice::from_ref(&s), A, [350.0, 30.0], [0.0, 0.0], [400.0, 200.0], a).unwrap();
        let taut = go(&ask(0.0));
        for x in [190.0, 210.0] {
            let ys = y_at(&taut, x);
            assert!(ys.len() == 1 && (ys[0] - 90.0).abs() < 1e-6, "{ys:?} at {x}: {:?}", taut.points);
        }
        let mid = go(&Ask { margin: 50.0, ..ask(0.0) });
        for x in [190.0, 200.0, 210.0] {
            let ys = y_at(&mid, x);
            // (The middle 40% of the gap: not held to its very centre.)
            assert!(ys.len() == 1 && (ys[0] - 100.0).abs() <= 4.0 + 1e-9, "{ys:?} at {x}: {:?}", mid.points);
        }
        let len = |p: &Passage| p.points.windows(2).map(|w| dist(w[0], w[1])).sum::<f64>();
        assert!(len(&taut) <= len(&mid) + 1e-9);
    }

    #[test]
    fn no_turning_back_at_the_ends() {
        // A canal 200 long and 20 wide whose banks have corners at
        // different places, so the edges across it slant. Ending anywhere
        // in it, close to a bank, the path keeps going east: it is not led
        // through the middle of an edge beyond the end and back.
        let s = Shapes {
            min: [0.0, 0.0],
            max: [400.0, 200.0],
            areas: vec![(21, rect(-10.0, -10.0, 410.0, 210.0))],
            land: vec![
                vec![vec![[100.0, -10.0], [300.0, -10.0], [300.0, 90.0], [250.0, 90.0], [200.0, 90.0], [150.0, 90.0], [100.0, 90.0]]],
                vec![vec![
                    [100.0, 110.0],
                    [125.0, 110.0],
                    [175.0, 110.0],
                    [225.0, 110.0],
                    [275.0, 110.0],
                    [300.0, 110.0],
                    [300.0, 210.0],
                    [100.0, 210.0],
                ]],
            ],
            walls: Vec::new(),
            hazards: Vec::new(),
            marks: Vec::new(),
            water: false,
        };
        let a = Ask { margin: 50.0, ..ask(0.0) };
        for by in [92.0, 108.0] {
            for k in 0..80 {
                let b = [110.0 + 2.25 * k as f64, by];
                let p = passage(std::slice::from_ref(&s), [50.0, 100.0], b, [0.0, 0.0], [400.0, 200.0], &a).expect("passage");
                assert!(p.points.windows(2).all(|w| w[1][0] >= w[0][0] - 1e-9), "to {b:?}: {:?}", p.points);
            }
        }
    }

    #[test]
    fn depth_contours_do_not_bend_the_path() {
        // Open water with a depth contour (10 m water beside 20 m water,
        // both deep enough) zigzagging across the straight line: its
        // corners are not in the way, so the path stays straight, margin
        // or not.
        let zig: Vec<P> = vec![[200.0, -10.0], [200.0, 60.0], [230.0, 90.0], [170.0, 110.0], [200.0, 140.0], [200.0, 210.0]];
        let side = |x: f64| {
            let mut r = zig.clone();
            r.extend([[x, 210.0], [x, -10.0]]);
            vec![r]
        };
        let s = Shapes {
            min: [0.0, 0.0],
            max: [400.0, 200.0],
            areas: vec![(21, side(-10.0)), (41, side(410.0))],
            land: Vec::new(),
            walls: Vec::new(),
            hazards: Vec::new(),
            marks: Vec::new(),
            water: false,
        };
        let (a, b) = ([50.0, 95.0], [350.0, 105.0]);
        let p = passage(std::slice::from_ref(&s), a, b, [0.0, 0.0], [400.0, 200.0], &Ask { margin: 30.0, ..ask(0.0) }).expect("passage");
        assert_eq!(p.points, vec![a, b]);
    }

    #[test]
    fn walls_hazards_and_shallows_close_it() {
        // A quay line across the gap closes it…
        let mut s = strait(20.0);
        s.walls.push((vec![vec![[200.0, 80.0], [200.0, 120.0]]], false));
        assert!(find(&s, &ask(0.0)).is_none());
        // …a rock in it leaves 7 either side of its 3 radius…
        let mut s = strait(20.0);
        s.hazards.push((0, [200.0, 100.0]));
        let p = find(&s, &ask(5.0)).expect("past the rock");
        assert!(p.width > 6.0 && p.width < 8.0, "{}", p.width);
        assert!(find(&s, &ask(8.0)).is_none());
        // …but one deep enough is no matter…
        s.hazards[0].0 = 9;
        assert!((find(&s, &ask(8.0)).unwrap().width - 20.0).abs() < 1e-6);
        // …and a buoy there is in the way too, but only as wide as it is
        // (1): the path goes round it, and there is still room…
        let mut s = strait(20.0);
        s.marks.push([200.0, 100.0]);
        let p = find(&s, &ask(8.0)).expect("past the buoy");
        assert!(p.width > 8.0 && p.width < 10.0, "{}", p.width);
        let d = p.points.windows(2).map(|w| seg_dist([200.0, 100.0], w[0], w[1])).fold(f64::MAX, f64::min);
        assert!(d >= 0.9, "passes {d} off the buoy");
        // …and a shallow patch filling the gap closes it at that depth only.
        let mut s = strait(20.0);
        s.areas[0] = (21, vec![s.areas[0].1[0].clone(), rect(190.0, 90.0, 210.0, 110.0).remove(0)]);
        s.areas.push((3, rect(190.0, 90.0, 210.0, 110.0)));
        assert!(find(&s, &ask(0.0)).is_none());
        assert!(find(&s, &Ask { need: 3, ..ask(0.0) }).is_some());
    }

    #[test]
    fn tiles_join_at_their_edge() {
        // The same strait cut into two tiles at x = 200, each with its own
        // copy of what lies in its half (and a little beyond).
        let whole = strait(6.0);
        let half = |x0: f64, x1: f64| Shapes {
            min: [x0, 0.0],
            max: [x1, 200.0],
            areas: vec![(21, rect(x0 - 5.0, -10.0, x1 + 5.0, 210.0))],
            land: whole.land.iter().map(|l| rect(l[0][0][0].max(x0 - 5.0), l[0][0][1], l[0][2][0].min(x1 + 5.0), l[0][2][1])).collect(),
            walls: Vec::new(),
            hazards: Vec::new(),
            marks: Vec::new(),
            water: false,
        };
        let tiles = [half(0.0, 200.0), half(200.0, 400.0)];
        let p = passage(&tiles, A, B, [0.0, 0.0], [400.0, 200.0], &ask(4.0)).expect("passage");
        assert!((p.width - 6.0).abs() < 1e-6, "{}", p.width);
        assert!(passage(&tiles, A, B, [0.0, 0.0], [400.0, 200.0], &ask(7.0)).is_none());
    }
}
