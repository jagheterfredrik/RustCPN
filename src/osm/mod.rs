//! Chart data from OpenStreetMap / OpenSeaMap: downloads seamarks and
//! coastline for a bounding box from the Overpass API and writes them as
//! S-57-style vector tiles in an MBTiles file the viewer can open.
//!
//!   rustcpn fetch --bbox LON0,LAT0,LON1,LAT1 [--out data/osm.mbtiles] [--no-gzip]
//!
//! Tiles are written at z14 (everything) and z10 (land, coastline, major
//! lights and place names). Land comes from the coastline (see [`coast`]);
//! there are no depth areas, as OSM has none.

pub mod coast;
pub mod geom;
pub mod mbtiles;
pub mod mvt_enc;
pub mod overpass;
pub mod s57map;
pub mod tiler;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use geom::Rect;
use overpass::{BBox, Element, OsmGeom, OsmType};
use s57map::{Feature, Geom, MapStats};

pub const DETAIL_ZOOM: u8 = 14;
pub const OVERVIEW_ZOOM: u8 = 10;

/// Synthetic ids for features made from several OSM ways (land, coast).
const SYNTH_LAND: u64 = 3 << 6;
const SYNTH_COAST: u64 = (3 << 6) | 1;

pub struct Options {
    pub bbox: BBox,
    pub out: PathBuf,
    pub gzip: bool,
}

/// What a run produced.
#[derive(Debug, Default)]
pub struct Stats {
    pub elements: usize,
    pub features_per_layer: BTreeMap<String, usize>,
    pub tiles_per_zoom: BTreeMap<u8, usize>,
    pub bytes: u64,
    pub map: MapStats,
}

fn usage() -> &'static str {
    "usage: rustcpn fetch --bbox LON0,LAT0,LON1,LAT1 [--out PATH] [--no-gzip]\n\
     Downloads OpenStreetMap seamarks and coastline (at most 1.5° × 1.5°) from the Overpass API\n\
     and writes S-57-style vector tiles (default: data/osm.mbtiles)."
}

/// `rustcpn fetch …` (the arguments after `fetch`; a leading `fetch` is
/// skipped too).
pub fn run_cli(args: &[String]) -> anyhow::Result<()> {
    let mut it = args.iter().skip_while(|a| *a == "fetch");
    let mut bbox = None;
    let mut out = PathBuf::from("data/osm.mbtiles");
    let mut gzip = true;
    while let Some(a) = it.next() {
        let mut val = || it.next().ok_or_else(|| anyhow::anyhow!("{a} needs a value\n{}", usage()));
        match a.as_str() {
            "--bbox" => bbox = Some(BBox::parse(val()?)?),
            "--out" => out = PathBuf::from(val()?),
            "--no-gzip" => gzip = false,
            "-h" | "--help" => {
                println!("{}", usage());
                return Ok(());
            }
            other => anyhow::bail!("unknown argument '{other}'\n{}", usage()),
        }
    }
    let bbox = bbox.ok_or_else(|| anyhow::anyhow!("--bbox is required\n{}", usage()))?;
    let t = Instant::now();
    let stats = fetch_to_mbtiles(&Options { bbox, out: out.clone(), gzip })?;
    eprintln!("fetch: {} OSM elements", stats.elements);
    eprintln!("fetch: features per layer:");
    for (l, n) in &stats.features_per_layer {
        eprintln!("fetch:   {l:<16} {n}");
    }
    if !stats.map.unknown_types.is_empty() {
        let total: usize = stats.map.unknown_types.values().sum();
        eprintln!("fetch: skipped {total} elements with unmapped seamark:type:");
        for (t, n) in &stats.map.unknown_types {
            eprintln!("fetch:   {t:<28} {n}");
        }
    }
    if !stats.map.unknown_values.is_empty() {
        let total: usize = stats.map.unknown_values.values().sum();
        eprintln!("fetch: {total} attribute values not understood (most common first):");
        let mut v: Vec<_> = stats.map.unknown_values.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1));
        for (k, n) in v.iter().take(15) {
            eprintln!("fetch:   {k:<40} {n}");
        }
    }
    if !stats.map.no_geometry.is_empty() {
        eprintln!("fetch: elements without geometry usable for their class: {:?}", stats.map.no_geometry);
    }
    for (z, n) in &stats.tiles_per_zoom {
        eprintln!("fetch: z{z}: {n} tiles");
    }
    eprintln!("fetch: wrote {} ({:.1} kB) in {:.1} s", out.display(), stats.bytes as f64 / 1024.0, t.elapsed().as_secs_f64());
    Ok(())
}

