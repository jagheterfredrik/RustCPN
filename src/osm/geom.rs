//! Planar helpers shared by the coastline assembly and the tiler: rectangle
//! clipping of polylines and rings, signed areas, point-in-polygon and the
//! Web Mercator projection.

pub type Pt = [f64; 2];

/// One polygon: exterior ring first, then holes; rings are open (the first
/// point is not repeated).
pub type Polygon = Vec<Vec<Pt>>;

/// Axis-aligned rectangle, `x0 < x1`, `y0 < y1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl Rect {
    pub fn contains(&self, p: Pt) -> bool {
        p[0] >= self.x0 && p[0] <= self.x1 && p[1] >= self.y0 && p[1] <= self.y1
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x0 <= o.x1 && o.x0 <= self.x1 && self.y0 <= o.y1 && o.y0 <= self.y1
    }
    pub fn center(&self) -> Pt {
        [(self.x0 + self.x1) / 2.0, (self.y0 + self.y1) / 2.0]
    }
    pub fn expand(&self, d: f64) -> Rect {
        Rect { x0: self.x0 - d, y0: self.y0 - d, x1: self.x1 + d, y1: self.y1 + d }
    }
}

/// Bounding box of a set of points (None if empty).
pub fn bounds<'a>(pts: impl IntoIterator<Item = &'a Pt>) -> Option<Rect> {
    let mut it = pts.into_iter();
    let f = it.next()?;
    let mut r = Rect { x0: f[0], y0: f[1], x1: f[0], y1: f[1] };
    for p in it {
        r.x0 = r.x0.min(p[0]);
        r.y0 = r.y0.min(p[1]);
        r.x1 = r.x1.max(p[0]);
        r.y1 = r.y1.max(p[1]);
    }
    Some(r)
}

/// Shoelace sum / 2 of an open or closed ring: positive when the ring runs
/// counter-clockwise in a y-up frame (clockwise in a y-down frame).
pub fn signed_area(ring: &[Pt]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    let mut s = 0.0;
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        s += a[0] * b[1] - b[0] * a[1];
    }
    s / 2.0
}

/// Even-odd point-in-polygon test for one ring (open or closed).
pub fn point_in_ring(p: Pt, ring: &[Pt]) -> bool {
    let n = ring.len();
    let mut inside = false;
    let mut j = n.wrapping_sub(1);
    for i in 0..n {
        let (a, b) = (ring[i], ring[j]);
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// A piece of a polyline inside a rectangle, with whether its first / last
/// point was produced by cutting at the rectangle's edge.
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub pts: Vec<Pt>,
    pub cut_start: bool,
    pub cut_end: bool,
}

/// Clips a polyline to `r` (Liang–Barsky per segment), returning the pieces
/// inside in order.
pub fn clip_polyline(line: &[Pt], r: &Rect) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    let mut cur: Option<Piece> = None;
    if line.len() == 1 {
        if r.contains(line[0]) {
            out.push(Piece { pts: vec![line[0]], cut_start: false, cut_end: false });
        }
        return out;
    }
    for w in line.windows(2) {
        let (a, b) = (w[0], w[1]);
        match clip_segment(a, b, r) {
            None => {
                if let Some(p) = cur.take() {
                    out.push(p);
                }
            }
            Some((t0, t1)) => {
                let pa = lerp(a, b, t0);
                let pb = lerp(a, b, t1);
                let entered = t0 > 0.0;
                if entered {
                    if let Some(mut p) = cur.take() {
                        p.cut_end = true;
                        out.push(p);
                    }
                }
                let p = cur.get_or_insert_with(|| Piece { pts: vec![pa], cut_start: entered, cut_end: false });
                if p.pts.last() != Some(&pa) {
                    p.pts.push(pa);
                }
                if p.pts.last() != Some(&pb) {
                    p.pts.push(pb);
                }
                if t1 < 1.0 {
                    let mut p = cur.take().unwrap();
                    p.cut_end = true;
                    out.push(p);
                }
            }
        }
    }
    if let Some(p) = cur.take() {
        out.push(p);
    }
    out.retain(|p| p.pts.len() >= 2);
    out
}

fn lerp(a: Pt, b: Pt, t: f64) -> Pt {
    if t <= 0.0 {
        a
    } else if t >= 1.0 {
        b
    } else {
        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
    }
}

/// Parameter range [t0, t1] of segment a→b inside `r`, if any.
fn clip_segment(a: Pt, b: Pt, r: &Rect) -> Option<(f64, f64)> {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let mut t0: f64 = 0.0;
    let mut t1: f64 = 1.0;
    for (p, q) in [(-dx, a[0] - r.x0), (dx, r.x1 - a[0]), (-dy, a[1] - r.y0), (dy, r.y1 - a[1])] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
        }
    }
    (t0 <= t1).then_some((t0, t1))
}

/// Sutherland–Hodgman clip of a ring (open) to `r`. The result may contain
/// edges along the rectangle's border; it is empty when nothing is inside.
pub fn clip_ring(ring: &[Pt], r: &Rect) -> Vec<Pt> {
    let mut pts: Vec<Pt> = ring.to_vec();
    // (axis, bound, keep if coordinate >= bound)
    for (axis, bound, ge) in [(0, r.x0, true), (0, r.x1, false), (1, r.y0, true), (1, r.y1, false)] {
        if pts.is_empty() {
            break;
        }
        let inside = |p: &Pt| if ge { p[axis] >= bound } else { p[axis] <= bound };
        let mut out = Vec::with_capacity(pts.len() + 4);
        let n = pts.len();
        for i in 0..n {
            let cur = pts[i];
            let prev = pts[(i + n - 1) % n];
            let (ci, pi) = (inside(&cur), inside(&prev));
            if ci != pi {
                let t = (bound - prev[axis]) / (cur[axis] - prev[axis]);
                let mut x = [prev[0] + (cur[0] - prev[0]) * t, prev[1] + (cur[1] - prev[1]) * t];
                x[axis] = bound;
                out.push(x);
            }
            if ci {
                out.push(cur);
            }
        }
        pts = out;
    }
    pts
}

