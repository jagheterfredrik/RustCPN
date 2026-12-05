//! What a chart object is, in words: its class, name and the attributes a
//! skipper cares about (depths, clearances, light characteristics,
//! restrictions). Used by "What's here?" on desktop and the pin sheet on the
//! phone, and by the chart key.

use crate::mvt::{Feature, GeomType};
use crate::scene::Hit;

/// One object, described.
pub struct Info {
    /// "Lateral buoy, port (red)", "Depth area".
    pub title: String,
    /// The object's own name, if charted.
    pub name: Option<String>,
    /// Details, one per line: "Depth 3–6 m", "Light Fl(2) G 6s".
    pub lines: Vec<String>,
    /// The S-57 class (layer name without its geometry suffix), for the key.
    pub class: String,
    /// The sprite the chart draws for it, if the style has one.
    pub icon: Option<String>,
    /// Where it is (a point object's position, else the point asked).
    pub at: [f64; 2],
    /// Point objects (buoys, lights, rocks) can be tapped on their own.
    pub point: bool,
}

/// Attributes that are portrayal hints or bookkeeping, never shown.
const HIDDEN: &[&str] = &[
    "COUNTRY_CODE",
    "PRIO",
    "RENDER_GROUP",
    "TEXT",
    "LNAM",
    "clustered",
    "point_count",
    "point_count_abbreviated",
    "sqrt_point_count",
    "HAS_TOPMARK",
    "COLOUR_TEXT",
    "MASTER",
    "TYPE",
    "OBJNAM",
    "LIGHTS_TEXT",
    "COLPAT",
    "SCAMIN",
    "RCID",
    "FIDN",
    "FIDS",
    "AGEN",
    "PRIM",
    "GRUP",
    "OBJL",
    "RVER",
    "AGENCY",
];

/// The class a layer holds: the layer name without "_POINT", "_LINE" and
/// similar suffixes.
pub fn class_of(layer: &str) -> &str {
    for suf in ["_LINE_CUT", "_POINT", "_LINE", "_POLYGON", "_AREA", "_TEXT"] {
        if let Some(c) = layer.strip_suffix(suf) {
            return c;
        }
    }
    layer
}

/// A readable name for an S-57 class (or a tile layer named after one).
pub fn class_name(class: &str) -> Option<&'static str> {
    Some(match class {
        "ACHARE" => "Anchorage area",
        "ACHBRT" => "Anchor berth",
        "AIRARE" => "Airport",
        "BCNCAR" => "Cardinal beacon",
        "BCNISD" => "Isolated danger beacon",
        "BCNLAT" => "Lateral beacon",
        "BCNSAW" => "Safe water beacon",
        "BCNSPP" => "Special purpose beacon",
        "BEACONS" => "Beacon",
        "BERTHS" => "Berth",
        "BOYCAR" => "Cardinal buoy",
        "BOYINB" => "Installation buoy",
        "BOYISD" => "Isolated danger buoy",
        "BOYLAT" => "Lateral buoy",
        "BOYSAW" => "Safe water buoy",
        "BOYSPP" => "Special purpose buoy",
        "BOYS" => "Buoy",
        "BRIDGE" => "Bridge",
        "BUAARE" => "Built-up area",
        "BUISGL" => "Building",
        "CANALS" => "Canal",
        "CBLARE" => "Cable area",
        "CBLOHD" => "Overhead cable",
        "CBLSUB" => "Submarine cable",
        "COALNE" => "Coastline",
        "CRANES" => "Crane",
        "CTNARE" => "Caution area",
        "DAYMAR" => "Daymark",
        "DEPARE" => "Depth area",
        "DEPCNT" => "Depth contour",
        "DMPGRD" => "Dumping ground",
        "DRGARE" => "Dredged area",
        "DYKCON" => "Dyke",
        "FAIRWY" => "Fairway",
        "FERYRT" => "Ferry route",
        "FOGSIG" => "Fog signal",
        "FSHFAC" => "Fishing facility",
        "GATCON" => "Gate",
        "HRBFAC" => "Harbour facility",
        "HULKES" => "Hulk",
        "LAKARE" => "Lake",
        "LIGHTHOUSES" => "Lighthouse",
        "LIGHTS" => "Light",
        "LIGHT_SECTORS" => "Light sector",
        "LITFLT" => "Light float",
        "LITVES" => "Light vessel",
        "LNDARE" => "Land",
        "LNDMRK" => "Landmark",
        "LNDRGN" => "Land region",
        "LOCMAG" => "Local magnetic anomaly",
        "LOGPON" => "Log pond",
        "LOKBSN" => "Lock basin",
        "MARCUL" => "Marine farm",
        "MIPARE" => "Military practice area",
        "MORFAC" => "Mooring",
        "NAVLNE" => "Navigation line",
        "OBSTRN" => "Obstruction",
        "OFSPLF" => "Offshore platform",
        "OSPARE" => "Offshore production area",
        "PILBOP" => "Pilot boarding place",
        "PILPNT" => "Pile",
        "PIPARE" => "Pipeline area",
        "PIPOHD" => "Overhead pipeline",
        "PIPSOL" => "Pipeline",
        "PONTON" => "Pontoon",
        "PRCARE" => "Precautionary area",
        "RAILWY" => "Railway",
        "RDOCAL" => "Radio calling-in point",
        "RDOSTA" => "Radio station",
        "RECTRC" => "Recommended track",
        "RESARE" => "Restricted area",
        "RIVERS" => "River",
        "ROADWY" => "Road",
        "RTPBCN" => "Radar transponder beacon",
        "RUNWAY" => "Runway",
        "SBDARE" => "Seabed",
        "SEAARE" => "Sea area",
        "SILTNK" => "Silo or tank",
        "SLCONS" => "Shoreline construction",
        "SMCFAC" => "Small craft facility",
        "SOUNDG" => "Sounding",
        "SWPARE" => "Swept area",
        "TOPMAR" => "Topmark",
        "TSEZNE" => "Traffic separation zone",
        "TSSBND" => "Traffic separation boundary",
        "TSSLPT" => "Traffic lane",
        "TUNNEL" => "Tunnel",
        "TWRTPT" => "Two-way route",
        "UNSARE" => "Unsurveyed area",
        "UWTROC" => "Rock",
        "VEGATN" => "Vegetation",
        "WATTUR" => "Water turbulence",
        "WRECKS" => "Wreck",
        _ => return None,
    })
}

/// Objects at a point worth listing, described, without repeats (an area
/// and its outline layer say the same thing). Coastline, chart bounds and
/// light-sector rays are left out.
pub fn describe_hits(hits: &[Hit], symbols: Option<&Symbols>) -> Vec<Info> {
    let mut out: Vec<Info> = Vec::new();
    for h in hits {
        let Some(mut i) = describe(&h.layer, &h.feature) else { continue };
        i.icon = symbols.and_then(|s| s.icon_for(&h.layer, &h.feature));
        i.at = h.at;
        i.point =
            h.feature.geom_type == GeomType::Point && !matches!(i.class.as_str(), "SOUNDG" | "LNDRGN" | "SEAARE" | "LNDARE" | "BUISGL");
        if out.iter().any(|o| o.title == i.title && o.name == i.name && o.lines == i.lines) {
            continue;
        }
        out.push(i);
    }
    // A buoy or beacon already gives its light: drop the separate light.
    if out.iter().any(|i| i.class != "LIGHTS" && i.lines.iter().any(|l| l.starts_with("Light "))) {
        out.retain(|i| i.class != "LIGHTS");
    }
    out
}

