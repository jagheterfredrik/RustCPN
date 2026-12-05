//! OpenSeaMap seamark tags → S-57 object classes and attributes.
//!
//! The OpenSeaMap scheme (`seamark:type=<object>`, `seamark:<object>:<attribute>`)
//! is modelled on S-57, so the mapping is mostly table lookups: the object
//! type picks the class ([`CLASSES`]), the attribute name picks the S-57
//! acronym ([`ATTRS`]), and enumerated values map to their S-57 codes
//! through per-attribute tables. Values are matched ignoring case, spaces
//! and punctuation ("cone, point up" = "cone_point_up").
//!
//! Lights, topmarks, daymarks, fog signals and radar reflectors/transponders
//! tagged on a structure become separate point features at the same
//! position, as in S-57. Numbered light sectors (`seamark:light:1:*`) give one
//! `LIGHTS` feature each.

use std::collections::{BTreeMap, HashSet};

use super::geom::{Polygon, Pt, label_point};
use super::overpass::{Element, OsmGeom, OsmType};

/// An attribute value as written to the tiles: enumerations as integers,
/// S-57 list attributes as strings like "[3,4]".
#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    Int(i64),
    Num(f64),
    Str(String),
}

/// Geometry in longitude/latitude.
#[derive(Debug, Clone, PartialEq)]
pub enum Geom {
    Point(Pt),
    Lines(Vec<Vec<Pt>>),
    Polygons(Vec<Polygon>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Feature {
    pub layer: String,
    pub id: u64,
    pub geom: Geom,
    pub attrs: Vec<(&'static str, Val)>,
    /// Also shown on the overview zoom level.
    pub overview: bool,
}

impl Feature {
    #[cfg(test)]
    pub fn attr(&self, k: &str) -> Option<&Val> {
        self.attrs.iter().find(|(a, _)| *a == k).map(|(_, v)| v)
    }
}

/// Counts of what could not be mapped.
#[derive(Debug, Default)]
pub struct MapStats {
    pub unknown_types: BTreeMap<String, usize>,
    pub unknown_values: BTreeMap<String, usize>,
    /// Elements whose geometry does not fit their class, by class.
    pub no_geometry: BTreeMap<String, usize>,
}

type Table = &'static [(&'static str, i64)];

/// How an OSM value becomes an S-57 value.
#[derive(Clone, Copy)]
enum Kind {
    Num,
    Int,
    Str,
    /// Signal group, written "(2)", "(2+1)".
    Group,
    /// Single enumerated value.
    Enum(Table),
    /// S-57 list attribute: `;`-separated OSM values → "[a,b]".
    List(Table),
    LitChr,
}

// ---------------------------------------------------------------- tables

const COLOUR: Table = &[
    ("white", 1),
    ("black", 2),
    ("red", 3),
    ("green", 4),
    ("blue", 5),
    ("yellow", 6),
    ("grey", 7),
    ("gray", 7),
    ("brown", 8),
    ("amber", 9),
    ("violet", 10),
    ("orange", 11),
    ("magenta", 12),
    ("pink", 13),
];
const COLPAT: Table =
    &[("horizontal", 1), ("vertical", 2), ("diagonal", 3), ("squared", 4), ("stripes", 5), ("border", 6)];
const BOYSHP: Table = &[
    ("conical", 1),
    ("nun", 1),
    ("can", 2),
    ("spherical", 3),
    ("pillar", 4),
    ("spar", 5),
    ("spindle", 5),
    ("barrel", 6),
    ("tun", 6),
    ("super-buoy", 7),
    ("ice_buoy", 8),
];
const BCNSHP: Table = &[
    ("stake", 1),
    ("pole", 1),
    ("perch", 1),
    ("post", 1),
    ("stake, pole, perch, post", 1),
    ("withy", 2),
    ("tower", 3),
    ("lattice", 4),
    ("pile", 5),
    ("cairn", 6),
    ("buoyant", 7),
];
const TOPSHP: Table = &[
    ("cone, point up", 1),
    ("cone, point down", 2),
    ("sphere", 3),
    ("2 spheres", 4),
    ("cylinder", 5),
    ("board", 6),
    ("x-shape", 7),
    ("cross", 8),
    ("upright cross", 8),
    ("cube, point up", 9),
    ("2 cones point together", 10),
    ("2 cones base together", 11),
    ("rhombus", 12),
    ("2 cones up", 13),
    ("2 cones down", 14),
    ("besom, point up", 15),
    ("besom, point down", 16),
    ("flag", 17),
    ("sphere over rhombus", 18),
    ("square", 19),
    ("rectangle, horizontal", 20),
    ("rectangle, vertical", 21),
    ("trapezium, up", 22),
    ("trapezium, down", 23),
    ("triangle, point up", 24),
    ("triangle, point down", 25),
    ("circle", 26),
    ("2 upright crosses", 27),
    ("t-shape", 28),
    ("triangle, point up over circle", 29),
    ("upright cross over circle", 30),
    ("rhombus over circle", 31),
    ("circle over triangle, point up", 32),
    ("other", 33),
];
const CATLAM: Table = &[
    ("port", 1),
    ("starboard", 2),
    ("preferred_channel_starboard", 3),
    ("preferred_channel_port", 4),
    ("waterway_right", 5),
    ("waterway_left", 6),
    ("channel_right", 7),
    ("channel_left", 8),
    ("waterway_separation", 9),
    ("channel_separation", 10),
    ("channel_right_bank", 11),
    ("channel_left_bank", 12),
    ("crossover_right", 13),
    ("crossover_left", 14),
    ("danger_right", 15),
    ("danger_left", 16),
    ("turnoff_right", 17),
    ("turnoff_left", 18),
    ("junction_right", 19),
    ("junction_left", 20),
    ("harbour_right", 21),
    ("harbour_left", 22),
    ("bridge_pier", 23),
];
const CATCAM: Table = &[("north", 1), ("east", 2), ("south", 3), ("west", 4)];
const CATSPM: Table = &[
    ("firing_danger_area", 1),
    ("target", 2),
    ("marker_ship", 3),
    ("degaussing_range", 4),
    ("barge", 5),
    ("cable", 6),
    ("spoil_ground", 7),
    ("outfall", 8),
    ("odas", 9),
    ("recording", 10),
    ("seaplane_anchorage", 11),
    ("recreation_zone", 12),
    ("private", 13),
    ("mooring", 14),
    ("lanby", 15),
    ("leading", 16),
    ("measured_distance", 17),
    ("notice", 18),
    ("tss", 19),
    ("no_anchoring", 20),
    ("no_berthing", 21),
    ("no_overtaking", 22),
    ("no_two-way_traffic", 23),
    ("reduced_wake", 24),
    ("speed_limit", 25),
    ("stop", 26),
    ("warning", 27),
    ("sound_ship_siren", 28),
    ("restricted_vertical_clearance", 29),
    ("maximum_vessel_draught", 30),
    ("restricted_horizontal_clearance", 31),
    ("strong_current", 32),
    ("berthing", 33),
    ("overhead_power_cable", 34),
    ("channel_edge_gradient", 35),
    ("telephone", 36),
    ("ferry_crossing", 37),
    ("marine_traffic_lights", 38),
    ("pipeline", 39),
    ("anchorage", 40),
    ("clearing", 41),
    ("control", 42),
    ("diving", 43),
    ("refuge_beacon", 44),
    ("foul_ground", 45),
    ("yachting", 46),
    ("heliport", 47),
    ("gps", 48),
    ("seaplane_landing", 49),
    ("no_entry", 50),
    ("work_in_progress", 51),
    ("unknown_purpose", 52),
    ("wellhead", 53),
    ("channel_separation", 54),
    ("marine_farm", 55),
    ("artificial_reef", 56),
];
const CATINB: Table = &[("calm", 1), ("sbm", 2)];
const CATLIT: Table = &[
    ("directional", 1),
    ("leading", 4),
    ("aero", 5),
    ("air_obstruction", 6),
    ("fog_detector", 7),
    ("floodlight", 8),
    ("strip_light", 9),
    ("subsidiary", 10),
    ("spotlight", 11),
    ("front", 12),
    ("rear", 13),
    ("lower", 14),
    ("upper", 15),
    ("moire", 16),
    ("emergency", 17),
    ("bearing", 18),
    ("horizontal", 19),
    ("vertical", 20),
];
const EXCLIT: Table = &[("24h", 1), ("day", 2), ("fog", 3), ("night", 4)];
const LITVIS: Table = &[
    ("high", 1),
    ("low", 2),
    ("faint", 3),
    ("intensified", 4),
    ("unintensified", 5),
    ("restricted", 6),
    ("obscured", 7),
    ("part_obscured", 8),
];
/// LITCHR, matched on the abbreviation with dots and spaces removed.
const LITCHR: Table = &[
    ("F", 1),
    ("Fl", 2),
    ("LFl", 3),
    ("Q", 4),
    ("VQ", 5),
    ("UQ", 6),
    ("Iso", 7),
    ("Oc", 8),
    ("IQ", 9),
    ("IVQ", 10),
    ("IUQ", 11),
    ("Mo", 12),
    ("FFl", 13),
    ("FlLFl", 14),
    ("OcFl", 15),
    ("FLFl", 16),
    ("AlOc", 17),
    ("AlLFl", 18),
    ("AlFl", 19),
    ("AlGr", 20),
    ("Q+LFl", 25),
    ("VQ+LFl", 26),
    ("UQ+LFl", 27),
    ("Al", 28),
    ("AlFFl", 29),
];
const WATLEV: Table = &[
    ("part-submerged", 1),
    ("dry", 2),
    ("submerged", 3),
    ("covers", 4),
    ("awash", 5),
    ("floods", 6),
    ("floating", 7),
    ("above_mwl", 8),
    ("below_mwl", 9),
];
const CONVIS: Table = &[("conspicuous", 1), ("not_conspicuous", 2)];
const CONRAD: Table = &[("conspicuous", 1), ("not_conspicuous", 2), ("reflector", 3)];
const NATCON: Table = &[
    ("masonry", 1),
    ("concreted", 2),
    ("loose_boulders", 3),
    ("hard-surfaced", 4),
    ("unsurfaced", 5),
    ("wooden", 6),
    ("metal", 7),
    ("grp", 8),
    ("painted", 9),
];
const STATUS: Table = &[
    ("permanent", 1),
    ("occasional", 2),
    ("recommended", 3),
    ("not_in_use", 4),
    ("intermittent", 5),
    ("reserved", 6),
    ("temporary", 7),
    ("private", 8),
    ("mandatory", 9),
    ("destroyed", 10),
    ("extinguished", 11),
    ("illuminated", 12),
    ("historic", 13),
    ("public", 14),
    ("synchronised", 15),
    ("watched", 16),
    ("unwatched", 17),
    ("existence_doubtful", 18),
];
const CONDTN: Table = &[
    ("under_construction", 1),
    ("ruined", 2),
    ("under_reclamation", 3),
    ("wingless", 4),
    ("planned_construction", 5),
];
const MARSYS: Table = &[("iala-a", 1), ("iala-b", 2), ("none", 9), ("other", 10), ("cevni", 11)];
const TRAFIC: Table = &[("inbound", 1), ("outbound", 2), ("one-way", 3), ("two-way", 4)];
const NATSUR: Table = &[
    ("mud", 1),
    ("clay", 2),
    ("silt", 3),
    ("sand", 4),
    ("stones", 5),
    ("gravel", 6),
    ("pebbles", 7),
    ("cobbles", 8),
    ("rocky", 9),
    ("rock", 9),
    ("lava", 11),
    ("coral", 14),
    ("shells", 17),
    ("boulders", 18),
];
const NATQUA: Table = &[
    ("fine", 1),
    ("medium", 2),
    ("coarse", 3),
    ("broken", 4),
    ("sticky", 5),
    ("soft", 6),
    ("stiff", 7),
    ("volcanic", 8),
    ("calcareous", 9),
    ("hard", 10),
];
const PRODCT: Table = &[
    ("oil", 1),
    ("gas", 2),
    ("water", 3),
    ("stone", 4),
    ("coal", 5),
    ("ore", 6),
    ("chemicals", 7),
    ("drinking_water", 8),
    ("milk", 9),
    ("bauxite", 10),
    ("coke", 11),
    ("iron_ingots", 12),
    ("salt", 13),
    ("sand", 14),
    ("timber", 15),
    ("sawdust", 16),
    ("scrap", 17),
    ("lng", 18),
    ("lpg", 19),
    ("wine", 20),
    ("cement", 21),
    ("grain", 22),
];
const CATWRK: Table =
    &[("non-dangerous", 1), ("dangerous", 2), ("distributed_remains", 3), ("mast_showing", 4), ("hull_showing", 5)];
const CATOBS: Table = &[
    ("stump", 1),
    ("wellhead", 2),
    ("diffuser", 3),
    ("crib", 4),
    ("fish_haven", 5),
    ("foul_area", 6),
    ("foul_ground", 7),
    ("ice_boom", 8),
    ("ground_tackle", 9),
    ("boom", 10),
];
const CATMOR: Table = &[
    ("dolphin", 1),
    ("deviation_dolphin", 2),
    ("bollard", 3),
    ("wall", 4),
    ("pile", 5),
    ("post", 5),
    ("chain", 6),
    ("buoy", 7),
];
const CATHAF: Table = &[
    ("roro", 1),
    ("timber", 2),
    ("ferry", 3),
    ("fishing", 4),
    ("marina", 5),
    ("naval", 6),
    ("tanker", 7),
    ("passenger", 8),
    ("shipyard", 9),
    ("container", 10),
    ("bulk", 11),
];
const CATSCF: Table = &[
    ("visitor_berth", 1),
    ("nautical_club", 2),
    ("boat_hoist", 3),
    ("sailmaker", 4),
    ("boatyard", 5),
    ("public_inn", 6),
    ("restaurant", 7),
    ("chandler", 8),
    ("provisions", 9),
    ("doctor", 10),
    ("pharmacy", 11),
    ("water_tap", 12),
    ("fuel_station", 13),
    ("electricity", 14),
    ("bottle_gas", 15),
    ("showers", 16),
    ("launderette", 17),
    ("laundrette", 17),
    ("toilets", 18),
    ("post_box", 19),
    ("telephone", 20),
    ("refuse_bin", 21),
    ("car_park", 22),
    ("boats_trailers_park", 23),
    ("caravan_site", 24),
    ("camping_site", 25),
    ("pump-out", 26),
    ("emergency_telephone", 27),
    ("slipway", 28),
    ("visitor_mooring", 29),
    ("scrubbing_berth", 30),
    ("picnic_area", 31),
    ("mechanics_workshop", 32),
    ("security_service", 33),
];
const CATACH: Table = &[
    ("unrestricted", 1),
    ("deep_water", 2),
    ("tanker", 3),
    ("explosives", 4),
    ("quarantine", 5),
    ("sea-plane", 6),
    ("small_craft", 7),
    ("small_craft_mooring", 8),
    ("24_hour", 9),
    ("limited_period", 10),
];
const CATREA: Table = &[
    ("safety", 1),
    ("nature_reserve", 4),
    ("bird_sanctuary", 5),
    ("game_reserve", 6),
    ("seal_sanctuary", 7),
    ("degaussing_range", 8),
    ("military", 9),
    ("historic_wreck", 10),
    ("navigational_aid_safety", 12),
    ("minefield", 14),
    ("swimming", 18),
    ("waiting", 19),
    ("research", 20),
    ("dredging", 21),
    ("fish_sanctuary", 22),
    ("ecological_reserve", 23),
    ("no_wake", 24),
    ("swinging", 25),
    ("water_skiing", 26),
    ("essa", 27),
    ("pssa", 28),
];
const RESTRN: Table = &[
    ("no_anchoring", 1),
    ("restricted_anchoring", 2),
    ("no_fishing", 3),
    ("restricted_fishing", 4),
    ("no_trawling", 5),
    ("restricted_trawling", 6),
    ("no_entry", 7),
    ("entry_prohibited", 7),
    ("restricted_entry", 8),
    ("no_dredging", 9),
    ("restricted_dredging", 10),
    ("no_diving", 11),
    ("restricted_diving", 12),
    ("no_wake", 13),
    ("to_be_avoided", 14),
    ("no_construction", 15),
    ("no_discharging", 16),
    ("restricted_discharging", 17),
    ("no_exploration_development", 18),
    ("restricted_exploration_development", 19),
    ("no_drilling", 20),
    ("restricted_drilling", 21),
    ("no_historical_artifacts_removal", 22),
    ("no_lightering", 23),
    ("no_dragging", 24),
    ("no_stopping", 25),
    ("no_landing", 26),
    ("restricted_speed", 27),
];
const CATCBL: Table = &[("power", 1), ("transmission", 3), ("telephone", 4), ("telegraph", 5), ("mooring", 6)];
const CATPIP: Table = &[("outfall", 2), ("intake", 3), ("sewer", 4), ("bubbler", 5), ("supply", 6)];
const CATBRG: Table = &[
    ("fixed", 1),
    ("opening", 2),
    ("swing", 3),
    ("lifting", 4),
    ("bascule", 5),
    ("pontoon", 6),
    ("drawbridge", 7),
    ("transporter", 8),
    ("footbridge", 9),
    ("viaduct", 10),
    ("aqueduct", 11),
    ("suspension", 12),
];
const CATGAT: Table =
    &[("general", 1), ("flood_barrage", 2), ("caisson", 3), ("lock", 4), ("dyke", 5), ("sluice", 6)];
const CATSLC: Table = &[
    ("breakwater", 1),
    ("groyne", 2),
    ("mole", 3),
    ("pier", 4),
    ("jetty", 4),
    ("promenade_pier", 5),
    ("wharf", 6),
    ("quay", 6),
    ("training_wall", 7),
    ("rip_rap", 8),
    ("revetment", 9),
    ("sea_wall", 10),
    ("landing_steps", 11),
    ("ramp", 12),
    ("slipway", 13),
    ("fender", 14),
    ("solid_face_wharf", 15),
    ("open_face_wharf", 16),
    ("log_ramp", 17),
];
const CATFOG: Table = &[
    ("explosive", 1),
    ("diaphone", 2),
    ("siren", 3),
    ("nautophone", 4),
    ("reed", 5),
    ("tyfon", 6),
    ("bell", 7),
    ("whistle", 8),
    ("gong", 9),
    ("horn", 10),
];
const CATRTB: Table = &[("ramark", 1), ("racon", 2), ("leading", 3)];
const CATSIT: Table = &[
    ("port_control", 1),
    ("port_entry_departure", 2),
    ("ipt", 3),
    ("berthing", 4),
    ("dock", 5),
    ("lock", 6),
    ("flood_barrage", 7),
    ("bridge_passage", 8),
    ("dredging", 9),
    ("traffic_control", 10),
];
const CATSIW: Table = &[
    ("danger", 1),
    ("maritime_obstruction", 2),
    ("cable", 3),
    ("military_practice", 4),
    ("distress", 5),
    ("weather", 6),
    ("storm", 7),
    ("ice", 8),
    ("time", 9),
    ("tide", 10),
    ("tidal_stream", 11),
    ("tide_gauge", 12),
    ("tide_scale", 13),
    ("diving", 14),
    ("water_level_gauge", 15),
];
const CATRSC: Table = &[
    ("lifeboat", 1),
    ("rocket", 2),
    ("lifeboat_rocket", 3),
    ("refuge_shipwrecked", 4),
    ("refuge_intertidal", 5),
    ("lifeboat_on_mooring", 6),
    ("radio", 7),
    ("first_aid", 8),
];
const CATPIL: Table = &[("cruising_vessel", 1), ("helicopter", 2), ("from_shore", 3)];
const CATOFP: Table = &[
    ("oil", 1),
    ("production", 2),
    ("observation", 3),
    ("alp", 4),
    ("salm", 5),
    ("mooring", 6),
    ("artificial_island", 7),
    ("fpso", 8),
    ("accommodation", 9),
    ("nccb", 10),
];
const CATMFA: Table = &[("crustaceans", 1), ("oysters_mussels", 2), ("fish", 3), ("seaweed", 4), ("pearl_culture", 5)];
const CATCRN: Table = &[("non-specific", 1), ("container", 2), ("sheerlegs", 3), ("travelling", 4), ("a-frame", 5)];
const CATDPG: Table =
    &[("general", 1), ("chemical", 2), ("nuclear", 3), ("explosives", 4), ("spoil", 5), ("vessel", 6)];
const CATTRK: Table = &[("fixed_marks", 1), ("no_fixed_marks", 2)];
const CATNAV: Table = &[("clearing", 1), ("transit", 2), ("leading", 3)];
const CATPLE: Table = &[("stake", 1), ("post", 3), ("tripodal", 4)];
const CATLMK: Table = &[
    ("cairn", 1),
    ("cemetery", 2),
    ("chimney", 3),
    ("dish_aerial", 4),
    ("flagstaff", 5),
    ("flare_stack", 6),
    ("mast", 7),
    ("windsock", 8),
    ("monument", 9),
    ("column", 10),
    ("memorial", 11),
    ("obelisk", 12),
    ("statue", 13),
    ("cross", 14),
    ("dome", 15),
    ("radar_scanner", 16),
    ("tower", 17),
    ("windmill", 18),
    ("windmotor", 19),
    ("spire", 20),
    ("minaret", 20),
    ("boulder", 21),
];
const FUNCTN: Table = &[
    ("harbour_master", 2),
    ("custom", 3),
    ("health", 4),
    ("hospital", 5),
    ("post_office", 6),
    ("hotel", 7),
    ("railway_station", 8),
    ("police_station", 9),
    ("water-police_station", 10),
    ("pilot_office", 11),
    ("pilot_lookout", 12),
    ("bank", 13),
    ("district_control", 14),
    ("transit_shed", 15),
    ("factory", 16),
    ("power_station", 17),
    ("administrative", 18),
    ("educational", 19),
    ("church", 20),
    ("chapel", 21),
    ("temple", 22),
    ("pagoda", 23),
    ("shinto_shrine", 24),
    ("buddhist_temple", 25),
    ("mosque", 26),
    ("marabout", 27),
    ("lookout", 28),
    ("communication", 29),
    ("television", 30),
    ("radio", 31),
    ("radar", 32),
    ("light_support", 33),
    ("microwave", 34),
    ("cooling", 35),
    ("observation", 36),
    ("time_ball", 37),
    ("clock", 38),
    ("control", 39),
    ("airship_mooring", 40),
    ("stadium", 41),
    ("bus_station", 42),
];
const CATHLK: Table = &[
    ("floating_restaurant", 1),
    ("historic", 2),
    ("museum", 3),
    ("accommodation", 4),
    ("floating_breakwater", 5),
];
const CATSIL: Table = &[("silo", 1), ("tank", 2), ("grain_elevator", 3), ("water_tower", 4)];
const CATFRY: Table = &[("free", 1), ("cable", 2), ("ice", 3)];
const CATRAS: Table = &[("surveillance", 1), ("coast", 2)];
const CATPRA: Table = &[
    ("quarry", 1),
    ("mine", 2),
    ("stockpile", 3),
    ("power_station", 4),
    ("refinery", 5),
    ("timber_yard", 6),
    ("factory", 7),
    ("tank_farm", 8),
    ("wind_farm", 9),
    ("slag_heap", 10),
];
const CATFIF: Table = &[("stake", 1), ("trap", 2), ("weir", 3), ("tunny", 4)];
const CATTSS: Table = &[("imo_adopted", 1), ("not_imo_adopted", 2)];
const CATFOR: Table =
    &[("castle", 1), ("fort", 2), ("battery", 3), ("blockhouse", 4), ("martello_tower", 5), ("redoubt", 6)];
const CATMPA: Table = &[("torpedo", 2), ("submarine", 3), ("firing", 4), ("mine-laying", 5), ("small_arms", 6)];
const CATWED: Table = &[("kelp", 1), ("sea_weed", 2), ("seagrass", 3), ("sargasso", 4)];
const CATWAT: Table = &[("breakers", 1), ("eddies", 2), ("overfalls", 3), ("tide_rips", 4), ("bombora", 5)];
const CATCHP: Table = &[("customs", 1), ("border", 2)];
const CATSEA: Table = &[
    ("gat", 2),
    ("bank", 3),
    ("deep", 4),
    ("bay", 5),
    ("trench", 6),
    ("basin", 7),
    ("flat", 8),
    ("reef", 9),
    ("ledge", 10),
    ("canyon", 11),
    ("narrows", 12),
    ("shoal", 13),
    ("knoll", 14),
    ("ridge", 15),
    ("seamount", 16),
    ("pinnacle", 17),
    ("abyssal_plain", 18),
    ("plateau", 19),
    ("spur", 20),
    ("shelf", 21),
    ("trough", 22),
    ("saddle", 23),
    ("abyssal_hills", 24),
    ("apron", 25),
    ("archipelagic_apron", 26),
    ("borderland", 27),
    ("continental_margin", 28),
    ("continental_rise", 29),
    ("escarpment", 30),
    ("fan", 31),
    ("fracture_zone", 32),
    ("gap", 33),
    ("guyot", 34),
    ("hill", 35),
    ("hole", 36),
    ("levee", 37),
    ("median_valley", 38),
    ("moat", 39),
    ("mountains", 40),
    ("peak", 41),
    ("province", 42),
    ("rise", 43),
    ("sea_channel", 44),
    ("seamount_chain", 45),
    ("shelf-edge", 46),
    ("sill", 47),
    ("slope", 48),
    ("terrace", 49),
    ("valley", 50),
    ("canal", 51),
    ("lake", 52),
    ("river", 53),
];

// --------------------------------------------------------------- classes

/// Allowed S-57 primitives of a class.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Prims {
    pub point: bool,
    pub line: bool,
    pub area: bool,
}

