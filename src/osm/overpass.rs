//! Downloading OSM elements for a bounding box from the Overpass API, and
//! turning its JSON (`out geom`) into elements with resolved geometry.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::time::{Duration, Instant};

use super::geom::{Polygon, Pt, point_in_ring, signed_area};

const ENDPOINTS: [&str; 2] = ["https://overpass-api.de/api/interpreter", "https://overpass.kumi.systems/api/interpreter"];
const USER_AGENT: &str = "RustCPN/0.1";
/// Largest box accepted, in degrees of longitude and of latitude.
pub const MAX_SPAN: f64 = 1.5;
/// Boxes wider or taller than this are fetched in pieces.
const CHUNK_SPAN: f64 = 0.5;

/// Longitude/latitude box, west < east, south < north.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BBox {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl BBox {
    pub fn parse(s: &str) -> anyhow::Result<BBox> {
        let v: Vec<f64> = s.split(',').map(|p| p.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|_| {
            anyhow::anyhow!("--bbox wants LON0,LAT0,LON1,LAT1 (west,south,east,north in degrees), got '{s}'")
        })?;
        anyhow::ensure!(v.len() == 4, "--bbox wants four numbers LON0,LAT0,LON1,LAT1, got '{s}'");
        let b = BBox { west: v[0].min(v[2]), south: v[1].min(v[3]), east: v[0].max(v[2]), north: v[1].max(v[3]) };
        b.validate()?;
        Ok(b)
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.west >= -180.0 && self.east <= 180.0 && self.south >= -85.0 && self.north <= 85.0,
            "bbox {self:?} is outside -180..180 / -85..85"
        );
        anyhow::ensure!(self.east > self.west && self.north > self.south, "bbox {self:?} is empty");
        let (w, h) = (self.east - self.west, self.north - self.south);
        anyhow::ensure!(
            w <= MAX_SPAN + 1e-9 && h <= MAX_SPAN + 1e-9,
            "bbox is {w:.2}° × {h:.2}°; at most {MAX_SPAN}° × {MAX_SPAN}° can be fetched at once \
             (the public Overpass servers limit query size). Split the area into smaller boxes."
        );
        Ok(())
    }

    /// Pieces of at most `CHUNK_SPAN` degrees a side.
    fn chunks(&self) -> Vec<BBox> {
        let nx = ((self.east - self.west) / CHUNK_SPAN).ceil().max(1.0) as usize;
        let ny = ((self.north - self.south) / CHUNK_SPAN).ceil().max(1.0) as usize;
        let (dx, dy) = ((self.east - self.west) / nx as f64, (self.north - self.south) / ny as f64);
        let mut out = Vec::new();
        for j in 0..ny {
            for i in 0..nx {
                out.push(BBox {
                    west: self.west + dx * i as f64,
                    east: if i + 1 == nx { self.east } else { self.west + dx * (i + 1) as f64 },
                    south: self.south + dy * j as f64,
                    north: if j + 1 == ny { self.north } else { self.south + dy * (j + 1) as f64 },
                });
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OsmType {
    Node,
    Way,
    Relation,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OsmGeom {
    Point(Pt),
    /// A way's nodes in order (closed when first == last).
    Line(Vec<Pt>),
    /// A multipolygon relation, assembled (exteriors counter-clockwise).
    Area(Vec<Polygon>),
    None,
}

#[derive(Debug, Clone)]
pub struct Element {
    pub osm_type: OsmType,
    pub id: i64,
    pub tags: HashMap<String, String>,
    pub geom: OsmGeom,
}

impl Element {
    pub fn tag(&self, k: &str) -> Option<&str> {
        self.tags.get(k).map(String::as_str)
    }
}

/// The Overpass QL query for one box.
pub fn query(b: &BBox) -> String {
    let bb = format!("({:.7},{:.7},{:.7},{:.7})", b.south, b.west, b.north, b.east);
    format!(
        "[out:json][timeout:180];\n(\n\
         nwr[\"seamark:type\"]{bb};\n\
         way[\"natural\"=\"coastline\"]{bb};\n\
         nwr[\"man_made\"~\"^(pier|breakwater|groyne)$\"]{bb};\n\
         nwr[\"place\"~\"^(island|islet)$\"][\"name\"]{bb};\n\
         nwr[\"natural\"~\"^(bay|strait)$\"][\"name\"]{bb};\n\
         nwr[\"waterway\"=\"lock_gate\"]{bb};\n\
         way[\"bridge\"][\"seamark:bridge:clearance_height\"]{bb};\n\
         );\nout geom;\n"
    )
}

/// Fetches every element for the box (in pieces if it is large), each
/// element once.
pub fn fetch(b: &BBox) -> anyhow::Result<Vec<Element>> {
    b.validate()?;
    let agent = ureq::AgentBuilder::new()
        .user_agent(USER_AGENT)
        .timeout_connect(Duration::from_secs(20))
        .timeout(Duration::from_secs(240))
        .build();
    let chunks = b.chunks();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (i, c) in chunks.iter().enumerate() {
        eprintln!(
            "fetch: request {}/{} for {:.4},{:.4},{:.4},{:.4}",
            i + 1,
            chunks.len(),
            c.west,
            c.south,
            c.east,
            c.north
        );
        let body = post_query(&agent, &query(c))?;
        let els = parse(&body)?;
        let before = out.len();
        for e in els {
            if seen.insert((e.osm_type, e.id)) {
                out.push(e);
            }
        }
        eprintln!("fetch:   {} new elements ({} total)", out.len() - before, out.len());
    }
    Ok(out)
}

fn post_query(agent: &ureq::Agent, q: &str) -> anyhow::Result<String> {
    let mut last_err = None;
    // Main server, the mirror, then the main server once more after a pause.
    for (attempt, url) in [ENDPOINTS[0], ENDPOINTS[1], ENDPOINTS[0]].iter().enumerate() {
        if attempt == 2 {
            eprintln!("fetch:   waiting 15 s before retrying");
            std::thread::sleep(Duration::from_secs(15));
        }
        let t = Instant::now();
        eprintln!("fetch:   POST {url}");
        match agent.post(url).send_form(&[("data", q)]) {
            Ok(resp) => {
                let mut body = String::new();
                match resp.into_reader().read_to_string(&mut body) {
                    Ok(_) => {
                        if let Some(remark) = overpass_error(&body) {
                            eprintln!("fetch:   server error: {remark}");
                            last_err = Some(anyhow::anyhow!("Overpass error from {url}: {remark}"));
                            continue;
                        }
                        eprintln!("fetch:   {:.1} MB in {:.1} s", body.len() as f64 / 1e6, t.elapsed().as_secs_f64());
                        return Ok(body);
                    }
                    Err(e) => {
                        eprintln!("fetch:   reading the response failed: {e}");
                        last_err = Some(e.into());
                    }
                }
            }
            Err(ureq::Error::Status(code, resp)) => {
                let text = resp.into_string().unwrap_or_default();
                let short: String = text.chars().take(200).collect();
                eprintln!("fetch:   HTTP {code} from {url}");
                last_err = Some(anyhow::anyhow!("HTTP {code} from {url}: {short}"));
            }
            Err(e) => {
                eprintln!("fetch:   {url} failed: {e}");
                last_err = Some(e.into());
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no Overpass server answered")))
}

/// The `remark` of a response that ran out of time or memory (partial data).
fn overpass_error(body: &str) -> Option<String> {
    let b = body.as_bytes();
    let head = &b[..b.len().min(2000)];
    let tail = &b[b.len().saturating_sub(2000)..];
    for part in [head, tail] {
        if let Some(i) = part.windows(8).position(|w| w == b"\"remark\"") {
            let rest = String::from_utf8_lossy(&part[i..]);
            let line: String = rest.chars().take(300).collect();
            if line.contains("error") || line.contains("timed out") || line.contains("Query run out") {
                return Some(line);
            }
        }
    }
    None
}

fn latlon(v: &serde_json::Value) -> Option<Pt> {
    Some([v.get("lon")?.as_f64()?, v.get("lat")?.as_f64()?])
}

fn geometry(v: &serde_json::Value) -> Vec<Pt> {
    v.get("geometry")
        .and_then(|g| g.as_array())
        .map(|a| a.iter().filter_map(latlon).collect())
        .unwrap_or_default()
}

/// Parses an Overpass JSON response (`out geom`).
pub fn parse(body: &str) -> anyhow::Result<Vec<Element>> {
    let v: serde_json::Value = serde_json::from_str(body)?;
    let arr = v
        .get("elements")
        .and_then(|e| e.as_array())
        .ok_or_else(|| anyhow::anyhow!("Overpass response has no 'elements'"))?;
    let mut out = Vec::with_capacity(arr.len());
    for e in arr {
        let (Some(t), Some(id)) = (e.get("type").and_then(|t| t.as_str()), e.get("id").and_then(|i| i.as_i64())) else {
            continue;
        };
        let tags: HashMap<String, String> = e
            .get("tags")
            .and_then(|t| t.as_object())
            .map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
            .unwrap_or_default();
        let (osm_type, geom) = match t {
            "node" => (OsmType::Node, latlon(e).map(OsmGeom::Point).unwrap_or(OsmGeom::None)),
            "way" => {
                let g = geometry(e);
                (OsmType::Way, if g.len() >= 2 { OsmGeom::Line(g) } else { OsmGeom::None })
            }
            "relation" => {
                let mp = matches!(tags.get("type").map(String::as_str), Some("multipolygon"));
                let geom = if mp { multipolygon(e) } else { OsmGeom::None };
                (OsmType::Relation, geom)
            }
            _ => continue,
        };
        out.push(Element { osm_type, id, tags, geom });
    }
    Ok(out)
}

/// Assembles a multipolygon relation's outer and inner member ways.
fn multipolygon(e: &serde_json::Value) -> OsmGeom {
    let mut outer = Vec::new();
    let mut inner = Vec::new();
    for m in e.get("members").and_then(|m| m.as_array()).into_iter().flatten() {
        if m.get("type").and_then(|t| t.as_str()) != Some("way") {
            continue;
        }
        let g = geometry(m);
        if g.len() < 2 {
            continue;
        }
        match m.get("role").and_then(|r| r.as_str()) {
            Some("inner") => inner.push(g),
            _ => outer.push(g),
        }
    }
    let polys = assemble_areas(&outer, &inner);
    if polys.is_empty() { OsmGeom::None } else { OsmGeom::Area(polys) }
}

fn same(a: Pt, b: Pt) -> bool {
    (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9
}

/// Joins member ways of either direction into closed rings (open, without
/// the repeated first point). Pieces that do not close are dropped.
fn join_rings(ways: &[Vec<Pt>]) -> Vec<Vec<Pt>> {
    let mut pool: Vec<Vec<Pt>> = ways.iter().filter(|w| w.len() >= 2).cloned().collect();
    let mut rings = Vec::new();
    while let Some(mut cur) = pool.pop() {
        loop {
            if cur.len() >= 4 && same(cur[0], *cur.last().unwrap()) {
                cur.pop();
                rings.push(cur);
                break;
            }
            let end = *cur.last().unwrap();
            let Some(i) = pool.iter().position(|w| same(w[0], end) || same(*w.last().unwrap(), end)) else {
                break;
            };
            let mut next = pool.swap_remove(i);
            if !same(next[0], end) {
                next.reverse();
            }
            cur.extend_from_slice(&next[1..]);
        }
    }
    rings
}

/// Joins outer and inner ways into rings and puts each inner ring in the
/// smallest outer ring that contains it. Exteriors come out
/// counter-clockwise, holes clockwise. Unclosed pieces are dropped.
pub fn assemble_areas(outer: &[Vec<Pt>], inner: &[Vec<Pt>]) -> Vec<Polygon> {
    let outers = join_rings(outer);
    let inners = join_rings(inner);
    let mut polys: Vec<Polygon> = outers
        .into_iter()
        .map(|mut r| {
            if signed_area(&r) < 0.0 {
                r.reverse();
            }
            vec![r]
        })
        .collect();
    for mut h in inners {
        if signed_area(&h) > 0.0 {
            h.reverse();
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bbox_parse_and_limits() {
        let b = BBox::parse("18.80,59.30,18.95,59.38").unwrap();
        assert_eq!(b, BBox { west: 18.8, south: 59.3, east: 18.95, north: 59.38 });
        assert_eq!(b.chunks().len(), 1);
        assert!(BBox::parse("10,50,12,51").is_err());
        assert!(BBox::parse("10,50,11").is_err());
        assert!(BBox::parse("a,b,c,d").is_err());
        let big = BBox::parse("10,50,11.4,51.2").unwrap();
        let ch = big.chunks();
        assert_eq!(ch.len(), 9);
        assert_eq!(ch.last().unwrap().east, 11.4);
        assert_eq!(ch.last().unwrap().north, 51.2);
    }

    #[test]
    fn query_has_all_parts() {
        let q = query(&BBox { west: 18.8, south: 59.3, east: 18.95, north: 59.38 });
        assert!(q.starts_with("[out:json]"));
        assert!(q.contains("nwr[\"seamark:type\"](59.3000000,18.8000000,59.3800000,18.9500000);"));
        assert!(q.contains("natural\"=\"coastline"));
        assert!(q.contains("out geom;"));
    }

    #[test]
    fn parse_elements() {
        let body = r#"{"version":0.6,"elements":[
          {"type":"node","id":1,"lat":59.3,"lon":18.9,"tags":{"seamark:type":"buoy_lateral"}},
          {"type":"way","id":2,"nodes":[1,2,3],"geometry":[{"lat":59.0,"lon":18.0},{"lat":59.1,"lon":18.1},{"lat":59.0,"lon":18.2}],"tags":{"natural":"coastline"}},
          {"type":"relation","id":3,"tags":{"type":"multipolygon","seamark:type":"restricted_area"},"members":[
            {"type":"way","ref":10,"role":"outer","geometry":[{"lat":0,"lon":0},{"lat":0,"lon":1},{"lat":1,"lon":1}]},
            {"type":"way","ref":11,"role":"outer","geometry":[{"lat":1,"lon":1},{"lat":1,"lon":0},{"lat":0,"lon":0}]},
            {"type":"way","ref":12,"role":"inner","geometry":[{"lat":0.2,"lon":0.2},{"lat":0.4,"lon":0.2},{"lat":0.4,"lon":0.4},{"lat":0.2,"lon":0.2}]}
          ]}
        ]}"#;
        let els = parse(body).unwrap();
        assert_eq!(els.len(), 3);
        assert_eq!(els[0].geom, OsmGeom::Point([18.9, 59.3]));
        assert!(matches!(&els[1].geom, OsmGeom::Line(l) if l.len() == 3));
        let OsmGeom::Area(p) = &els[2].geom else { panic!() };
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].len(), 2);
        assert!(signed_area(&p[0][0]) > 0.0 && signed_area(&p[0][1]) < 0.0);
    }

    #[test]
    fn rings_from_ways_of_mixed_direction() {
        let a = vec![[0.0, 0.0], [1.0, 0.0]];
        let b = vec![[1.0, 1.0], [1.0, 0.0]]; // reversed
        let c = vec![[1.0, 1.0], [0.0, 1.0], [0.0, 0.0]];
        let r = join_rings(&[a, b, c]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].len(), 4);
        let p = assemble_areas(&[vec![[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [0.0, 0.0]]], &[]);
        assert!(signed_area(&p[0][0]) > 0.0);
        assert!(join_rings(&[vec![[0.0, 0.0], [1.0, 0.0]]]).is_empty());
    }

    #[test]
    fn detects_runtime_error() {
        let b = r#"{"elements":[],"remark":"runtime error: Query timed out in \"query\""}"#;
        assert!(overpass_error(b).is_some());
        assert!(overpass_error(r#"{"elements":[]}"#).is_none());
    }
}