/// Describes one feature of tile layer `layer`; `None` for things not worth
/// a line (outlines, bounds, rays).
pub fn describe(layer: &str, f: &Feature) -> Option<Info> {
    let class = class_of(layer);
    if matches!(class, "HG_BOUNDS" | "COALNE" | "M_COVR" | "M_QUAL" | "M_NPUB" | "M_NSYS")
        || layer.ends_with("_LINE_CUT")
        || (class == "LIGHT_SECTORS" && f.str("TYPE") == Some("ray"))
        || f.props.get("clustered").is_some()
    {
        return None;
    }
    let mut lines: Vec<String> = Vec::new();
    let mut used: Vec<&str> = Vec::new();
    let mut add = |l: String, keys: &[&'static str], used: &mut Vec<&str>| {
        lines.push(l);
        used.extend_from_slice(keys);
    };
    let base = class_name(class).map(str::to_string).unwrap_or_else(|| class.to_string());
    let colours = list(f, "COLOUR");
    let mut title = base.clone();

    match class {
        "BOYS" | "BEACONS" | "BOYLAT" | "BOYCAR" | "BOYSAW" | "BOYSPP" | "BOYISD" | "BCNLAT" | "BCNCAR" | "BCNSPP" | "BCNISD"
        | "BCNSAW" | "TOPMAR" => {
            let what = if class.starts_with("BOY") {
                "buoy"
            } else if class == "TOPMAR" {
                "topmark"
            } else {
                "beacon"
            };
            if let Some(kind) = mark_kind(&colours) {
                title = format!("{kind} {what}");
            }
            let shape = f.num("BOYSHP").and_then(|s| boy_shape(s as i64)).or(f.num("BCNSHP").and_then(|s| bcn_shape(s as i64)));
            let col = colour_words(&colours);
            match (shape, col.is_empty()) {
                (Some(s), false) => add(format!("{s}, {col}"), &["BOYSHP", "BCNSHP", "COLOUR"], &mut used),
                (Some(s), true) => add(s.to_string(), &["BOYSHP", "BCNSHP", "COLOUR"], &mut used),
                (None, false) => add(col, &["COLOUR"], &mut used),
                _ => {}
            }
            if let Some(t) = f.num("TOPSHP").and_then(|s| top_shape(s as i64)) {
                add(format!("Topmark: {t}"), &["TOPSHP"], &mut used);
            }
        }
        "LIGHTS" => {
            if list(f, "CATLIT").contains(&6) {
                title = "Air obstruction light".into();
            } else if list(f, "CATLIT").contains(&8) {
                title = "Floodlight".into();
            } else if list(f, "CATLIT").contains(&4) {
                title = "Leading light".into();
            }
            used.push("CATLIT");
        }
        "LIGHT_SECTORS" => {
            let col = colour_words(&colours);
            if !col.is_empty() {
                title = format!("Light sector, {col}");
            }
            used.push("COLOUR");
        }
        "UWTROC" => {
            title = match f.num("WATLEV").map(|v| v as i64) {
                Some(3) => "Rock, always under water".into(),
                Some(4) => "Rock, covers and uncovers".into(),
                Some(5) => "Rock, awash".into(),
                Some(2) => "Rock, always dry".into(),
                _ => base.clone(),
            };
            used.push("WATLEV");
        }
        "WRECKS" => {
            if let Some(t) = f.num("CATWRK").map(|v| v as i64).or(f.list_first("CATWRK")).and_then(|c| {
                Some(match c {
                    1 => "Wreck, not dangerous",
                    2 => "Wreck, dangerous",
                    3 => "Wreck remains",
                    4 => "Wreck, mast showing",
                    5 => "Wreck, hull showing",
                    _ => return None,
                })
            }) {
                title = t.into();
            }
            used.push("CATWRK");
        }
        "OBSTRN" => {
            if let Some(t) = f.num("CATOBS").map(|v| v as i64).or(f.list_first("CATOBS")).and_then(|c| {
                Some(match c {
                    1 => "Snag or stump",
                    6 => "Foul area",
                    7 => "Foul ground",
                    8 => "Ice boom",
                    10 => "Boom",
                    _ => return None,
                })
            }) {
                title = t.into();
            }
            used.push("CATOBS");
        }
        "BRIDGE" => {
            let cats = list(f, "CATBRG");
            let kinds: Vec<&str> = cats
                .iter()
                .filter_map(|c| {
                    Some(match c {
                        1 => "fixed",
                        2 => "opening",
                        3 => "swing",
                        4 => "lifting",
                        5 => "bascule",
                        6 => "pontoon",
                        7 => "drawbridge",
                        9 => "footbridge",
                        10 => "viaduct",
                        12 => "suspension",
                        _ => return None,
                    })
                })
                .collect();
            if !kinds.is_empty() {
                title = format!("Bridge, {}", kinds.join(", "));
            }
            used.push("CATBRG");
        }
        "CBLOHD" | "CBLSUB" => {
            if let Some(k) = f.num("CATCBL").map(|v| v as i64).and_then(|c| {
                Some(match c {
                    1 => "power line",
                    3 => "transmission line",
                    4 => "telephone",
                    5 => "telegraph",
                    6 => "mooring cable",
                    _ => return None,
                })
            }) {
                title = format!("{base}, {k}");
            }
            used.push("CATCBL");
        }
        "SLCONS" => {
            if let Some(k) = f.num("CATSLC").map(|v| v as i64).and_then(|c| {
                Some(match c {
                    1 => "Breakwater",
                    2 => "Groyne",
                    3 => "Mole",
                    4 => "Pier or jetty",
                    6 => "Wharf",
                    10 => "Sea wall",
                    11 => "Landing steps",
                    12 => "Ramp",
                    13 => "Slipway",
                    14 => "Fender",
                    _ => return None,
                })
            }) {
                title = k.into();
            }
            used.push("CATSLC");
        }
        "MORFAC" => {
            if let Some(k) = f.num("CATMOR").map(|v| v as i64).and_then(|c| {
                Some(match c {
                    1 => "Dolphin",
                    2 => "Deviation dolphin",
                    3 => "Bollard",
                    4 => "Tie-up wall",
                    5 => "Post or pile",
                    6 => "Mooring chain",
                    7 => "Mooring buoy",
                    _ => return None,
                })
            }) {
                title = k.into();
            }
            used.push("CATMOR");
        }
        "LNDMRK" => {
            let k: Vec<&str> = list(f, "CATLMK")
                .iter()
                .filter_map(|c| {
                    Some(match c {
                        1 => "cairn",
                        3 => "chimney",
                        4 => "dish aerial",
                        5 => "flagstaff",
                        7 => "mast",
                        9 => "monument",
                        14 => "cross",
                        17 => "tower",
                        18 => "windmill",
                        19 => "wind turbine",
                        20 => "spire",
                        21 => "boulder",
                        _ => return None,
                    })
                })
                .collect();
            if !k.is_empty() {
                title = format!("Landmark, {}", k.join(", "));
            }
            used.extend(["CATLMK", "FUNCTN", "COLOUR"]);
        }
        "NAVLNE" => {
            if let Some(k) = f.num("CATNAV").map(|v| v as i64).and_then(|c| {
                Some(match c {
                    1 => "Clearing line",
                    2 => "Transit line",
                    3 => "Leading line",
                    _ => return None,
                })
            }) {
                title = k.into();
            }
            used.push("CATNAV");
        }
        "RESARE" => {
            let k: Vec<&str> = list(f, "CATREA")
                .iter()
                .filter_map(|c| {
                    Some(match c {
                        1 => "offshore safety zone",
                        4 => "nature reserve",
                        5 => "bird sanctuary",
                        6 => "game reserve",
                        7 => "seal sanctuary",
                        8 => "degaussing range",
                        9 => "military area",
                        14 => "minefield",
                        22 => "fish sanctuary",
                        _ => return None,
                    })
                })
                .collect();
            if !k.is_empty() {
                title = format!("Restricted area, {}", k.join(", "));
            }
            used.push("CATREA");
        }
        "ACHARE" => used.push("CATACH"),
        "FERYRT" => {
            if f.num("CATFRY") == Some(2.0) {
                title = "Ferry route, cable ferry".into();
            }
            used.push("CATFRY");
        }
        _ => {}
    }

    // Light characteristics: ready-made text if the chart has it, else
    // composed from the light's own attributes.
    if let Some(t) = f.str("LIGHTS_TEXT").filter(|t| !t.trim().is_empty()) {
        add(format!("Light {}", t.replace('\n', ", ")), &[], &mut used);
    } else if let Some(t) = light_text(f) {
        add(format!("Light {t}"), &["LITCHR", "SIGGRP", "SIGPER", "COLOUR", "HEIGHT", "VALNMR"], &mut used);
    }
    if let (Some(a), Some(b)) = (f.num("SECTR1"), f.num("SECTR2")) {
        add(format!("Sector {}°–{}° (from seaward)", trim(a), trim(b)), &["SECTR1", "SECTR2"], &mut used);
    }
    if list(f, "STATUS").contains(&2) {
        add("Occasional".into(), &["STATUS"], &mut used);
    }

    // Depths and heights.
    let m = |v: f64| trim(v);
    match (f.num("DRVAL1"), f.num("DRVAL2")) {
        (Some(a), Some(b)) => add(format!("Depth {}–{} m", m(a), m(b)), &["DRVAL1", "DRVAL2"], &mut used),
        (Some(a), None) => add(format!("Depth {} m or more", m(a)), &["DRVAL1"], &mut used),
        _ => {}
    }
    if let Some(v) = f.num("VALSOU") {
        add(format!("Depth over it {} m", m(v)), &["VALSOU"], &mut used);
    }
    if class == "SOUNDG"
        && let Some(v) = f.num("ZVALUE").or(f.num("DEPTH"))
    {
        add(format!("Depth {} m", m(v)), &["ZVALUE", "DEPTH"], &mut used);
    }
    if let Some(v) = f.num("VALDCO") {
        add(format!("{} m contour", m(v)), &["VALDCO"], &mut used);
    }
    if let Some(v) = f.num("VERCLR") {
        add(format!("Vertical clearance {} m", m(v)), &["VERCLR"], &mut used);
    }
    if let Some(v) = f.num("VERCCL") {
        add(format!("Clearance closed {} m", m(v)), &["VERCCL"], &mut used);
    }
    if let Some(v) = f.num("VERCOP") {
        add(format!("Clearance open {} m", m(v)), &["VERCOP"], &mut used);
    }
    if let Some(v) = f.num("HORCLR") {
        add(format!("Horizontal clearance {} m", m(v)), &["HORCLR"], &mut used);
    }
    if let Some(v) = f.num("HEIGHT") {
        add(format!("Height {} m", m(v)), &["HEIGHT"], &mut used);
    }
    if let Some(v) = f.num("VALNMR") {
        add(format!("Range {} nm", m(v)), &["VALNMR"], &mut used);
    }
    if let Some(v) = f.num("ORIENT") {
        add(format!("Direction {}°", m(v)), &["ORIENT"], &mut used);
    }
    if let Some(v) = f.str("MAX_SPEED").map(str::to_string).or(f.num("MAX_SPEED").map(m)) {
        add(format!("Speed limit {v} kn"), &["MAX_SPEED"], &mut used);
    }
    if let Some(t) = f.num("TRAFIC").map(|v| v as i64).and_then(|c| {
        Some(match c {
            1 => "Inbound",
            2 => "Outbound",
            3 => "One-way",
            4 => "Two-way",
            _ => return None,
        })
    }) {
        add(t.into(), &["TRAFIC"], &mut used);
    }
    if f.num("CATTRK") == Some(1.0) {
        add("Based on fixed marks".into(), &["CATTRK"], &mut used);
    }
    used.push("CATTRK");
    let restr: Vec<&str> = list(f, "RESTRN").iter().filter_map(|&c| restriction(c)).collect();
    if !restr.is_empty() {
        add(restr.join(", "), &["RESTRN"], &mut used);
    }
    used.push("RESTRN");
    if let Some(t) = f.str("INFORM").or(f.str("NINFOM")) {
        add(t.to_string(), &["INFORM", "NINFOM"], &mut used);
    }
    if let Some(p) = period(f) {
        add(p, &["PERSTADAY", "PERSTAMONTH", "PERENDDAY", "PERENDMONTH"], &mut used);
    }
    if let Some(d) = f.str("DATEND").filter(|d| d.len() == 8) {
        add(format!("Until {}-{}-{}", &d[..4], &d[4..6], &d[6..]), &["DATEND"], &mut used);
    }
    if let Some(d) = f.str("SORDAT") {
        add(format!("Surveyed {}", &d[..d.len().min(4)]), &["SORDAT"], &mut used);
    }
    if let Some(v) = f.list_first("COMCHA") {
        add(format!("VHF channel {v}"), &["COMCHA"], &mut used);
    }
    if class == "SBDARE"
        && let Some(t) = f.str("TEXT")
    {
        add(format!("Bottom: {}", seabed(t)), &[], &mut used);
    }

    // Anything else the chart says, as it says it.
    let mut rest: Vec<String> = f
        .props
        .iter()
        .filter(|(k, _)| !HIDDEN.contains(&k.as_str()) && !used.contains(&k.as_str()))
        .filter_map(|(k, v)| {
            let s = match v {
                crate::mvt::Value::Str(s) => s.clone(),
                crate::mvt::Value::Num(n) => trim(*n),
                crate::mvt::Value::Bool(b) => b.to_string(),
            };
            (!s.is_empty() && s != "[]").then(|| format!("{k}: {s}"))
        })
        .collect();
    rest.sort();
    lines.extend(rest);

    let name = f.str("OBJNAM").or(f.str("NOBJNM")).map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
    // A bare area with nothing to say adds noise (built-up area, land).
    if lines.is_empty() && name.is_none() && f.geom_type == GeomType::Polygon && matches!(class, "LNDARE" | "BUAARE" | "VEGATN") {
        return None;
    }
    Some(Info { title, name, lines, class: class.to_string(), icon: None, at: [0.0; 2], point: false })
}