const P: Prims = Prims { point: true, line: false, area: false };
const L: Prims = Prims { point: false, line: true, area: false };
const A: Prims = Prims { point: false, line: false, area: true };
const PA: Prims = Prims { point: true, line: false, area: true };
const LA: Prims = Prims { point: false, line: true, area: true };
const PL: Prims = Prims { point: true, line: true, area: false };
const PLA: Prims = Prims { point: true, line: true, area: true };

pub struct ClassDef {
    /// `seamark:type` value.
    pub osm: &'static str,
    /// S-57 object class acronym.
    pub class: &'static str,
    pub prims: Prims,
    /// The class's category attribute (from `seamark:<type>:category`).
    cat: Option<(&'static str, Kind)>,
    /// Attributes every feature of this type gets.
    fixed: &'static [(&'static str, i64)],
}

const fn c(osm: &'static str, class: &'static str, prims: Prims) -> ClassDef {
    ClassDef { osm, class, prims, cat: None, fixed: &[] }
}
const fn ce(osm: &'static str, class: &'static str, prims: Prims, attr: &'static str, t: Table) -> ClassDef {
    ClassDef { osm, class, prims, cat: Some((attr, Kind::Enum(t))), fixed: &[] }
}
const fn cl(osm: &'static str, class: &'static str, prims: Prims, attr: &'static str, t: Table) -> ClassDef {
    ClassDef { osm, class, prims, cat: Some((attr, Kind::List(t))), fixed: &[] }
}