/// Downloads the box and writes the MBTiles file.
pub fn fetch_to_mbtiles(o: &Options) -> anyhow::Result<Stats> {
    o.bbox.validate()?;
    let elements = overpass::fetch(&o.bbox)?;
    eprintln!("fetch: building features");
    write_mbtiles(&elements, &o.bbox, &o.out, o.gzip)
}

/// Turns elements into features and writes them as tiles to `out`
/// (creating its folder).
pub fn write_mbtiles(elements: &[Element], bbox: &BBox, out: &Path, gzip: bool) -> anyhow::Result<Stats> {
    let (features, map) = build_features(elements, bbox);
    let mut stats = Stats { elements: elements.len(), map, ..Default::default() };
    let mut layers: BTreeMap<String, (u8, u8, BTreeSet<String>)> = BTreeMap::new();
    for f in &features {
        *stats.features_per_layer.entry(f.layer.clone()).or_default() += 1;
        let e = layers.entry(f.layer.clone()).or_insert((DETAIL_ZOOM, DETAIL_ZOOM, BTreeSet::new()));
        if f.overview {
            e.0 = OVERVIEW_ZOOM;
        }
        e.2.extend(f.attrs.iter().map(|(k, _)| k.to_string()));
    }
    eprintln!("fetch: cutting {} features into tiles", features.len());
    let tiles = tiler::make_tiles(&features, &[OVERVIEW_ZOOM, DETAIL_ZOOM], OVERVIEW_ZOOM);
    for &(z, _, _) in tiles.keys() {
        *stats.tiles_per_zoom.entry(z).or_default() += 1;
    }
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let meta = mbtiles::Meta {
        name: "OpenStreetMap seamarks",
        description: "OpenSeaMap seamarks and OSM coastline as S-57 object classes",
        bbox: *bbox,
        minzoom: OVERVIEW_ZOOM,
        maxzoom: DETAIL_ZOOM,
        layers,
    };
    mbtiles::write(out, &tiles, &meta, gzip)?;
    stats.bytes = std::fs::metadata(out)?.len();
    Ok(stats)
}

/// All features for the box: land and coastline from `natural=coastline`,
/// the rest from the tag mapping.
pub fn build_features(elements: &[Element], bbox: &BBox) -> (Vec<Feature>, MapStats) {
    let rect = Rect { x0: bbox.west, y0: bbox.south, x1: bbox.east, y1: bbox.north };
    let coast_ways: Vec<Vec<geom::Pt>> = elements
        .iter()
        .filter(|e| e.osm_type == OsmType::Way && e.tag("natural") == Some("coastline"))
        .filter_map(|e| match &e.geom {
            OsmGeom::Line(l) => Some(l.clone()),
            _ => None,
        })
        .collect();
    let mut features = Vec::new();
    let land = coast::land_polygons(&coast_ways, &rect);
    if !land.is_empty() {
        features.push(Feature {
            layer: "LNDARE_POLYGON".into(),
            id: SYNTH_LAND,
            geom: Geom::Polygons(land),
            attrs: vec![],
            overview: true,
        });
    }
    let lines = coast::coast_lines(&coast_ways, &rect);
    if !lines.is_empty() {
        features.push(Feature { layer: "COALNE".into(), id: SYNTH_COAST, geom: Geom::Lines(lines), attrs: vec![], overview: true });
    }
    let mut stats = MapStats::default();
    for e in elements {
        if e.tag("natural") == Some("coastline") && e.tag("seamark:type").is_none() {
            continue;
        }
        for mut f in s57map::map_element(e, &mut stats) {
            f.overview |= s57map::overview_extra(&f);
            // Everything is cut to the box, like the land: ways reaching
            // out of it would otherwise run on past where land is known.
            match clip_to_box(f.geom, &rect) {
                Some(g) => f.geom = g,
                None => continue,
            }
            features.push(f);
        }
    }
    (features, stats)
}