/// "1.5" → "1.5", "3.0" → "3".
fn trim(v: f64) -> String {
    if v.fract() == 0.0 { format!("{v:.0}") } else { format!("{}", (v * 10.0).round() / 10.0) }
}

/// S-57 list attribute ("[2,6]" or a single number) as numbers.
fn list(f: &Feature, key: &str) -> Vec<i64> {
    match f.props.get(key) {
        Some(crate::mvt::Value::Num(n)) => vec![*n as i64],
        Some(crate::mvt::Value::Str(s)) => {
            s.trim_matches(|c| c == '[' || c == ']').split(',').filter_map(|p| p.trim().parse().ok()).collect()
        }
        _ => Vec::new(),
    }
}

fn colour(c: i64) -> Option<(&'static str, &'static str)> {
    Some(match c {
        1 => ("white", "W"),
        2 => ("black", "B"),
        3 => ("red", "R"),
        4 => ("green", "G"),
        5 => ("blue", "Bu"),
        6 => ("yellow", "Y"),
        7 => ("grey", "Gy"),
        8 => ("brown", "Bn"),
        9 => ("amber", "Am"),
        10 => ("violet", "Vi"),
        11 => ("orange", "Or"),
        12 => ("magenta", "M"),
        13 => ("pink", "Pk"),
        _ => return None,
    })
}

fn colour_words(cs: &[i64]) -> String {
    cs.iter().filter_map(|&c| colour(c).map(|c| c.0)).collect::<Vec<_>>().join("-")
}

/// The IALA meaning of a mark from its colours (region A: red is port).
fn mark_kind(cs: &[i64]) -> Option<&'static str> {
    Some(match cs {
        [3] => "Port lateral",
        [4] => "Starboard lateral",
        [2, 6] => "North cardinal",
        [6, 2] => "South cardinal",
        [2, 6, 2] => "East cardinal",
        [6, 2, 6] => "West cardinal",
        [2, 3, 2] => "Isolated danger",
        [3, 1] | [1, 3] => "Safe water",
        [6] => "Special",
        [3, 4, 3] => "Preferred channel to starboard",
        [4, 3, 4] => "Preferred channel to port",
        _ => return None,
    })
}

fn boy_shape(s: i64) -> Option<&'static str> {
    Some(match s {
        1 => "Conical",
        2 => "Can",
        3 => "Spherical",
        4 => "Pillar",
        5 => "Spar",
        6 => "Barrel",
        7 => "Super-buoy",
        8 => "Ice buoy",
        _ => return None,
    })
}