/// `seamark:type` → S-57 class.
pub const CLASSES: &[ClassDef] = &[
    // Buoys and beacons
    ce("buoy_lateral", "BOYLAT", P, "CATLAM", CATLAM),
    ce("buoy_cardinal", "BOYCAR", P, "CATCAM", CATCAM),
    c("buoy_safe_water", "BOYSAW", P),
    c("buoy_isolated_danger", "BOYISD", P),
    cl("buoy_special_purpose", "BOYSPP", P, "CATSPM", CATSPM),
    ce("buoy_installation", "BOYINB", P, "CATINB", CATINB),
    ce("beacon_lateral", "BCNLAT", P, "CATLAM", CATLAM),
    ce("beacon_cardinal", "BCNCAR", P, "CATCAM", CATCAM),
    c("beacon_safe_water", "BCNSAW", P),
    c("beacon_isolated_danger", "BCNISD", P),
    cl("beacon_special_purpose", "BCNSPP", P, "CATSPM", CATSPM),
    cl("daymark", "DAYMAR", P, "CATSPM", CATSPM),
    c("topmark", "TOPMAR", P),
    // Lights and signals
    cl("light_major", "LIGHTS", P, "CATLIT", CATLIT),
    cl("light_minor", "LIGHTS", P, "CATLIT", CATLIT),
    cl("light", "LIGHTS", P, "CATLIT", CATLIT),
    c("light_vessel", "LITVES", P),
    c("light_float", "LITFLT", P),
    ce("fog_signal", "FOGSIG", P, "CATFOG", CATFOG),
    c("radar_reflector", "RADRFL", P),
    ce("radar_transponder", "RTPBCN", P, "CATRTB", CATRTB),
    c("radio_station", "RDOSTA", P),
    cl("radar_station", "RADSTA", P, "CATRAS", CATRAS),
    cl("signal_station_traffic", "SISTAT", P, "CATSIT", CATSIT),
    cl("signal_station_warning", "SISTAW", P, "CATSIW", CATSIW),
    cl("rescue_station", "RSCSTA", P, "CATRSC", CATRSC),
    c("coastguard_station", "CGUSTA", P),
    ce("pilot_boarding", "PILBOP", PA, "CATPIL", CATPIL),
    // Landmarks and structures
    cl("landmark", "LNDMRK", P, "CATLMK", CATLMK),
    cl("building", "BUISGL", PA, "FUNCTN", FUNCTN),
    ce("silo_tank", "SILTNK", PA, "CATSIL", CATSIL),
    ce("tank", "SILTNK", PA, "CATSIL", CATSIL),
    ce("fortified_structure", "FORSTC", PLA, "CATFOR", CATFOR),
    ce("crane", "CRANES", PA, "CATCRN", CATCRN),
    cl("platform", "OFSPLF", PA, "CATOFP", CATOFP),
    ce("shoreline_construction", "SLCONS", PLA, "CATSLC", CATSLC),
    c("dyke", "DYKCON", LA),
    c("pontoon", "PONTON", LA),
    c("floating_dock", "FLODOC", LA),
    c("dry_dock", "DRYDOC", A),
    cl("hulk", "HULKES", PA, "CATHLK", CATHLK),
    // Dangers
    ce("wreck", "WRECKS", PA, "CATWRK", CATWRK),
    c("rock", "UWTROC", P),
    ce("obstruction", "OBSTRN", PLA, "CATOBS", CATOBS),
    ce("water_turbulence", "WATTUR", PLA, "CATWAT", CATWAT),
    c("sand_waves", "SNDWAV", PLA),
    c("spring", "SPRING", P),
    ce("weed_kelp", "WEDKLP", PA, "CATWED", CATWED),
    c("seabed_area", "SBDARE", PLA),
    // Mooring and harbour
    ce("mooring", "MORFAC", PLA, "CATMOR", CATMOR),
    ClassDef { osm: "dolphin", class: "MORFAC", prims: PA, cat: None, fixed: &[("CATMOR", 1)] },
    ce("pile", "PILPNT", P, "CATPLE", CATPLE),
    cl("harbour", "HRBFAC", PA, "CATHAF", CATHAF),
    c("harbour_basin", "HRBBSN", A),
    cl("small_craft_facility", "SMCFAC", PA, "CATSCF", CATSCF),
    c("berth", "BERTHS", PLA),
    cl("anchorage", "ACHARE", PA, "CATACH", CATACH),
    cl("anchor_berth", "ACHBRT", PA, "CATACH", CATACH),
    cl("bridge", "BRIDGE", PLA, "CATBRG", CATBRG),
    ce("gate", "GATCON", PLA, "CATGAT", CATGAT),
    c("lock_basin", "LOKBSN", A),
    ce("checkpoint", "CHKPNT", PA, "CATCHP", CATCHP),
    c("distance_mark", "DISMAR", P),
    // Routes and areas
    c("fairway", "FAIRWY", A),
    ce("recommended_track", "RECTRC", LA, "CATTRK", CATTRK),
    ce("navigation_line", "NAVLNE", L, "CATNAV", CATNAV),
    cl("restricted_area", "RESARE", A, "CATREA", CATREA),
    cl("military_area", "MIPARE", PA, "CATMPA", CATMPA),
    ce("cable_submarine", "CBLSUB", L, "CATCBL", CATCBL),
    ce("cable_overhead", "CBLOHD", L, "CATCBL", CATCBL),
    c("cable_area", "CBLARE", A),
    cl("pipeline_submarine", "PIPSOL", PL, "CATPIP", CATPIP),
    cl("pipeline_overhead", "PIPOHD", L, "CATPIP", CATPIP),
    cl("pipeline_area", "PIPARE", PA, "CATPIP", CATPIP),
    c("dredged_area", "DRGARE", A),
    cl("dumping_ground", "DMPGRD", PA, "CATDPG", CATDPG),
    cl("marine_farm", "MARCUL", PLA, "CATMFA", CATMFA),
    ce("fishing_facility", "FSHFAC", PLA, "CATFIF", CATFIF),
    ce("production_area", "PRDARE", PA, "CATPRA", CATPRA),
    c("seaplane_landing_area", "SPLARE", PA),
    c("submarine_transit_lane", "SUBTLN", A),
    ce("ferry_route", "FERYRT", LA, "CATFRY", CATFRY),
    ce("sea_area", "SEAARE", PA, "CATSEA", CATSEA),
    // Traffic separation schemes and routeing
    c("separation_zone", "TSEZNE", A),
    c("separation_line", "TSELNE", L),
    ce("separation_lane", "TSSLPT", A, "CATTSS", CATTSS),
    ce("separation_boundary", "TSSBND", L, "CATTSS", CATTSS),
    ce("separation_crossing", "TSSCRS", A, "CATTSS", CATTSS),
    ce("separation_roundabout", "TSSRON", A, "CATTSS", CATTSS),
    ce("inshore_traffic_zone", "ISTZNE", A, "CATTSS", CATTSS),
    c("precautionary_area", "PRCARE", PA),
    c("deep_water_route_centreline", "DWRTCL", L),
    c("deep_water_route_part", "DWRTPT", A),
    c("two-way_route_part", "TWRTPT", A),
    c("recommended_route_centreline", "RCRTCL", L),
    c("recommended_traffic_lane", "RCTLPT", PA),
];