fn clip_to_box(g: Geom, r: &Rect) -> Option<Geom> {
    match g {
        Geom::Point(p) => r.expand(1e-9).contains(p).then_some(Geom::Point(p)),
        Geom::Lines(ls) => {
            let out: Vec<_> = ls.iter().flat_map(|l| geom::clip_polyline(l, r)).map(|p| p.pts).collect();
            (!out.is_empty()).then_some(Geom::Lines(out))
        }
        Geom::Polygons(ps) => {
            let mut out = Vec::new();
            for p in ps {
                let ext = geom::clip_ring(&p[0], r);
                if ext.len() < 3 || geom::signed_area(&ext) == 0.0 {
                    continue;
                }
                let mut poly = vec![ext];
                poly.extend(p[1..].iter().map(|h| geom::clip_ring(h, r)).filter(|h| h.len() >= 3));
                out.push(poly);
            }
            (!out.is_empty()).then_some(Geom::Polygons(out))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn el(t: OsmType, id: i64, tags: &[(&str, &str)], geom: OsmGeom) -> Element {
        Element { osm_type: t, id, tags: tags.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<HashMap<_, _>>(), geom }
    }

    #[test]
    fn end_to_end_without_network() {
        let bbox = BBox { west: 18.80, south: 59.30, east: 18.95, north: 59.38 };
        // A shore across the box running west (land to the south), an
        // island, and a few marks.
        let els = vec![
            el(OsmType::Way, 1, &[("natural", "coastline")], OsmGeom::Line(vec![[19.0, 59.32], [18.87, 59.33], [18.7, 59.32]])),
            el(
                OsmType::Way,
                2,
                &[("natural", "coastline")],
                OsmGeom::Line(vec![[18.90, 59.36], [18.91, 59.36], [18.91, 59.37], [18.90, 59.37], [18.90, 59.36]]),
            ),
            el(
                OsmType::Node,
                3,
                &[
                    ("seamark:type", "buoy_cardinal"),
                    ("seamark:buoy_cardinal:category", "south"),
                    ("seamark:topmark:shape", "2 cones down"),
                ],
                OsmGeom::Point([18.85, 59.35]),
            ),
            el(
                OsmType::Node,
                4,
                &[("seamark:type", "light_major"), ("seamark:light:character", "Fl"), ("seamark:light:range", "15")],
                OsmGeom::Point([18.905, 59.365]),
            ),
            el(OsmType::Node, 5, &[("seamark:type", "buoy_lateral")], OsmGeom::Point([10.0, 50.0])),
            el(OsmType::Node, 6, &[("seamark:type", "mystery")], OsmGeom::Point([18.85, 59.35])),
            el(OsmType::Way, 7, &[("seamark:type", "cable_submarine")], OsmGeom::Line(vec![[18.5, 59.35], [18.9, 59.35]])),
        ];
        let (features, stats) = build_features(&els, &bbox);
        let layers: BTreeSet<&str> = features.iter().map(|f| f.layer.as_str()).collect();
        assert_eq!(layers, ["BOYCAR", "CBLSUB", "COALNE", "LIGHTS", "LNDARE_POLYGON", "TOPMAR"].into_iter().collect());
        let cable = features.iter().find(|f| f.layer == "CBLSUB").unwrap();
        assert_eq!(cable.geom, Geom::Lines(vec![vec![[18.8, 59.35], [18.9, 59.35]]]), "cut at the box edge");
        assert_eq!(stats.unknown_types.get("mystery"), Some(&1));
        let Geom::Polygons(land) = &features[0].geom else { panic!() };
        assert_eq!(land.len(), 2, "the shore and the island");

        let dir = std::env::temp_dir().join(format!("rustcpn-osm-test-{}", std::process::id()));
        let out = dir.join("sub/osm.mbtiles");
        let st = write_mbtiles(&els, &bbox, &out, true).unwrap();
        assert!(st.tiles_per_zoom[&14] > 10);
        assert!(st.tiles_per_zoom[&10] >= 1);

        // Read back the way the viewer does.
        let levels = crate::tiles::find(&out).unwrap();
        assert_eq!(levels.iter().map(|l| l.0).collect::<Vec<_>>(), vec![10, 14]);
        let mut seen = BTreeSet::new();
        for (z, tiles) in &levels {
            for (_, _, data) in tiles {
                for l in crate::mvt::decode_tile(&data.read().unwrap()).unwrap() {
                    if *z == 10 {
                        assert!(["LNDARE_POLYGON", "COALNE", "LIGHTS"].contains(&l.name.as_str()), "{} on z10", l.name);
                    }
                    seen.insert(l.name);
                }
            }
        }
        assert!(seen.contains("BOYCAR") && seen.contains("TOPMAR") && seen.contains("LNDARE_POLYGON"));
        let db = rusqlite::Connection::open(&out).unwrap();
        let attr: String = db.query_row("SELECT value FROM metadata WHERE name='attribution'", [], |r| r.get(0)).unwrap();
        assert_eq!(attr, mbtiles::ATTRIBUTION);
        drop(db);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cli_errors() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(run_cli(&s(&["fetch"])).is_err());
        assert!(run_cli(&s(&["fetch", "--bbox", "10,50,13,52"])).unwrap_err().to_string().contains("1.5"));
        assert!(run_cli(&s(&["fetch", "--bogus"])).is_err());
        assert!(run_cli(&s(&["--help"])).is_ok());
    }
}