fn bcn_shape(s: i64) -> Option<&'static str> {
    Some(match s {
        1 => "Stake or pole",
        2 => "Withy",
        3 => "Tower",
        4 => "Lattice",
        5 => "Pile",
        6 => "Cairn",
        7 => "Buoyant",
        _ => return None,
    })
}

fn top_shape(s: i64) -> Option<&'static str> {
    Some(match s {
        1 => "cone up",
        2 => "cone down",
        3 => "sphere",
        4 => "two spheres",
        5 => "cylinder",
        6 => "board",
        7 => "x-shape",
        8 => "upright cross",
        10 => "two cones up (north)",
        11 => "two cones down (south)",
        12 => "two cones base to base (east)",
        13 => "two cones point to point (west)",
        14 => "besom up",
        15 => "besom down",
        _ => return None,
    })
}

fn restriction(c: i64) -> Option<&'static str> {
    Some(match c {
        1 => "No anchoring",
        2 => "Anchoring restricted",
        3 => "No fishing",
        4 => "Fishing restricted",
        5 => "No trawling",
        7 => "No entry",
        8 => "Entry restricted",
        9 => "No dredging",
        11 => "No diving",
        13 => "No wake",
        14 => "Area to be avoided",
        16 => "No discharging",
        27 => "Speed restricted",
        _ => return None,
    })
}

/// "Fl(2) WRG 6s 12m 9M" from LITCHR, SIGGRP, COLOUR, SIGPER, HEIGHT, VALNMR.
pub fn light_text(f: &Feature) -> Option<String> {
    let chr = match f.num("LITCHR")? as i64 {
        1 => "F",
        2 => "Fl",
        3 => "LFl",
        4 => "Q",
        5 => "VQ",
        6 => "UQ",
        7 => "Iso",
        8 => "Oc",
        9 => "IQ",
        10 => "IVQ",
        11 => "IUQ",
        12 => "Mo",
        13 => "FFl",
        14 => "FlLFl",
        15 => "OcFl",
        16 => "FLFl",
        25 => "Q+LFl",
        26 => "VQ+LFl",
        27 => "UQ+LFl",
        28 => "Al",
        _ => return None,
    };
    let mut s = chr.to_string();
    if let Some(g) = f.str("SIGGRP").map(str::trim).filter(|g| !g.is_empty() && *g != "(1)" && *g != "()") {
        s.push_str(g);
    }
    let cols: String = list(f, "COLOUR").iter().filter_map(|&c| colour(c).map(|c| c.1)).collect();
    if !cols.is_empty() {
        s.push(' ');
        s.push_str(&cols);
    }
    if let Some(p) = f.num("SIGPER") {
        s.push_str(&format!(" {}s", trim(p)));
    }
    if let Some(h) = f.num("HEIGHT") {
        s.push_str(&format!(" {}m", trim(h)));
    }
    if let Some(r) = f.num("VALNMR") {
        s.push_str(&format!(" {}M", trim(r)));
    }
    Some(s)
}

fn period(f: &Feature) -> Option<String> {
    const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let d = |day: &str, mon: &str| -> Option<String> {
        let m = f.num(mon)? as usize;
        let name = MON.get(m.checked_sub(1)?)?;
        Some(match f.num(day) {
            Some(dd) => format!("{} {name}", dd as i64),
            None => name.to_string(),
        })
    };
    Some(format!("{} – {}", d("PERSTADAY", "PERSTAMONTH")?, d("PERENDDAY", "PERENDMONTH")?))
}

/// Seabed abbreviations ("Cy", "fS") in words.
fn seabed(t: &str) -> String {
    let word = |s: &str| match s {
        "M" => "mud",
        "Cy" => "clay",
        "Si" => "silt",
        "S" => "sand",
        "St" => "stones",
        "G" => "gravel",
        "P" => "pebbles",
        "Cb" => "cobbles",
        "R" => "rock",
        "Co" => "coral",
        "Sh" => "shells",
        "Wd" => "weed",
        _ => "",
    };
    let (adj, rest) = match t.chars().next() {
        Some('f') if t.len() > 1 => ("fine ", &t[1..]),
        Some('m') if t.len() > 1 => ("medium ", &t[1..]),
        Some('c') if t.len() > 1 && t != "c" => ("coarse ", &t[1..]),
        _ => ("", t),
    };
    let w = word(rest);
    if w.is_empty() { t.to_string() } else { format!("{adj}{w}") }
}

/// The chart's own symbols for the identify list and the key: the sprite
/// the style draws for a feature, cut from the sprite sheet as an egui
/// texture (loaded on first use). Only Mapbox-style portrayals have them.
pub struct Symbols {
    portrayal: std::sync::Arc<crate::scene::Portrayal>,
    dir: Option<std::path::PathBuf>,
    /// Day and night sheets, once loaded (None inside if loading failed),
    /// with their pixels for trimming.
    tex: [Option<Option<(egui::TextureHandle, crate::sprites::SheetImage)>>; 2],
    /// Sprites' visible part (UV rect) per sheet, found on first use.
    trimmed: std::collections::HashMap<(bool, String), [f32; 4]>,
}

impl Symbols {
    pub fn new(portrayal: std::sync::Arc<crate::scene::Portrayal>, dir: Option<std::path::PathBuf>) -> Self {
        Symbols { portrayal, dir, tex: [None, None], trimmed: Default::default() }
    }

    /// The sprite name the style uses for `f` in tile layer `layer`.
    pub fn icon_for(&self, layer: &str, f: &Feature) -> Option<String> {
        let crate::scene::Portrayal::Mapbox(ic) = &*self.portrayal else { return None };
        let mut best: Option<(f32, String)> = None;
        // Prefer the sprite shown at harbour zoom (14–15).
        ic.style.hits(crate::mbstyle::Kind::Icon, layer, f, |h| {
            let miss = (h.zoom_range[0] - 14.5).max(0.0) + (14.5 - h.zoom_range[1]).max(0.0);
            if best.as_ref().is_none_or(|b| miss < b.0) {
                best = Some((miss, h.name.to_string()));
            }
        });
        best.map(|b| b.1).filter(|n| ic.sprites.icons.contains_key(n))
    }

    /// Paints sprite `name` centred in `rect`, scaled to fit. False if there
    /// is no such sprite or sheet.
    pub fn paint(&mut self, ctx: &egui::Context, p: &egui::Painter, rect: egui::Rect, name: &str, night: bool) -> bool {
        let crate::scene::Portrayal::Mapbox(ic) = &*self.portrayal else { return false };
        let Some(icon) = ic.sprites.icons.get(name).copied() else { return false };
        let t = night as usize;
        if self.tex[t].is_none() {
            let theme = if night { "night" } else { "light" };
            self.tex[t] = Some(self.dir.as_ref().and_then(|d| crate::sprites::load_sheet(d, theme, 2.0).ok()).map(|img| {
                let ci = egui::ColorImage::from_rgba_premultiplied([img.width as usize, img.height as usize], &img.rgba);
                (ctx.load_texture(format!("sprites-{theme}"), ci, egui::TextureOptions::LINEAR), img)
            }));
        }
        let Some(Some((tex, img))) = &self.tex[t] else { return false };
        if night && icon.uv_night == [0.0; 4] {
            return false;
        }
        let (full, size) = if night { (icon.uv_night, icon.size_night) } else { (icon.uv_day, icon.size_day) };
        // Sprites carry transparent margins (styles scale them down): fit
        // only the visible part.
        let uv = *self.trimmed.entry((night, name.to_string())).or_insert_with(|| visible(img, full));
        let size = [size[0] * (uv[2] - uv[0]) / (full[2] - full[0]).max(1e-6), size[1] * (uv[3] - uv[1]) / (full[3] - full[1]).max(1e-6)];
        let k = (rect.width() / size[0].max(1.0)).min(rect.height() / size[1].max(1.0)).min(3.0);
        let r = egui::Rect::from_center_size(rect.center(), egui::vec2(size[0] * k, size[1] * k));
        p.image(tex.id(), r, egui::Rect::from_min_max(egui::pos2(uv[0], uv[1]), egui::pos2(uv[2], uv[3])), egui::Color32::WHITE);
        true
    }
}