pub fn class_def(seamark_type: &str) -> Option<&'static ClassDef> {
    CLASSES.iter().find(|c| c.osm == seamark_type)
}

/// `seamark:<type>:<key>` → S-57 attribute, for every class.
const ATTRS: &[(&str, &str, Kind)] = &[
    ("colour", "COLOUR", Kind::List(COLOUR)),
    ("colour_pattern", "COLPAT", Kind::List(COLPAT)),
    ("height", "HEIGHT", Kind::Num),
    ("elevation", "ELEVAT", Kind::Num),
    ("water_level", "WATLEV", Kind::Enum(WATLEV)),
    ("depth", "VALSOU", Kind::Num),
    ("value_of_sounding", "VALSOU", Kind::Num),
    ("clearance_height", "VERCLR", Kind::Num),
    ("clearance_height_closed", "VERCCL", Kind::Num),
    ("clearance_height_open", "VERCOP", Kind::Num),
    ("clearance_width", "HORCLR", Kind::Num),
    ("orientation", "ORIENT", Kind::Num),
    ("conspicuity", "CONVIS", Kind::Enum(CONVIS)),
    ("reflectivity", "CONRAD", Kind::Enum(CONRAD)),
    ("function", "FUNCTN", Kind::List(FUNCTN)),
    ("restriction", "RESTRN", Kind::List(RESTRN)),
    ("product", "PRODCT", Kind::List(PRODCT)),
    ("status", "STATUS", Kind::List(STATUS)),
    ("construction", "NATCON", Kind::List(NATCON)),
    ("condition", "CONDTN", Kind::Enum(CONDTN)),
    ("system", "MARSYS", Kind::Enum(MARSYS)),
    ("surface", "NATSUR", Kind::List(NATSUR)),
    ("surface_qualification", "NATQUA", Kind::List(NATQUA)),
    ("traffic_flow", "TRAFIC", Kind::Enum(TRAFIC)),
    ("channel", "COMCHA", Kind::Str),
    ("information", "INFORM", Kind::Str),
    ("period", "SIGPER", Kind::Num),
    ("group", "SIGGRP", Kind::Group),
    ("sequence", "SIGSEQ", Kind::Str),
    ("range", "VALNMR", Kind::Num),
    ("radius", "RADIUS", Kind::Num),
    ("minimum_depth", "DRVAL1", Kind::Num),
    ("maximum_depth", "DRVAL2", Kind::Num),
    ("vertical_length", "VERLEN", Kind::Num),
    ("horizontal_length", "HORLEN", Kind::Num),
    ("horizontal_width", "HORWID", Kind::Num),
    ("multiple", "MLTYLT", Kind::Int),
    ("character", "LITCHR", Kind::LitChr),
    ("exhibition", "EXCLIT", Kind::Enum(EXCLIT)),
    ("visibility", "LITVIS", Kind::List(LITVIS)),
    ("sector_start", "SECTR1", Kind::Num),
    ("sector_end", "SECTR2", Kind::Num),
];