/// A point inside the polygon for a label or a point symbol: the centroid
/// of the exterior when it falls inside, otherwise the middle of the widest
/// span of a horizontal line through the centroid.
pub fn label_point(poly: &Polygon) -> Option<Pt> {
    let ext = poly.first()?;
    let b = bounds(ext)?;
    let a = signed_area(ext);
    let mut c = b.center();
    if a.abs() > 0.0 {
        let n = ext.len();
        let (mut cx, mut cy) = (0.0, 0.0);
        for i in 0..n {
            let (p, q) = (ext[i], ext[(i + 1) % n]);
            let k = p[0] * q[1] - q[0] * p[1];
            cx += (p[0] + q[0]) * k;
            cy += (p[1] + q[1]) * k;
        }
        c = [cx / (6.0 * a), cy / (6.0 * a)];
    }
    let inside = |p: Pt| point_in_ring(p, ext) && !poly[1..].iter().any(|h| point_in_ring(p, h));
    if inside(c) {
        return Some(c);
    }
    let y = c[1];
    let mut xs: Vec<f64> = Vec::new();
    for ring in poly {
        let n = ring.len();
        for i in 0..n {
            let (p, q) = (ring[i], ring[(i + 1) % n]);
            if (p[1] > y) != (q[1] > y) {
                xs.push(p[0] + (y - p[1]) / (q[1] - p[1]) * (q[0] - p[0]));
            }
        }
    }
    xs.sort_by(f64::total_cmp);
    xs.chunks_exact(2)
        .max_by(|a, b| (a[1] - a[0]).total_cmp(&(b[1] - b[0])))
        .map(|s| [(s[0] + s[1]) / 2.0, y])
        .or(Some(ext[0]))
}

/// Longitude/latitude → Web Mercator world coordinates in [0, 1]², y down.
pub fn mercator(lon: f64, lat: f64) -> Pt {
    let lat = lat.clamp(-85.051_128_78, 85.051_128_78).to_radians();
    let x = (lon + 180.0) / 360.0;
    let y = (1.0 - (lat.tan() + 1.0 / lat.cos()).ln() / std::f64::consts::PI) / 2.0;
    [x, y]
}

/// Inverse of [`mercator`].
#[cfg(test)]
pub fn inv_mercator(p: Pt) -> Pt {
    let lon = p[0] * 360.0 - 180.0;
    let n = std::f64::consts::PI * (1.0 - 2.0 * p[1]);
    let lat = n.sinh().atan().to_degrees();
    [lon, lat]
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: Rect = Rect { x0: 0.0, y0: 0.0, x1: 10.0, y1: 10.0 };

    #[test]
    fn polyline_crossing_twice() {
        let line = [[-5.0, 5.0], [5.0, 5.0], [5.0, 15.0], [8.0, 15.0], [8.0, 5.0], [15.0, 5.0]];
        let p = clip_polyline(&line, &R);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].pts, vec![[0.0, 5.0], [5.0, 5.0], [5.0, 10.0]]);
        assert!(p[0].cut_start && p[0].cut_end);
        assert_eq!(p[1].pts, vec![[8.0, 10.0], [8.0, 5.0], [10.0, 5.0]]);
    }

    #[test]
    fn polyline_starting_inside() {
        let p = clip_polyline(&[[2.0, 2.0], [4.0, 2.0], [12.0, 2.0]], &R);
        assert_eq!(p.len(), 1);
        assert!(!p[0].cut_start && p[0].cut_end);
        assert_eq!(p[0].pts.last(), Some(&[10.0, 2.0]));
    }

    #[test]
    fn ring_clip_and_area() {
        let sq = [[-5.0, -5.0], [5.0, -5.0], [5.0, 5.0], [-5.0, 5.0]];
        assert!(signed_area(&sq) > 0.0);
        let c = clip_ring(&sq, &R);
        assert!((signed_area(&c) - 25.0).abs() < 1e-9);
        assert!(clip_ring(&[[20.0, 20.0], [30.0, 20.0], [30.0, 30.0]], &R).is_empty());
        assert!(point_in_ring([1.0, 1.0], &c));
        assert!(!point_in_ring([6.0, 6.0], &c));
    }

    #[test]
    fn label_point_inside_concave() {
        // A U shape whose centroid lies in the notch.
        let u = vec![vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [8.0, 10.0], [8.0, 2.0], [2.0, 2.0], [2.0, 10.0], [0.0, 10.0]]];
        let p = label_point(&u).unwrap();
        assert!(point_in_ring(p, &u[0]), "{p:?}");
    }

    #[test]
    fn mercator_roundtrip() {
        for (lon, lat) in [(18.9, 59.3), (-70.0, -33.0), (0.0, 0.0)] {
            let ll = inv_mercator(mercator(lon, lat));
            assert!((ll[0] - lon).abs() < 1e-9 && (ll[1] - lat).abs() < 1e-9);
        }
        assert_eq!(mercator(0.0, 0.0), [0.5, 0.5]);
    }
}