/// The UV rect of the visible (alpha > 0) pixels of `uv` in `img`.
fn visible(img: &crate::sprites::SheetImage, uv: [f32; 4]) -> [f32; 4] {
    let (w, h) = (img.width as f32, img.height as f32);
    let (x0, y0) = ((uv[0] * w) as u32, (uv[1] * h) as u32);
    let (x1, y1) = (((uv[2] * w) as u32).min(img.width), ((uv[3] * h) as u32).min(img.height));
    let (mut a, mut b) = ([u32::MAX; 2], [0u32; 2]);
    for y in y0..y1 {
        for x in x0..x1 {
            if img.rgba[((y * img.width + x) * 4 + 3) as usize] > 8 {
                a = [a[0].min(x), a[1].min(y)];
                b = [b[0].max(x + 1), b[1].max(y + 1)];
            }
        }
    }
    if a[0] == u32::MAX {
        return uv;
    }
    [a[0] as f32 / w, a[1] as f32 / h, b[0] as f32 / w, b[1] as f32 / h]
}

/// One line of the chart key: a kind of object in view, how many, and an
/// example for its symbol.
pub struct KeyEntry {
    pub title: String,
    pub icon: Option<String>,
    pub count: usize,
}

/// The kinds of object in the tiles sampled for the view, most common
/// first, those with a symbol before those without.
pub fn key_entries(found: &[(String, Feature)], symbols: &Symbols) -> Vec<KeyEntry> {
    let mut out: Vec<KeyEntry> = Vec::new();
    for (layer, f) in found {
        let Some(i) = describe(layer, f) else { continue };
        if matches!(i.class.as_str(), "SOUNDG" | "LNDRGN" | "SEAARE" | "BUISGL" | "ROADWY" | "RAILWY" | "LIGHTS" | "LNDARE") {
            continue;
        }
        match out.iter_mut().find(|e| e.title == i.title) {
            Some(e) => {
                e.count += 1;
                if e.icon.is_none() {
                    e.icon = symbols.icon_for(layer, f);
                }
            }
            None => out.push(KeyEntry { title: i.title, icon: symbols.icon_for(layer, f), count: 1 }),
        }
    }
    out.sort_by(|a, b| b.icon.is_some().cmp(&a.icon.is_some()).then(b.count.cmp(&a.count)).then(a.title.cmp(&b.title)));
    out
}

/// Paints one object at `at` (top left) within `width`: its symbol (when
/// `indent`, in a column on the left), its kind and name, and its details
/// below. Returns the height used.
#[allow(clippy::too_many_arguments)]
pub fn paint_info(
    ctx: &egui::Context,
    p: &egui::Painter,
    symbols: &mut Symbols,
    at: egui::Pos2,
    width: f32,
    info: &Info,
    colours: (egui::Color32, egui::Color32),
    night: bool,
    size: f32,
    indent: bool,
) -> f32 {
    let (ink, dim) = colours;
    let col = if indent { size * 2.0 } else { 0.0 };
    let mut icon_h: f32 = 0.0;
    if let (true, Some(n)) = (indent, &info.icon) {
        let r = egui::Rect::from_min_size(at, egui::vec2(col - 6.0, col - 6.0));
        if symbols.paint(ctx, p, r, n, night) {
            icon_h = r.height();
        }
    }
    let x = at.x + col;
    let w = (width - col).max(40.0);
    let title = match &info.name {
        Some(n) => format!("{} · {n}", info.title),
        None => info.title.clone(),
    };
    let g = p.layout(title, egui::FontId::proportional(size), ink, w);
    let th = g.size().y;
    p.galley(egui::pos2(x, at.y), g, ink);
    let mut h = th;
    if !info.lines.is_empty() {
        let g = p.layout(info.lines.join("\n"), egui::FontId::proportional(size * 0.82), dim, w);
        let dh = g.size().y;
        p.galley(egui::pos2(x, at.y + th + 2.0), g, dim);
        h += 2.0 + dh;
    }
    h.max(icon_h)
}