/// Attributes also read from `seamark:<key>` when not given per object.
const SHARED: &[&str] = &["water_level", "status", "construction", "conspicuity", "condition", "information", "reflectivity"];

// ------------------------------------------------------------- matching

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric() || *c == '+').flat_map(char::to_lowercase).collect()
}

fn lookup(t: Table, v: &str) -> Option<i64> {
    let n = norm(v);
    t.iter().find(|(k, _)| norm(k) == n).map(|&(_, c)| c)
}

/// Leading number of a value like "12.5", "12,5 m" or "8 nm".
fn parse_num(s: &str) -> Option<f64> {
    let s = s.trim().replace(',', ".");
    let end = s
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || (i == 0 && (c == '-' || c == '+'))))
        .map(|(i, _)| i)
        .unwrap_or(s.len());
    s[..end].parse().ok().filter(|v: &f64| v.is_finite())
}

/// "2" → "(2)", "2+1" → "(2+1)", "(3)" stays.
fn format_group(s: &str) -> String {
    let s = s.trim();
    if s.starts_with('(') { s.to_string() } else { format!("({s})") }
}

/// Splits "Fl(2)" / "Q(6)+LFl" into the LITCHR code and the group, if any.
pub fn parse_litchr(s: &str) -> (Option<i64>, Option<String>) {
    let mut chr = String::new();
    let mut groups = Vec::new();
    let mut depth = 0;
    let mut g = String::new();
    for ch in s.chars() {
        match ch {
            '(' => {
                depth += 1;
                g.clear();
            }
            ')' if depth > 0 => {
                depth -= 1;
                groups.push(format!("({g})"));
            }
            _ if depth > 0 => g.push(ch),
            '.' | ' ' => {}
            _ => chr.push(ch),
        }
    }
    let code = LITCHR
        .iter()
        .find(|(k, _)| *k == chr)
        .or_else(|| LITCHR.iter().find(|(k, _)| k.eq_ignore_ascii_case(&chr)))
        .map(|&(_, c)| c);
    let group = (!groups.is_empty()).then(|| groups.concat());
    (code, group)
}

/// Converts one OSM value; unknown enumerations are counted in `stats`.
fn convert(kind: Kind, acronym: &str, v: &str, stats: &mut MapStats) -> Option<Val> {
    let unknown = |stats: &mut MapStats, x: &str| {
        *stats.unknown_values.entry(format!("{acronym}={x}")).or_default() += 1;
    };
    match kind {
        Kind::Num => parse_num(v).map(Val::Num),
        Kind::Int => parse_num(v).map(|n| Val::Int(n.round() as i64)),
        Kind::Str => Some(Val::Str(v.trim().to_string())).filter(|s| *s != Val::Str(String::new())),
        Kind::Group => Some(Val::Str(format_group(v))),
        Kind::Enum(t) => {
            let first = v.split(';').next().unwrap_or("");
            let r = lookup(t, first);
            if r.is_none() {
                unknown(stats, first);
            }
            r.map(Val::Int)
        }
        Kind::List(t) => {
            let mut codes = Vec::new();
            for part in v.split(';').map(str::trim).filter(|p| !p.is_empty()) {
                match lookup(t, part) {
                    Some(c) => codes.push(c.to_string()),
                    None => unknown(stats, part),
                }
            }
            (!codes.is_empty()).then(|| Val::Str(format!("[{}]", codes.join(","))))
        }
        Kind::LitChr => {
            let (code, _) = parse_litchr(v);
            if code.is_none() {
                unknown(stats, v);
            }
            code.map(Val::Int)
        }
    }
}