/// Height `paint_info` will use, without painting.
pub fn info_height(ctx: &egui::Context, width: f32, info: &Info, size: f32, indent: bool) -> f32 {
    let col = if indent { size * 2.0 } else { 0.0 };
    let w = (width - col).max(40.0);
    let title = match &info.name {
        Some(n) => format!("{} · {n}", info.title),
        None => info.title.clone(),
    };
    ctx.fonts(|f| {
        let th = f.layout(title, egui::FontId::proportional(size), egui::Color32::WHITE, w).size().y;
        let dh = if info.lines.is_empty() {
            0.0
        } else {
            2.0 + f.layout(info.lines.join("\n"), egui::FontId::proportional(size * 0.82), egui::Color32::WHITE, w).size().y
        };
        (th + dh).max(if indent && info.icon.is_some() { col - 6.0 } else { 0.0 })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mvt::Value;

    fn feat(geom_type: GeomType, props: &[(&str, Value)]) -> Feature {
        Feature { id: 1, geom_type, parts: vec![], props: props.iter().map(|(k, v)| (k.to_string(), v.clone())).collect() }
    }
    fn n(v: f64) -> Value {
        Value::Num(v)
    }
    fn st(v: &str) -> Value {
        Value::Str(v.into())
    }
    fn pt(props: &[(&str, Value)]) -> Feature {
        feat(GeomType::Point, props)
    }
    fn area(props: &[(&str, Value)]) -> Feature {
        feat(GeomType::Polygon, props)
    }
    fn info(layer: &str, f: &Feature) -> Info {
        describe(layer, f).unwrap_or_else(|| panic!("{layer} not described"))
    }

    #[test]
    fn class_of_strips_geometry_suffixes() {
        for (layer, class) in [
            ("DEPARE_POLYGON", "DEPARE"),
            ("LIGHTS_POINT", "LIGHTS"),
            ("DEPCNT_LINE", "DEPCNT"),
            ("RESARE_LINE_CUT", "RESARE"),
            ("SEAARE_AREA", "SEAARE"),
            ("SOUNDG_TEXT", "SOUNDG"),
            ("LIGHT_SECTORS", "LIGHT_SECTORS"),
            ("BOYLAT", "BOYLAT"),
        ] {
            assert_eq!(class_of(layer), class, "{layer}");
        }
    }

    #[test]
    fn class_name_reads_s57_acronyms() {
        assert_eq!(class_name("ACHARE"), Some("Anchorage area"));
        assert_eq!(class_name("BOYLAT"), Some("Lateral buoy"));
        assert_eq!(class_name("BCNCAR"), Some("Cardinal beacon"));
        assert_eq!(class_name("DEPARE"), Some("Depth area"));
        assert_eq!(class_name("LIGHTS"), Some("Light"));
        assert_eq!(class_name("WRECKS"), Some("Wreck"));
        assert_eq!(class_name("XXXXXX"), None);
    }

    #[test]
    fn trim_formats_numbers() {
        assert_eq!(trim(3.0), "3");
        assert_eq!(trim(1.5), "1.5");
        assert_eq!(trim(1.25), "1.3");
        assert_eq!(trim(2.96), "3");
        assert_eq!(trim(0.04), "0");
        assert_eq!(trim(-2.0), "-2");
        assert_eq!(trim(12345.0), "12345");
    }

    #[test]
    fn list_parses_s57_lists() {
        assert_eq!(list(&pt(&[("C", st("[2,6]"))]), "C"), vec![2, 6]);
        assert_eq!(list(&pt(&[("C", st("[ 1, x, 4 ]"))]), "C"), vec![1, 4]);
        assert_eq!(list(&pt(&[("C", st("3"))]), "C"), vec![3]);
        assert_eq!(list(&pt(&[("C", n(3.0))]), "C"), vec![3]);
        assert_eq!(list(&pt(&[("C", Value::Bool(true))]), "C"), Vec::<i64>::new());
        assert!(list(&pt(&[]), "C").is_empty());
    }

    #[test]
    fn iala_region_a_mark_kinds() {
        // S-57 COLOUR lists colours top to bottom: 1 white, 2 black, 3 red,
        // 4 green, 6 yellow.
        for (cs, kind) in [
            (&[3][..], "Port lateral"),
            (&[4], "Starboard lateral"),
            (&[2, 6], "North cardinal"),
            (&[6, 2], "South cardinal"),
            (&[2, 6, 2], "East cardinal"),
            (&[6, 2, 6], "West cardinal"),
            (&[2, 3, 2], "Isolated danger"),
            (&[3, 1], "Safe water"),
            (&[1, 3], "Safe water"),
            (&[6], "Special"),
            (&[3, 4, 3], "Preferred channel to starboard"),
            (&[4, 3, 4], "Preferred channel to port"),
        ] {
            assert_eq!(mark_kind(cs), Some(kind), "{cs:?}");
        }
        assert_eq!(mark_kind(&[1]), None);
        assert_eq!(mark_kind(&[]), None);
    }

    #[test]
    fn colour_words_skip_unknown_codes() {
        assert_eq!(colour_words(&[2, 6, 2]), "black-yellow-black");
        assert_eq!(colour_words(&[3, 99, 1]), "red-white");
        assert_eq!(colour_words(&[]), "");
    }

    // ---- Light characteristics ----

    #[test]
    fn light_text_group_flashing_green() {
        let f = pt(&[("LITCHR", n(2.0)), ("SIGGRP", st("(2)")), ("COLOUR", st("[4]")), ("SIGPER", n(6.0))]);
        assert_eq!(light_text(&f).as_deref(), Some("Fl(2) G 6s"));
    }

    #[test]
    fn light_text_full_sector_light() {
        let f = pt(&[
            ("LITCHR", n(2.0)),
            ("SIGGRP", st("(2)")),
            ("COLOUR", st("[1,3,4]")),
            ("SIGPER", n(6.0)),
            ("HEIGHT", n(12.0)),
            ("VALNMR", n(9.0)),
        ]);
        assert_eq!(light_text(&f).as_deref(), Some("Fl(2) WRG 6s 12m 9M"));
    }

    #[test]
    fn light_text_single_group_is_implicit() {
        // "(1)" and "()" are the default group and not written.
        let f = pt(&[("LITCHR", n(4.0)), ("SIGGRP", st("(1)")), ("COLOUR", n(1.0))]);
        assert_eq!(light_text(&f).as_deref(), Some("Q W"));
        let f = pt(&[("LITCHR", n(7.0)), ("SIGGRP", st("()")), ("COLOUR", st("[1]")), ("SIGPER", n(4.0))]);
        assert_eq!(light_text(&f).as_deref(), Some("Iso W 4s"));
    }

    #[test]
    fn light_text_other_characters() {
        let cases: &[(&[(&str, Value)], &str)] = &[
            (&[("LITCHR", n(12.0)), ("SIGGRP", st("(U)")), ("COLOUR", st("[1]")), ("SIGPER", n(15.0))], "Mo(U) W 15s"),
            (&[("LITCHR", n(8.0)), ("SIGGRP", st("(2+1)")), ("COLOUR", st("[3]")), ("SIGPER", n(12.0))], "Oc(2+1) R 12s"),
            (&[("LITCHR", n(28.0)), ("COLOUR", st("[1,3]")), ("SIGPER", n(2.5))], "Al WR 2.5s"),
            (&[("LITCHR", n(1.0)), ("COLOUR", st("[6]"))], "F Y"),
            (&[("LITCHR", n(5.0))], "VQ"),
            (&[("LITCHR", n(3.0)), ("COLOUR", st("[1]")), ("SIGPER", n(10.0))], "LFl W 10s"),
            // Numbers stored as text still count.
            (&[("LITCHR", st("2")), ("COLOUR", st("[4]")), ("SIGPER", st("4"))], "Fl G 4s"),
        ];
        for (props, want) in cases {
            assert_eq!(light_text(&pt(props)).as_deref(), Some(*want));
        }
    }

    #[test]
    fn light_text_needs_known_character() {
        assert_eq!(light_text(&pt(&[("COLOUR", st("[1]"))])), None);
        assert_eq!(light_text(&pt(&[("LITCHR", n(99.0))])), None);
    }

    // ---- describe ----

    #[test]
    fn port_lateral_buoy() {
        let f = pt(&[("COLOUR", st("[3]")), ("BOYSHP", n(2.0)), ("OBJNAM", st(" Red 1 ")), ("COLPAT", st("")), ("SCAMIN", n(22000.0))]);
        let i = info("BOYLAT_POINT", &f);
        assert_eq!(i.title, "Port lateral buoy");
        assert_eq!(i.name.as_deref(), Some("Red 1"));
        assert_eq!(i.lines, vec!["Can, red"]);
        assert_eq!(i.class, "BOYLAT");
    }

    #[test]
    fn north_cardinal_buoy_with_topmark() {
        let f = pt(&[("COLOUR", st("[2,6]")), ("BOYSHP", n(4.0)), ("TOPSHP", n(10.0))]);
        let i = info("BOYCAR_POINT", &f);
        assert_eq!(i.title, "North cardinal buoy");
        assert_eq!(i.lines, vec!["Pillar, black-yellow", "Topmark: two cones up (north)"]);
    }

    #[test]
    fn beacons_and_topmarks() {
        let i = info("BCNCAR_POINT", &pt(&[("COLOUR", st("[6,2]")), ("BCNSHP", n(1.0))]));
        assert_eq!(i.title, "South cardinal beacon");
        assert_eq!(i.lines, vec!["Stake or pole, yellow-black"]);
        let i = info("TOPMAR_POINT", &pt(&[("COLOUR", st("[2,3,2]")), ("TOPSHP", n(4.0))]));
        assert_eq!(i.title, "Isolated danger topmark");
        assert_eq!(i.lines, vec!["black-red-black", "Topmark: two spheres"]);
    }

    #[test]
    fn mark_without_known_colours_keeps_class_name() {
        let i = info("BOYLAT_POINT", &pt(&[("BOYSHP", n(1.0))]));
        assert_eq!(i.title, "Lateral buoy");
        assert_eq!(i.lines, vec!["Conical"]);
        let i = info("BOYLAT_POINT", &pt(&[("COLOUR", st("[1]"))]));
        assert_eq!(i.title, "Lateral buoy");
        assert_eq!(i.lines, vec!["white"]);
    }

    #[test]
    fn buoy_with_its_light() {
        let f = pt(&[("COLOUR", st("[4]")), ("BOYSHP", n(1.0)), ("LITCHR", n(2.0)), ("SIGPER", n(4.0))]);
        let i = info("BOYLAT_POINT", &f);
        assert_eq!(i.title, "Starboard lateral buoy");
        assert_eq!(i.lines, vec!["Conical, green", "Light Fl G 4s"]);
    }

    #[test]
    fn ready_made_light_text_is_preferred() {
        let f = pt(&[("LIGHTS_TEXT", st("Fl G 4s\n9M")), ("LITCHR", n(1.0))]);
        let i = info("LIGHTS_POINT", &f);
        assert_eq!(i.lines[0], "Light Fl G 4s, 9M");
        // Blank text falls back to the light's attributes.
        let f = pt(&[("LIGHTS_TEXT", st("  ")), ("LITCHR", n(7.0)), ("SIGPER", n(2.0))]);
        assert_eq!(info("LIGHTS_POINT", &f).lines, vec!["Light Iso 2s"]);
    }

    #[test]
    fn light_categories_and_sector() {
        let f = pt(&[
            ("CATLIT", st("[4]")),
            ("LITCHR", n(8.0)),
            ("COLOUR", st("[1]")),
            ("SIGPER", n(5.0)),
            ("SECTR1", n(120.0)),
            ("SECTR2", n(245.5)),
        ]);
        let i = info("LIGHTS_POINT", &f);
        assert_eq!(i.title, "Leading light");
        assert_eq!(i.lines, vec!["Light Oc W 5s", "Sector 120°–245.5° (from seaward)"]);
        assert_eq!(info("LIGHTS_POINT", &pt(&[("CATLIT", n(6.0))])).title, "Air obstruction light");
        assert_eq!(info("LIGHTS_POINT", &pt(&[("CATLIT", st("[8]"))])).title, "Floodlight");
        assert_eq!(info("LIGHTS_POINT", &pt(&[("CATLIT", st("[1]"))])).title, "Light");
    }

    #[test]
    fn occasional_status() {
        let i = info("LIGHTS_POINT", &pt(&[("STATUS", st("[2]"))]));
        assert_eq!(i.lines, vec!["Occasional"]);
    }

    #[test]
    fn illuminated_status_is_not_occasional() {
        let i = info("LNDMRK_POINT", &pt(&[("STATUS", st("[12]"))]));
        assert!(!i.lines.iter().any(|l| l == "Occasional"), "{:?}", i.lines);
    }

    #[test]
    fn light_sectors() {
        let i = info("LIGHT_SECTORS", &feat(GeomType::Line, &[("COLOUR", st("[3]")), ("TYPE", st("arc"))]));
        assert_eq!(i.title, "Light sector, red");
        assert!(describe("LIGHT_SECTORS", &feat(GeomType::Line, &[("TYPE", st("ray"))])).is_none());
    }

    #[test]
    fn rocks_by_water_level() {
        for (w, title) in [
            (2.0, "Rock, always dry"),
            (3.0, "Rock, always under water"),
            (4.0, "Rock, covers and uncovers"),
            (5.0, "Rock, awash"),
            (7.0, "Rock"),
        ] {
            assert_eq!(info("UWTROC_POINT", &pt(&[("WATLEV", n(w))])).title, title);
        }
        let i = info("UWTROC_POINT", &pt(&[("WATLEV", n(3.0)), ("VALSOU", n(1.5))]));
        assert_eq!(i.lines, vec!["Depth over it 1.5 m"]);
    }

    #[test]
    fn wrecks_and_obstructions() {
        assert_eq!(info("WRECKS_POINT", &pt(&[("CATWRK", n(2.0))])).title, "Wreck, dangerous");
        assert_eq!(info("WRECKS_POINT", &pt(&[("CATWRK", st("[4]"))])).title, "Wreck, mast showing");
        assert_eq!(info("WRECKS_POINT", &pt(&[])).title, "Wreck");
        assert_eq!(info("OBSTRN_POINT", &pt(&[("CATOBS", n(1.0))])).title, "Snag or stump");
        assert_eq!(info("OBSTRN_POLYGON", &area(&[("CATOBS", st("[6]"))])).title, "Foul area");
        assert_eq!(info("OBSTRN_POINT", &pt(&[("CATOBS", n(99.0))])).title, "Obstruction");
    }

    #[test]
    fn depth_areas_and_soundings() {
        let i = info("DEPARE_POLYGON", &area(&[("DRVAL1", n(3.0)), ("DRVAL2", n(6.0))]));
        assert_eq!((i.title.as_str(), i.lines.clone()), ("Depth area", vec!["Depth 3–6 m".to_string()]));
        let i = info("DEPARE_POLYGON", &area(&[("DRVAL1", n(0.0)), ("DRVAL2", n(1.8))]));
        assert_eq!(i.lines, vec!["Depth 0–1.8 m"]);
        let i = info("DEPARE_POLYGON", &area(&[("DRVAL1", n(10.0))]));
        assert_eq!(i.lines, vec!["Depth 10 m or more"]);
        let i = info("SOUNDG_POINT", &pt(&[("ZVALUE", n(4.2))]));
        assert_eq!((i.title.as_str(), i.lines.clone()), ("Sounding", vec!["Depth 4.2 m".to_string()]));
        let i = info("SOUNDG_POINT", &pt(&[("DEPTH", n(7.0))]));
        assert_eq!(i.lines, vec!["Depth 7 m"]);
        let i = info("DEPCNT_LINE", &feat(GeomType::Line, &[("VALDCO", n(6.0))]));
        assert_eq!(i.lines, vec!["6 m contour"]);
    }

    #[test]
    fn bridge_clearances() {
        let f = feat(
            GeomType::Line,
            &[("CATBRG", st("[2,4]")), ("VERCLR", n(18.0)), ("VERCCL", n(3.0)), ("VERCOP", n(30.0)), ("HORCLR", n(25.0))],
        );
        let i = info("BRIDGE_LINE", &f);
        assert_eq!(i.title, "Bridge, opening, lifting");
        assert_eq!(i.lines, vec!["Vertical clearance 18 m", "Clearance closed 3 m", "Clearance open 30 m", "Horizontal clearance 25 m"]);
        assert_eq!(info("BRIDGE_LINE", &feat(GeomType::Line, &[])).title, "Bridge");
    }

    #[test]
    fn cables_constructions_moorings() {
        let i = info("CBLOHD_LINE", &feat(GeomType::Line, &[("CATCBL", n(1.0)), ("VERCLR", n(22.0))]));
        assert_eq!(i.title, "Overhead cable, power line");
        assert_eq!(i.lines, vec!["Vertical clearance 22 m"]);
        assert_eq!(info("SLCONS_LINE", &feat(GeomType::Line, &[("CATSLC", n(4.0))])).title, "Pier or jetty");
        assert_eq!(info("SLCONS_LINE", &feat(GeomType::Line, &[("CATSLC", n(1.0))])).title, "Breakwater");
        assert_eq!(info("MORFAC_POINT", &pt(&[("CATMOR", n(3.0))])).title, "Bollard");
        assert_eq!(info("MORFAC_POINT", &pt(&[("CATMOR", n(7.0))])).title, "Mooring buoy");
    }

    #[test]
    fn landmarks_navigation_lines_ferries() {
        let i = info("LNDMRK_POINT", &pt(&[("CATLMK", st("[17]")), ("FUNCTN", st("[33]")), ("COLOUR", st("[1]"))]));
        assert_eq!(i.title, "Landmark, tower");
        assert!(i.lines.is_empty(), "{:?}", i.lines);
        let i = info("NAVLNE_LINE", &feat(GeomType::Line, &[("CATNAV", n(3.0)), ("ORIENT", n(123.4))]));
        assert_eq!(i.title, "Leading line");
        assert_eq!(i.lines, vec!["Direction 123.4°"]);
        assert_eq!(info("FERYRT_LINE", &feat(GeomType::Line, &[("CATFRY", n(2.0))])).title, "Ferry route, cable ferry");
        assert_eq!(info("FERYRT_LINE", &feat(GeomType::Line, &[("CATFRY", n(1.0))])).title, "Ferry route");
    }

    #[test]
    fn restricted_areas() {
        let f = area(&[("CATREA", st("[7]")), ("RESTRN", st("[7,3,99]"))]);
        let i = info("RESARE_POLYGON", &f);
        assert_eq!(i.title, "Restricted area, seal sanctuary");
        assert_eq!(i.lines, vec!["No entry, No fishing"]);
        let i = info("RESARE_POLYGON", &area(&[("RESTRN", st("[1]")), ("CATREA", st("[99]"))]));
        assert_eq!(i.title, "Restricted area");
        assert_eq!(i.lines, vec!["No anchoring"]);
    }

    #[test]
    fn traffic_and_speed() {
        let i = info("FAIRWY_POLYGON", &area(&[("MAX_SPEED", st("5")), ("TRAFIC", n(4.0))]));
        assert_eq!(i.lines, vec!["Speed limit 5 kn", "Two-way"]);
        let i = info("FAIRWY_POLYGON", &area(&[("MAX_SPEED", n(8.0)), ("TRAFIC", n(3.0))]));
        assert_eq!(i.lines, vec!["Speed limit 8 kn", "One-way"]);
        let i = info("RECTRC_LINE", &feat(GeomType::Line, &[("CATTRK", n(1.0)), ("ORIENT", n(90.0))]));
        assert_eq!(i.lines, vec!["Direction 90°", "Based on fixed marks"]);
        // CATTRK 2 (not on fixed marks) says nothing, not even raw.
        assert!(info("RECTRC_LINE", &feat(GeomType::Line, &[("CATTRK", n(2.0))])).lines.is_empty());
    }

    #[test]
    fn dates_periods_radio_and_notes() {
        let f = area(&[
            ("PERSTADAY", n(1.0)),
            ("PERSTAMONTH", n(5.0)),
            ("PERENDDAY", n(30.0)),
            ("PERENDMONTH", n(9.0)),
            ("DATEND", st("20251231")),
            ("SORDAT", st("19950601")),
            ("COMCHA", st("[16]")),
            ("INFORM", st("Keep clear")),
        ]);
        let i = info("RESARE_POLYGON", &f);
        assert_eq!(i.lines, vec!["Keep clear", "1 May – 30 Sep", "Until 2025-12-31", "Surveyed 1995", "VHF channel 16"]);
        // Month-only period; a malformed DATEND is not reformatted.
        let f = area(&[("PERSTAMONTH", n(6.0)), ("PERENDMONTH", n(8.0)), ("NINFOM", st("Fritt"))]);
        assert_eq!(info("RESARE_POLYGON", &f).lines, vec!["Fritt", "Jun – Aug"]);
        let i = info("RESARE_POLYGON", &area(&[("DATEND", st("2025"))]));
        assert_eq!(i.lines, vec!["DATEND: 2025"]);
    }

    #[test]
    fn seabed_abbreviations() {
        assert_eq!(seabed("S"), "sand");
        assert_eq!(seabed("fS"), "fine sand");
        assert_eq!(seabed("mS"), "medium sand");
        assert_eq!(seabed("cG"), "coarse gravel");
        assert_eq!(seabed("Cy"), "clay");
        assert_eq!(seabed("M"), "mud");
        assert_eq!(seabed("Sh"), "shells");
        assert_eq!(seabed("c"), "c");
        assert_eq!(seabed("XYZ"), "XYZ");
        let i = info("SBDARE_POINT", &pt(&[("TEXT", st("fS"))]));
        assert_eq!(i.lines, vec!["Bottom: fine sand"]);
    }

    #[test]
    fn remaining_attributes_listed_sorted_and_hidden_ones_left_out() {
        let f = pt(&[
            ("ZZZ", st("last")),
            ("FOO", st("bar")),
            ("NUM", n(2.5)),
            ("FLAG", Value::Bool(true)),
            ("EMPTY", st("")),
            ("LST", st("[]")),
            ("SCAMIN", n(1.0)),
            ("LNAM", st("0123")),
            ("RCID", n(5.0)),
        ]);
        let i = info("XXXXXX_POINT", &f);
        assert_eq!(i.title, "XXXXXX", "unknown class keeps its acronym");
        assert_eq!(i.lines, vec!["FLAG: true", "FOO: bar", "NUM: 2.5", "ZZZ: last"]);
    }

    #[test]
    fn names() {
        assert_eq!(info("BOYLAT_POINT", &pt(&[("NOBJNM", st("Röd"))])).name.as_deref(), Some("Röd"));
        assert_eq!(info("BOYLAT_POINT", &pt(&[("OBJNAM", st("A")), ("NOBJNM", st("B"))])).name.as_deref(), Some("A"));
        assert_eq!(info("BOYLAT_POINT", &pt(&[("OBJNAM", st("  "))])).name, None);
    }

    #[test]
    fn things_not_worth_a_line() {
        let line = feat(GeomType::Line, &[]);
        for layer in ["COALNE_LINE", "HG_BOUNDS_POLYGON", "M_COVR_POLYGON", "M_QUAL_POLYGON", "DEPARE_LINE_CUT"] {
            assert!(describe(layer, &line).is_none(), "{layer}");
        }
        assert!(describe("BOYLAT_POINT", &pt(&[("clustered", Value::Bool(true))])).is_none());
        // Bare land or built-up area adds nothing; with a name it is worth it.
        assert!(describe("LNDARE_POLYGON", &area(&[])).is_none());
        assert!(describe("BUAARE_POLYGON", &area(&[("SCAMIN", n(1.0))])).is_none());
        assert!(describe("LNDARE_POLYGON", &area(&[("OBJNAM", st("Holmen"))])).is_some());
        assert!(describe("LNDARE_POINT", &pt(&[])).is_some());
        // Other bare areas are still listed.
        assert!(describe("DEPARE_POLYGON", &area(&[])).is_some());
    }

    // ---- describe_hits and the key ----

    fn hit(layer: &str, feature: Feature, at: [f64; 2]) -> Hit {
        Hit { layer: layer.into(), feature, dist: 0.0, at }
    }

    #[test]
    fn describe_hits_drops_repeats_and_flags_points() {
        let hits = [
            hit("DEPARE_POLYGON", area(&[("DRVAL1", n(3.0)), ("DRVAL2", n(6.0))]), [1.0, 2.0]),
            hit("DEPARE_LINE", feat(GeomType::Line, &[("DRVAL1", n(3.0)), ("DRVAL2", n(6.0))]), [1.0, 2.0]),
            hit("BOYLAT_POINT", pt(&[("COLOUR", st("[3]"))]), [5.0, 6.0]),
            hit("SOUNDG_POINT", pt(&[("ZVALUE", n(4.0))]), [7.0, 8.0]),
            hit("COALNE_LINE", feat(GeomType::Line, &[]), [0.0, 0.0]),
        ];
        let out = describe_hits(&hits, None);
        let titles: Vec<&str> = out.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, vec!["Depth area", "Port lateral buoy", "Sounding"]);
        assert_eq!(out[1].at, [5.0, 6.0]);
        assert!(!out[0].point, "areas are not tappable points");
        assert!(out[1].point, "a buoy is");
        assert!(!out[2].point, "soundings are not");
        assert!(out.iter().all(|i| i.icon.is_none()));
    }

    #[test]
    fn describe_hits_drops_separate_light_when_mark_gives_it() {
        let light = || pt(&[("LITCHR", n(2.0)), ("COLOUR", st("[4]")), ("SIGPER", n(4.0))]);
        let hits = [
            hit("LIGHTS_POINT", light(), [0.0; 2]),
            hit("BOYLAT_POINT", pt(&[("COLOUR", st("[4]")), ("LITCHR", n(2.0)), ("SIGPER", n(4.0))]), [0.0; 2]),
        ];
        let out = describe_hits(&hits, None);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].class, "BOYLAT");
        // An unlit buoy keeps the light next to it.
        let hits = [hit("LIGHTS_POINT", light(), [0.0; 2]), hit("BOYLAT_POINT", pt(&[("COLOUR", st("[4]"))]), [0.0; 2])];
        assert_eq!(describe_hits(&hits, None).len(), 2);
    }

    #[test]
    fn key_entries_count_kinds_most_common_first() {
        let symbols = Symbols::new(std::sync::Arc::new(crate::scene::Portrayal::Basic), None);
        let found: Vec<(String, Feature)> = vec![
            ("WRECKS_POINT".into(), pt(&[])),
            ("BOYLAT_POINT".into(), pt(&[("COLOUR", st("[3]"))])),
            ("DEPARE_POLYGON".into(), area(&[("DRVAL1", n(0.0))])),
            ("BOYLAT_POINT".into(), pt(&[("COLOUR", st("[3]")), ("OBJNAM", st("A"))])),
            ("BOYLAT_POINT".into(), pt(&[("COLOUR", st("[3]"))])),
            ("DEPARE_POLYGON".into(), area(&[("DRVAL1", n(3.0))])),
            ("BRIDGE_LINE".into(), feat(GeomType::Line, &[])),
            // Left out of the key.
            ("SOUNDG_POINT".into(), pt(&[("ZVALUE", n(1.0))])),
            ("LIGHTS_POINT".into(), pt(&[("LITCHR", n(1.0))])),
            ("COALNE_LINE".into(), feat(GeomType::Line, &[])),
        ];
        let got: Vec<(String, usize)> = key_entries(&found, &symbols).into_iter().map(|e| (e.title, e.count)).collect();
        let want: Vec<(String, usize)> =
            [("Port lateral buoy", 3), ("Depth area", 2), ("Bridge", 1), ("Wreck", 1)].iter().map(|(t, c)| (t.to_string(), *c)).collect();
        assert_eq!(got, want);
    }
}