fn set(attrs: &mut Vec<(&'static str, Val)>, k: &'static str, v: Val) {
    if let Some(slot) = attrs.iter_mut().find(|(a, _)| *a == k) {
        slot.1 = v;
    } else {
        attrs.push((k, v));
    }
}

/// Reads the attributes under the first of `prefixes` (e.g.
/// "seamark:light:1:", "seamark:light:") that has each key.
fn read_attrs(
    e: &Element,
    prefixes: &[&str],
    class: &str,
    cat: Option<(&'static str, Kind)>,
    stats: &mut MapStats,
) -> Vec<(&'static str, Val)> {
    let get = |key: &str| prefixes.iter().find_map(|p| e.tag(&format!("{p}{key}")));
    let mut attrs = Vec::new();
    if let Some((acr, kind)) = cat {
        if let Some(v) = get("category") {
            if let Some(val) = convert(kind, acr, v, stats) {
                set(&mut attrs, acr, val);
            }
        }
    }
    let shape = match class {
        c if c.starts_with("BOY") => Some(("BOYSHP", BOYSHP)),
        c if c.starts_with("BCN") => Some(("BCNSHP", BCNSHP)),
        "TOPMAR" | "DAYMAR" => Some(("TOPSHP", TOPSHP)),
        _ => None,
    };
    if let (Some((acr, t)), Some(v)) = (shape, get("shape")) {
        if let Some(val) = convert(Kind::Enum(t), acr, v, stats) {
            set(&mut attrs, acr, val);
        }
    }
    for &(key, acr, kind) in ATTRS {
        let acr = match (key, class) {
            ("range", "FOGSIG" | "RTPBCN" | "RADSTA") => "VALMXR",
            _ => acr,
        };
        if attrs.iter().any(|(a, _)| *a == acr) {
            continue;
        }
        if let Some(v) = get(key) {
            if let Some(val) = convert(kind, acr, v, stats) {
                set(&mut attrs, acr, val);
            }
        }
    }
    // A group given only inside the character ("Fl(2)").
    if !attrs.iter().any(|(a, _)| *a == "SIGGRP") {
        if let Some(g) = get("character").and_then(|v| parse_litchr(v).1) {
            set(&mut attrs, "SIGGRP", Val::Str(g));
        }
    }
    attrs
}

fn name(e: &Element, seamark_type: Option<&str>) -> Option<String> {
    seamark_type
        .and_then(|t| e.tag(&format!("seamark:{t}:name")))
        .or_else(|| e.tag("seamark:name"))
        .or_else(|| e.tag("name"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

// ------------------------------------------------------------- features

/// Feature id: the OSM id with the element type and a sub-feature index, so
/// the same object gets the same id in every tile.
pub fn feature_id(t: OsmType, osm_id: i64, sub: u64) -> u64 {
    let kind = match t {
        OsmType::Node => 0,
        OsmType::Way => 1,
        OsmType::Relation => 2,
    };
    ((osm_id.max(0) as u64) << 8) | (kind << 6) | sub.min(63)
}

const SUB_TOPMARK: u64 = 1;
const SUB_DAYMARK: u64 = 2;
const SUB_FOG: u64 = 3;
const SUB_RADAR_REFLECTOR: u64 = 4;
const SUB_TRANSPONDER: u64 = 5;
const SUB_LIGHT0: u64 = 8;

/// S-57 layer name: the class, with a geometry suffix for the classes the
/// viewer tells apart by layer name (land, sea and land region names).
pub fn layer_name(class: &str, geom: &Geom) -> String {
    match class {
        "LNDARE" | "SEAARE" | "LNDRGN" => {
            let sfx = match geom {
                Geom::Point(_) => "POINT",
                Geom::Lines(_) => "LINE",
                Geom::Polygons(_) => "POLYGON",
            };
            format!("{class}_{sfx}")
        }
        _ => class.to_string(),
    }
}

fn is_closed(l: &[Pt]) -> bool {
    l.len() >= 4 && l.first() == l.last()
}

/// The geometry for a class from the element's, or None if it does not fit.
fn geometry_for(e: &Element, prims: Prims, force_line: bool) -> Option<Geom> {
    let area_point = |polys: &[Polygon]| {
        let biggest = polys.iter().max_by(|a, b| {
            super::geom::signed_area(&a[0]).abs().total_cmp(&super::geom::signed_area(&b[0]).abs())
        })?;
        label_point(biggest).map(Geom::Point)
    };
    match &e.geom {
        OsmGeom::Point(p) => prims.point.then_some(Geom::Point(*p)),
        OsmGeom::Line(l) => {
            let closed = is_closed(l);
            if closed && prims.area && !force_line {
                let mut ring = l[..l.len() - 1].to_vec();
                if super::geom::signed_area(&ring) < 0.0 {
                    ring.reverse();
                }
                Some(Geom::Polygons(vec![vec![ring]]))
            } else if prims.line {
                Some(Geom::Lines(vec![l.clone()]))
            } else if prims.point && closed {
                area_point(&[vec![l[..l.len() - 1].to_vec()]])
            } else if prims.point {
                Some(Geom::Point(l[l.len() / 2]))
            } else if prims.area && closed {
                let ring = l[..l.len() - 1].to_vec();
                Some(Geom::Polygons(vec![vec![ring]]))
            } else {
                None
            }
        }
        OsmGeom::Area(polys) => {
            if prims.area {
                Some(Geom::Polygons(polys.clone()))
            } else if prims.line {
                let lines = polys
                    .iter()
                    .flatten()
                    .map(|r| {
                        let mut r = r.clone();
                        r.push(r[0]);
                        r
                    })
                    .collect();
                Some(Geom::Lines(lines))
            } else {
                area_point(polys)
            }
        }
        OsmGeom::None => None,
    }
}

/// A representative point of a feature's geometry for attached signals.
fn anchor(g: &Geom) -> Option<Pt> {
    match g {
        Geom::Point(p) => Some(*p),
        Geom::Lines(ls) => ls.first().map(|l| l[l.len() / 2]),
        Geom::Polygons(ps) => ps.first().and_then(label_point),
    }
}

fn has_prefix(e: &Element, prefix: &str) -> bool {
    e.tags.keys().any(|k| k.starts_with(prefix))
}

/// The light sectors: `seamark:light:N:*` for each N, falling back to the
/// unnumbered `seamark:light:*` keys, or one light from those alone.
fn lights(e: &Element, at: Pt, name: Option<&str>, major: bool, stats: &mut MapStats) -> Vec<Feature> {
    let mut nums: Vec<u32> = e
        .tags
        .keys()
        .filter_map(|k| k.strip_prefix("seamark:light:")?.split(':').next()?.parse().ok())
        .collect::<HashSet<u32>>()
        .into_iter()
        .collect();
    nums.sort();
    let cat = Some(("CATLIT", Kind::List(CATLIT)));
    let sectors: Vec<(u64, Vec<(&'static str, Val)>)> = if nums.is_empty() {
        vec![(0, read_attrs(e, &["seamark:light:"], "LIGHTS", cat, stats))]
    } else {
        nums.iter()
            .map(|n| {
                let own = format!("seamark:light:{n}:");
                (*n as u64, read_attrs(e, &[own.as_str(), "seamark:light:"], "LIGHTS", cat, stats))
            })
            .collect()
    };
    sectors
        .into_iter()
        .map(|(n, mut attrs)| {
            if let Some(nm) = name {
                set(&mut attrs, "OBJNAM", Val::Str(nm.to_string()));
            }
            let range = attrs.iter().find(|(a, _)| *a == "VALNMR").and_then(|(_, v)| match v {
                Val::Num(x) => Some(*x),
                _ => None,
            });
            Feature {
                layer: "LIGHTS".into(),
                id: feature_id(e.osm_type, e.id, SUB_LIGHT0 + n),
                geom: Geom::Point(at),
                attrs,
                overview: major || range.is_some_and(|r| r >= 10.0),
            }
        })
        .collect()
}

/// All S-57 features for one OSM element (coastline is handled separately).
pub fn map_element(e: &Element, stats: &mut MapStats) -> Vec<Feature> {
    let mut out = Vec::new();
    let st = e.tag("seamark:type");
    let (def, prefix) = match st {
        Some(t) => match class_def(t) {
            Some(d) => (d, t.to_string()),
            None => {
                *stats.unknown_types.entry(t.to_string()).or_default() += 1;
                return out;
            }
        },
        None => match extra_def(e) {
            Some((d, p)) => (d, p.to_string()),
            None => return out,
        },
    };
    let force_line = e.tag("area") == Some("no");
    let Some(geom) = geometry_for(e, def.prims, force_line) else {
        *stats.no_geometry.entry(def.class.to_string()).or_default() += 1;
        return out;
    };
    let nm = name(e, st);
    let is_light = def.class == "LIGHTS";
    let at = anchor(&geom);

    if is_light {
        if let Some(p) = at {
            out.extend(lights(e, p, nm.as_deref(), def.osm == "light_major", stats));
        }
    } else {
        let p1 = format!("seamark:{prefix}:");
        let mut attrs = read_attrs(e, &[p1.as_str()], def.class, def.cat, stats);
        for &k in SHARED {
            if attrs.iter().any(|(a, _)| ATTRS.iter().any(|&(kk, acr, _)| kk == k && acr == *a)) {
                continue;
            }
            if let Some(&(_, acr, kind)) = ATTRS.iter().find(|(kk, _, _)| *kk == k) {
                if let Some(v) = e.tag(&format!("seamark:{k}")) {
                    if let Some(val) = convert(kind, acr, v, stats) {
                        set(&mut attrs, acr, val);
                    }
                }
            }
        }
        if matches!(def.class, "UWTROC" | "WRECKS" | "OBSTRN") && !attrs.iter().any(|(a, _)| *a == "VALSOU") {
            if let Some(d) = e.tag("depth").and_then(parse_num) {
                set(&mut attrs, "VALSOU", Val::Num(d));
            }
        }
        for &(k, v) in def.fixed {
            set(&mut attrs, k, Val::Int(v));
        }
        if let Some(nm) = &nm {
            set(&mut attrs, "OBJNAM", Val::Str(nm.clone()));
        }
        out.push(Feature {
            layer: layer_name(def.class, &geom),
            id: feature_id(e.osm_type, e.id, 0),
            geom: geom.clone(),
            attrs,
            overview: matches!(def.class, "LITVES"),
        });
        if let Some(p) = at {
            if has_prefix(e, "seamark:light:") {
                out.extend(lights(e, p, None, false, stats));
            }
        }
    }

    // Equipment on the structure: separate point features at its position.
    let Some(p) = at else { return out };
    let mut sub = |class: &'static str, osm: &str, sub: u64, cat: Option<(&'static str, Kind)>, stats: &mut MapStats| {
        let px = format!("seamark:{osm}:");
        let attrs = read_attrs(e, &[px.as_str()], class, cat, stats);
        out.push(Feature {
            layer: class.into(),
            id: feature_id(e.osm_type, e.id, sub),
            geom: Geom::Point(p),
            attrs,
            overview: false,
        });
    };
    if def.class != "TOPMAR" && has_prefix(e, "seamark:topmark:") {
        sub("TOPMAR", "topmark", SUB_TOPMARK, None, stats);
    }
    if def.class != "DAYMAR" && has_prefix(e, "seamark:daymark:") {
        sub("DAYMAR", "daymark", SUB_DAYMARK, Some(("CATSPM", Kind::List(CATSPM))), stats);
    }
    if def.class != "FOGSIG" && has_prefix(e, "seamark:fog_signal") {
        sub("FOGSIG", "fog_signal", SUB_FOG, Some(("CATFOG", Kind::Enum(CATFOG))), stats);
    }
    if def.class != "RADRFL" && (has_prefix(e, "seamark:radar_reflector")) && e.tag("seamark:radar_reflector") != Some("no") {
        sub("RADRFL", "radar_reflector", SUB_RADAR_REFLECTOR, None, stats);
    }
    if def.class != "RTPBCN" && has_prefix(e, "seamark:radar_transponder") {
        sub("RTPBCN", "radar_transponder", SUB_TRANSPONDER, Some(("CATRTB", Kind::Enum(CATRTB))), stats);
    }
    out
}

/// Classes for useful elements without `seamark:type`, with the
/// `seamark:<prefix>:` their seamark attributes (if any) would use.
fn extra_def(e: &Element) -> Option<(&'static ClassDef, &'static str)> {
    static PIER: ClassDef = ClassDef { osm: "", class: "SLCONS", prims: PLA, cat: None, fixed: &[("CATSLC", 4)] };
    static BREAKWATER: ClassDef =
        ClassDef { osm: "", class: "SLCONS", prims: PLA, cat: None, fixed: &[("CATSLC", 1)] };
    static GROYNE: ClassDef = ClassDef { osm: "", class: "SLCONS", prims: PLA, cat: None, fixed: &[("CATSLC", 2)] };
    static LOCK_GATE: ClassDef = ClassDef { osm: "", class: "GATCON", prims: PL, cat: None, fixed: &[("CATGAT", 4)] };
    static ISLAND: ClassDef = ClassDef { osm: "", class: "LNDRGN", prims: P, cat: None, fixed: &[] };
    static BAY: ClassDef = ClassDef { osm: "", class: "SEAARE", prims: P, cat: None, fixed: &[("CATSEA", 5)] };
    static STRAIT: ClassDef = ClassDef { osm: "", class: "SEAARE", prims: P, cat: None, fixed: &[("CATSEA", 12)] };
    match (e.tag("man_made"), e.tag("place"), e.tag("natural"), e.tag("waterway")) {
        (Some("pier"), ..) => Some((&PIER, "shoreline_construction")),
        (Some("breakwater"), ..) => Some((&BREAKWATER, "shoreline_construction")),
        (Some("groyne"), ..) => Some((&GROYNE, "shoreline_construction")),
        (_, Some("island" | "islet"), ..) if e.tag("name").is_some() => Some((&ISLAND, "land_region")),
        (_, _, Some("bay"), _) if e.tag("name").is_some() => Some((&BAY, "sea_area")),
        (_, _, Some("strait"), _) if e.tag("name").is_some() => Some((&STRAIT, "sea_area")),
        (_, _, _, Some("lock_gate")) => Some((&LOCK_GATE, "gate")),
        _ if e.tag("bridge").is_some() && has_prefix(e, "seamark:bridge:") => Some((class_def("bridge")?, "bridge")),
        _ => None,
    }
}

/// Whether an extra (non-seamark) feature belongs on the overview level.
pub fn overview_extra(f: &Feature) -> bool {
    matches!(f.layer.as_str(), "LNDRGN_POINT" | "SEAARE_POINT")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn node(tags: &[(&str, &str)]) -> Element {
        Element {
            osm_type: OsmType::Node,
            id: 42,
            tags: tags.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<HashMap<_, _>>(),
            geom: OsmGeom::Point([18.9, 59.3]),
        }
    }

    fn map(tags: &[(&str, &str)]) -> (Vec<Feature>, MapStats) {
        let mut st = MapStats::default();
        let f = map_element(&node(tags), &mut st);
        (f, st)
    }

    fn get<'a>(fs: &'a [Feature], layer: &str) -> &'a Feature {
        fs.iter().find(|f| f.layer == layer).unwrap_or_else(|| panic!("no {layer} in {fs:?}"))
    }

    #[test]
    fn every_table_value_is_unique_after_normalising() {
        for t in [
            COLOUR, COLPAT, BOYSHP, BCNSHP, TOPSHP, CATLAM, CATCAM, CATSPM, CATLIT, EXCLIT, LITVIS, WATLEV, STATUS,
            CATWRK, CATOBS, CATMOR, CATHAF, CATSCF, CATACH, CATREA, RESTRN, CATBRG, CATGAT, CATSLC, CATFOG, CATLMK,
            FUNCTN, CATSEA, PRODCT, NATSUR,
        ] {
            let mut seen = HashMap::new();
            for (k, v) in t {
                if let Some(old) = seen.insert(norm(k), *v) {
                    assert_eq!(old, *v, "{k} maps to two codes");
                }
            }
        }
        let mut classes = HashSet::new();
        for c in CLASSES {
            assert!(classes.insert(c.osm), "duplicate {}", c.osm);
            assert_eq!(c.class.len(), 6, "{}", c.class);
        }
    }

    #[test]
    fn lateral_buoy_with_topmark_and_light() {
        let (f, st) = map(&[
            ("seamark:type", "buoy_lateral"),
            ("seamark:name", "Grönskär 3"),
            ("seamark:buoy_lateral:category", "starboard"),
            ("seamark:buoy_lateral:colour", "green"),
            ("seamark:buoy_lateral:shape", "conical"),
            ("seamark:buoy_lateral:system", "iala-a"),
            ("seamark:topmark:shape", "cone, point up"),
            ("seamark:topmark:colour", "green"),
            ("seamark:light:character", "Fl"),
            ("seamark:light:colour", "green"),
            ("seamark:light:period", "3"),
            ("seamark:radar_reflector", "yes"),
        ]);
        assert!(st.unknown_values.is_empty(), "{:?}", st.unknown_values);
        assert_eq!(f.len(), 4);
        let b = get(&f, "BOYLAT");
        assert_eq!(b.attr("CATLAM"), Some(&Val::Int(2)));
        assert_eq!(b.attr("COLOUR"), Some(&Val::Str("[4]".into())));
        assert_eq!(b.attr("BOYSHP"), Some(&Val::Int(1)));
        assert_eq!(b.attr("MARSYS"), Some(&Val::Int(1)));
        assert_eq!(b.attr("OBJNAM"), Some(&Val::Str("Grönskär 3".into())));
        let t = get(&f, "TOPMAR");
        assert_eq!(t.attr("TOPSHP"), Some(&Val::Int(1)));
        assert_eq!(t.attr("COLOUR"), Some(&Val::Str("[4]".into())));
        let l = get(&f, "LIGHTS");
        assert_eq!(l.attr("LITCHR"), Some(&Val::Int(2)));
        assert_eq!(l.attr("SIGPER"), Some(&Val::Num(3.0)));
        assert_eq!(l.attr("COLOUR"), Some(&Val::Str("[4]".into())));
        assert!(get(&f, "RADRFL").geom == b.geom);
        // All at the same point, distinct stable ids.
        assert!(f.iter().all(|x| x.geom == Geom::Point([18.9, 59.3])));
        let ids: HashSet<u64> = f.iter().map(|x| x.id).collect();
        assert_eq!(ids.len(), f.len());
        assert_eq!(b.id, feature_id(OsmType::Node, 42, 0));
    }

    #[test]
    fn cardinal_beacon() {
        let (f, _) = map(&[
            ("seamark:type", "beacon_cardinal"),
            ("seamark:beacon_cardinal:category", "north"),
            ("seamark:beacon_cardinal:colour", "black;yellow"),
            ("seamark:beacon_cardinal:colour_pattern", "horizontal"),
            ("seamark:beacon_cardinal:shape", "stake, pole, perch, post"),
            ("seamark:topmark:shape", "2 cones up"),
        ]);
        let b = get(&f, "BCNCAR");
        assert_eq!(b.attr("CATCAM"), Some(&Val::Int(1)));
        assert_eq!(b.attr("COLOUR"), Some(&Val::Str("[2,6]".into())));
        assert_eq!(b.attr("COLPAT"), Some(&Val::Str("[1]".into())));
        assert_eq!(b.attr("BCNSHP"), Some(&Val::Int(1)));
        assert_eq!(get(&f, "TOPMAR").attr("TOPSHP"), Some(&Val::Int(13)));
    }

    #[test]
    fn sector_light() {
        let (f, _) = map(&[
            ("seamark:type", "light_minor"),
            ("seamark:name", "Fjärdlång"),
            ("seamark:light:character", "Oc"),
            ("seamark:light:period", "6"),
            ("seamark:light:height", "12"),
            ("seamark:light:1:colour", "red"),
            ("seamark:light:1:sector_start", "10"),
            ("seamark:light:1:sector_end", "45.5"),
            ("seamark:light:1:range", "6"),
            ("seamark:light:2:colour", "white"),
            ("seamark:light:2:sector_start", "45.5"),
            ("seamark:light:2:sector_end", "80"),
            ("seamark:light:2:range", "11"),
            ("seamark:light:2:character", "Iso"),
        ]);
        assert_eq!(f.len(), 2);
        let (a, b) = (&f[0], &f[1]);
        assert_eq!(a.attr("COLOUR"), Some(&Val::Str("[3]".into())));
        assert_eq!(a.attr("SECTR1"), Some(&Val::Num(10.0)));
        assert_eq!(a.attr("SECTR2"), Some(&Val::Num(45.5)));
        assert_eq!(a.attr("LITCHR"), Some(&Val::Int(8)));
        assert_eq!(a.attr("SIGPER"), Some(&Val::Num(6.0)));
        assert_eq!(a.attr("HEIGHT"), Some(&Val::Num(12.0)));
        assert_eq!(a.attr("VALNMR"), Some(&Val::Num(6.0)));
        assert_eq!(b.attr("LITCHR"), Some(&Val::Int(7)));
        assert_eq!(b.attr("VALNMR"), Some(&Val::Num(11.0)));
        assert!(!a.overview && b.overview);
        assert_eq!(a.attr("OBJNAM"), Some(&Val::Str("Fjärdlång".into())));
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn light_characters() {
        assert_eq!(parse_litchr("Fl"), (Some(2), None));
        assert_eq!(parse_litchr("Fl(2)"), (Some(2), Some("(2)".into())));
        assert_eq!(parse_litchr("Al.Oc"), (Some(17), None));
        assert_eq!(parse_litchr("Al.FFl"), (Some(29), None));
        assert_eq!(parse_litchr("Q(6)+LFl"), (Some(25), Some("(6)".into())));
        assert_eq!(parse_litchr("VQ+LFl"), (Some(26), None));
        assert_eq!(parse_litchr("FLFl"), (Some(16), None));
        assert_eq!(parse_litchr("FlLFl"), (Some(14), None));
        assert_eq!(parse_litchr("iso"), (Some(7), None));
        assert_eq!(parse_litchr("Mo(A)"), (Some(12), Some("(A)".into())));
        assert_eq!(parse_litchr("xyz").0, None);
        let (f, _) = map(&[("seamark:type", "light_major"), ("seamark:light:character", "Fl(3)"), ("seamark:light:group", "3")]);
        assert_eq!(f[0].attr("SIGGRP"), Some(&Val::Str("(3)".into())));
        assert!(f[0].overview);
        let (f, _) = map(&[("seamark:type", "light_minor"), ("seamark:light:character", "Fl(2+1)")]);
        assert_eq!(f[0].attr("SIGGRP"), Some(&Val::Str("(2+1)".into())));
    }

    #[test]
    fn light_without_light_tags_still_emitted() {
        let (f, _) = map(&[("seamark:type", "light_minor")]);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].layer, "LIGHTS");
    }

    #[test]
    fn dangers() {
        let (f, _) = map(&[("seamark:type", "rock"), ("seamark:rock:water_level", "awash"), ("depth", "0.5")]);
        assert_eq!(f[0].layer, "UWTROC");
        assert_eq!(f[0].attr("WATLEV"), Some(&Val::Int(5)));
        assert_eq!(f[0].attr("VALSOU"), Some(&Val::Num(0.5)));
        let (f, _) = map(&[("seamark:type", "wreck"), ("seamark:wreck:category", "dangerous")]);
        assert_eq!(f[0].attr("CATWRK"), Some(&Val::Int(2)));
        let (f, _) = map(&[("seamark:type", "obstruction"), ("seamark:obstruction:category", "foul_ground"), ("seamark:water_level", "submerged")]);
        assert_eq!(f[0].attr("CATOBS"), Some(&Val::Int(7)));
        assert_eq!(f[0].attr("WATLEV"), Some(&Val::Int(3)));
    }

    #[test]
    fn special_purpose_list_and_unknowns() {
        let (f, st) = map(&[
            ("seamark:type", "buoy_special_purpose"),
            ("seamark:buoy_special_purpose:category", "speed_limit;no_anchoring;bogus"),
            ("seamark:buoy_special_purpose:colour", "yellow"),
            ("seamark:buoy_special_purpose:shape", "spar"),
        ]);
        let b = get(&f, "BOYSPP");
        assert_eq!(b.attr("CATSPM"), Some(&Val::Str("[25,20]".into())));
        assert_eq!(b.attr("BOYSHP"), Some(&Val::Int(5)));
        assert_eq!(st.unknown_values.get("CATSPM=bogus"), Some(&1));
        let (f, st) = map(&[("seamark:type", "flying_saucer")]);
        assert!(f.is_empty());
        assert_eq!(st.unknown_types.get("flying_saucer"), Some(&1));
    }

    #[test]
    fn areas_and_lines() {
        let mut st = MapStats::default();
        let sq = vec![[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
        let mut e = node(&[("seamark:type", "restricted_area"), ("seamark:restricted_area:category", "nature_reserve"), ("seamark:restricted_area:restriction", "no_entry;no_anchoring")]);
        e.osm_type = OsmType::Way;
        e.geom = OsmGeom::Line(sq.clone());
        let f = map_element(&e, &mut st);
        assert_eq!(f[0].layer, "RESARE");
        let Geom::Polygons(p) = &f[0].geom else { panic!() };
        assert!(super::super::geom::signed_area(&p[0][0]) > 0.0, "exterior counter-clockwise");
        assert_eq!(f[0].attr("CATREA"), Some(&Val::Str("[4]".into())));
        assert_eq!(f[0].attr("RESTRN"), Some(&Val::Str("[7,1]".into())));
        assert_eq!(f[0].id, feature_id(OsmType::Way, 42, 0));

        // An open way of an area-only class has no usable geometry.
        e.geom = OsmGeom::Line(sq[..3].to_vec());
        assert!(map_element(&e, &mut st).is_empty());
        assert_eq!(st.no_geometry.get("RESARE"), Some(&1));

        let mut cable = node(&[("seamark:type", "cable_submarine"), ("seamark:cable_submarine:category", "power")]);
        cable.geom = OsmGeom::Line(sq[..3].to_vec());
        let f = map_element(&cable, &mut st);
        assert!(matches!(f[0].geom, Geom::Lines(_)));
        assert_eq!(f[0].attr("CATCBL"), Some(&Val::Int(1)));

        // A landmark drawn as a building outline becomes a point.
        let mut lm = node(&[("seamark:type", "landmark"), ("seamark:landmark:category", "tower"), ("seamark:landmark:function", "church")]);
        lm.geom = OsmGeom::Area(vec![vec![sq[..4].to_vec()]]);
        let f = map_element(&lm, &mut st);
        assert_eq!(f[0].layer, "LNDMRK");
        assert_eq!(f[0].attr("CATLMK"), Some(&Val::Str("[17]".into())));
        assert_eq!(f[0].attr("FUNCTN"), Some(&Val::Str("[20]".into())));
    }

    #[test]
    fn gates_bridges_and_extras() {
        let (f, _) = map(&[("seamark:type", "gate"), ("seamark:gate:category", "lock")]);
        assert_eq!(f[0].layer, "GATCON");
        assert_eq!(f[0].attr("CATGAT"), Some(&Val::Int(4)));
        let (f, _) = map(&[("waterway", "lock_gate")]);
        assert_eq!(f[0].attr("CATGAT"), Some(&Val::Int(4)));
        let (f, _) = map(&[("seamark:type", "bridge"), ("seamark:bridge:category", "opening;bascule"), ("seamark:bridge:clearance_height", "18.5 m"), ("seamark:bridge:clearance_height_closed", "4")]);
        assert_eq!(f[0].attr("CATBRG"), Some(&Val::Str("[2,5]".into())));
        assert_eq!(f[0].attr("VERCLR"), Some(&Val::Num(18.5)));
        assert_eq!(f[0].attr("VERCCL"), Some(&Val::Num(4.0)));
        let (f, _) = map(&[("place", "island"), ("name", "Ornö")]);
        assert_eq!(f[0].layer, "LNDRGN_POINT");
        assert_eq!(f[0].attr("OBJNAM"), Some(&Val::Str("Ornö".into())));
        let (f, _) = map(&[("natural", "bay"), ("name", "Kalvfjärden")]);
        assert_eq!(f[0].layer, "SEAARE_POINT");
        assert_eq!(f[0].attr("CATSEA"), Some(&Val::Int(5)));
        let (f, _) = map(&[("man_made", "pier")]);
        assert_eq!(f[0].layer, "SLCONS");
        assert_eq!(f[0].attr("CATSLC"), Some(&Val::Int(4)));
        let (f, _) = map(&[("place", "island")]);
        assert!(f.is_empty(), "unnamed islands carry nothing");
        let (f, _) = map(&[("seamark:type", "dolphin")]);
        assert_eq!(f[0].layer, "MORFAC");
        assert_eq!(f[0].attr("CATMOR"), Some(&Val::Int(1)));
    }

    #[test]
    fn harbour_facilities() {
        let (f, _) = map(&[("seamark:type", "small_craft_facility"), ("seamark:small_craft_facility:category", "fuel_station;water_tap;pump-out")]);
        assert_eq!(f[0].attr("CATSCF"), Some(&Val::Str("[13,12,26]".into())));
        let (f, _) = map(&[("seamark:type", "harbour"), ("seamark:harbour:category", "marina")]);
        assert_eq!(f[0].attr("CATHAF"), Some(&Val::Str("[5]".into())));
        let (f, _) = map(&[("seamark:type", "anchorage"), ("seamark:anchorage:category", "small_craft")]);
        assert_eq!(f[0].attr("CATACH"), Some(&Val::Str("[7]".into())));
        let (f, _) = map(&[("seamark:type", "fog_signal"), ("seamark:fog_signal:category", "horn"), ("seamark:fog_signal:period", "30"), ("seamark:fog_signal:range", "2")]);
        assert_eq!(f[0].attr("CATFOG"), Some(&Val::Int(10)));
        assert_eq!(f[0].attr("VALMXR"), Some(&Val::Num(2.0)));
    }

    #[test]
    fn numbers() {
        assert_eq!(parse_num("12"), Some(12.0));
        assert_eq!(parse_num("12,5 m"), Some(12.5));
        assert_eq!(parse_num(" -3.25"), Some(-3.25));
        assert_eq!(parse_num("abc"), None);
        assert_eq!(format_group("2+1"), "(2+1)");
        assert_eq!(format_group("(2)"), "(2)");
    }
}
