<p align="center"><img src="assets/logo.svg" width="128" alt="RustCPN"></p>

# RustCPN

A proof-of-concept nautical chart viewer and route planner. It draws S-57 chart data packed
as Mapbox Vector Tiles straight on the GPU (wgpu: Metal / Vulkan / DX12), with no conversion
to S-57 cells and no SENC step.

## Supported data

- **Tiles**: [Mapbox Vector Tiles](https://github.com/mapbox/vector-tile-spec/tree/master/2.1)
  (MVT 2.1, extent 4096, Web Mercator XYZ), either as a folder of `{z}/{x}/{y}.mvt` files or
  as one [MBTiles](https://github.com/mapbox/mbtiles-spec) file (TMS rows, gzipped or plain
  tiles). All zoom levels present are loaded; the most detailed one (z14) is used for routing.
- **Layers**: one MVT layer per S-57 object class (`DEPARE`, `LNDARE`, `LIGHTS`, `SOUNDG`…),
  optionally suffixed by geometry (`LNDARE_POLYGON`, `RESARE_LINE`, `SEAARE_POINT`), with
  S-57 attribute acronyms as keys (`DRVAL1`, `OBJNAM`, `COLOUR`, list attributes as
  `"[3,4,3]"`). Combined `BOYS`, `BEACONS` and `LIGHTHOUSES` layers are understood too.
  Feature ids should be stable across tiles, so features cut by tile edges can be joined.

## Portrayal

How features are drawn is picked in the **Style** menu in Settings › Chart, or with
`--portrayal` (`s101`, `mapbox`, `basic`, or a style's file name such as `light`):

- **`s101`**: the [IHO S-101 Portrayal Catalogue](https://github.com/iho-ohi/S-101_Portrayal-Catalogue),
  the symbology of S-100 ECDIS, which looks like S-52. Its Lua rules run inside RustCPN (an
  embedded Lua 5.1) once per feature while the chart loads; its SVG symbols, line styles and
  area fills are rasterised into sprite sheets, and its day and night colour profiles become
  the palette. S-57 classes and attributes are translated to S-101 through the aliases in the
  [S-101 Feature Catalogue](https://github.com/iho-ohi/S-101-Documentation-and-FC). Both
  catalogues (version 2.1.0) are downloaded from the IHO's GitHub on first use and cached in
  `~/Library/Caches/RustCPN/` (Linux: `~/.cache/RustCPN/`); `--s101 DIR` uses a folder holding
  `PortrayalCatalog/` and `FeatureCatalogue.xml` instead. If they can't be loaded, the
  chart's Mapbox GL style is used. S-101 is an optional part of the build, left out by default: build
  with `cargo build --release --features s101` to include it (it adds an embedded Lua and an SVG
  renderer). Running the rules makes a chart load several times slower (about 5 s
  instead of 1 s for the Stockholm example), so S-101 is not the default.
- **`mapbox`** (default, "Style matching the chart" in the menu): the built-in style with icons
  and patterns from a Mapbox GL style JSON and its sprite sheets (`sprite[@2x].{json,png}`, day and night): its `icon-image`, `line-pattern`
  and `fill-pattern` rules pick the symbols.
- **`basic`**: the built-in style alone: S-52-like colours, simple shapes and labels, with the
  Swedish 3/6 m depth scheme.

Light sectors are drawn as short coloured arcs near the light (23 m per nautical mile of
range) with dashed rays along the sector limits, in every portrayal. They come from the
chart's `LIGHT_SECTORS` layer, or, for a chart without one (such as a chart made from
OpenStreetMap), are built from the lights' `SECTR1`/`SECTR2`, `COLOUR` and `VALNMR`.

Depth contours carry their depth written along the line, and recommended tracks and
navigation lines their bearing (`ORIENT`), overhead cables their clearance (`VERCLR`): such
labels sit where the line runs straight, turned to follow it.

With S-101, the safety contour (and safety depth) is `--min-depth` (default 3 m); the shallow
and deep contours are 2 m and 10 m, with four depth shades. The S-57 attributes S-101 moved
around are mapped: `OBJNAM` becomes `featureName`, `SECTR1`/`SECTR2` the sector limits, a
`TOPMAR` on a buoy or beacon its `topmark`, and buoys, beacons and their lights, fog signals
and topmarks at the same position are linked as structure and equipment. A hazard's
`surroundingDepth` is taken from the depth area it lies in. Symbols and text without an S-57
`SCAMIN` appear from zoom 11–12.5 depending on their kind. `RUSTCPN_S101_DUMP=Z/X/Y` prints
the S-101 features and drawing instructions of one tile; `RUSTCPN_S101_TRACE=1` prints the
rules' trace and error messages.

## Running

Requires a recent stable Rust toolchain (edition 2024).

```bash
cargo run --release -- path/to/chart.mbtiles
cargo run --release -- path/to/tiles --night --center 18.71,59.37 --zoom 13
cargo run --release -- chart.mbtiles --screenshot out.png --size 1400x900 --zoom 14   # headless
cargo run --release -- chart.mbtiles --screenshot out.png --dpr 2                     # headless, 2× scale
cargo run --release -- --help
```

### The phone layout and GPS

Phone, tablet and desktop share one layout (`src/mobile.rs`). On a wide screen (an iPad, a desktop
window) the panel and sheets dock in a column at the left that a tab on its edge (or a swipe) slides
in and out. It starts hidden; the search button opens or hides it, a dropped pin opens it, and closing
that pin hides it again unless the pin was found with search (then the list comes back). On a desktop a click is a tap and a right click a long press. `--classic` brings back the old
desktop panel for now. `--mobile` previews a phone or tablet with its screen insets.

The phone layout: map buttons down the right edge (day/night,
chart and style, follow the ship, zoom) and a panel at the bottom with speed over ground in knots,
course over ground, and a button that starts and stops a trip (distance in nautical miles and time
since the start; the screen stays on while a trip runs). The own ship is drawn with a course line
marked at round distances and where the ship will be in a round number of minutes. Dragging the
chart stops following the ship; the arrow button resumes it. On iOS this layout is always used and
the position comes from the phone's location service. On a computer, `--sim-gps LON,LAT,KNOTS,COURSE`
moves a simulated ship from that point:

```bash
cargo run --release -- chart.mbtiles --mobile --sim-gps 18.66,59.31,7.4,249 --size 402x874 --dpr 3
```

**Touch gestures** (as in Apple and Google Maps; `src/gesture.rs`), on the phone layout and any
touch screen; mouse and trackpad are unchanged:

- One finger drags (and glides when flicked), two pinch to zoom and twist to turn (15°, see
  *Course up*).
- Double tap (two taps within 0.25 s and 30 px): zoom in a level, eased over 0.25 s, about the
  tapped point.
- Tap, then touch again and drag (the second touch within 0.25 s and 30 px of the tap): zoom
  continuously, down in and up out, a level per 150 px. Lifting while still moving lets the zoom
  carry on and slow to a stop, like the pan glide; a touch catches it.
- Two-finger tap (both down and up within 0.3 s, neither moving over 20 px): zoom out a level, eased.
- Long press (0.45 s, within 10 px): drops a pin. The second touch of a tap-drag never does.
- While following the ship these zooms keep following, about the ship rather than the finger.
- A single tap waits 0.25 s to see if a second follows, so the first tap of a double tap never
  opens a pin. Taps on the buttons and sheets are immediate.

**Planning from anywhere.** The pin sheet has *Route here* (the pin becomes the destination) and
*Start here* (the pin becomes the start; a destination already set is kept). *Route here*
picks the start (`src/start.rs`, `default_start`), never one within 100 m of the destination:

1. Under way (2 kn or more, or a trip running) with a fix: the own position.
2. With a home port: the own position when the fix is more than 2 nm from home (out on a
   trip, even ashore at a guest harbour); home when within 2 nm of it or without a fix.
3. Otherwise the own position when it is on or by charted water (within 150 m) and within
   20 nm of the destination; else (planning at home, the fix on land) the last start used
   (saved with the settings as `last_start`), else the saved place nearest the destination,
   else it asks "Long-press where to start".

Whenever there is a fix and the start is not the own position, the route card offers *Start
from my position instead*. Picking the own position by hand (that link, or *My position* in
the list) remembers the spot as the last start ("Near Grinda"), so the next route planned
from the same spot (within 200 m) starts there too; near home, home still wins. A start
already chosen by hand (a place, not the own position) is kept for the next destination. The
card shows *From: …*; a tap opens a list: my position, *Home (name)*, *Pick on chart* (the
next long press or tap sets the start) and the saved places nearest the destination first.
Pressing *Start* later picks the route up at the leg nearest the boat, wherever that is;
until then a fix more than 1 nm off the route counts the whole route as still to go.

**Home port.** One saved place can be the home port: *Set as home port* under the pin
sheet's buttons (saving the place if it is not saved yet), *Remove home port* to undo; on a
computer, *Set as home port* in a saved place's menu. It is drawn with a house instead of a
star, comes first in the saved list with its distance and bearing, and the list's *Go home*
button routes there from the own position (from the default start without a fix). Arriving
there the route bar says "Welcome home". It is kept in `bookmarks.json` as `"home": true` on
that place (older files without the field have no home port).

**Following a route.** While a trip runs along a planned route, the bar at the top gives the
turn, bearing, distance and time to the next waypoint ("To WP 2 of 7", "To destination",
"Arrived"); `<` and `>` pick another waypoint. A waypoint counts as reached once the ship is
beside a later leg or comes within the arrival circle: 15 s of sailing at the current speed,
30 to 150 m, never less than the fix's accuracy. The legs behind are grey, and arriving
gives a tap from the phone.

**Only when something is wrong** a notice appears under the route bar: the ship more than
25 m (or twice the fix's accuracy) off the route ("85 m right of route", amber, red past
100 m), a weak fix ("Weak GPS · ±45 m", worse than ±25 m), a lost one ("GPS lost · last fix
1 min ago", red, after 10 s without a fix: the ship turns grey and loses its course line), or
no position at all while following a route. Below 0.5 m/s the course is held at its last
good value and the course line hidden, since GPS course is noise when nearly still.

**What's here?** A tap on a buoy, beacon, light, rock or other charted point drops the pin
on it; the pin's sheet lists what is charted there with the chart's own symbol: the kind of
object ("Port lateral buoy", "Rock, awash"), its name, and the details that matter afloat
(light characteristics, depths, clearances, restrictions, speed limits, seasons). A long
press lists everything at that spot, depth areas included.

**Course up.** The compass button (under search on the phone, above the zoom buttons on a
computer) always shows the chart's rotation (where north is) and picks *north up* (the default)
or *course up*. The mode is saved with the settings; a rotation turned by hand is not. Course up
and leg up act only while the chart follows the ship: on the phone while the locate arrow is on
(filled); on a computer, which has no locate arrow, while there is a fix in the middle of the view
(within a quarter of the window's shorter side of the centre) and the chart was not turned by hand.
Course up is made not to swim:

- *Leg up*: while a trip follows a route, the leg being sailed points straight up. The chart
  turns only when a waypoint is passed, in one eased turn of about a second, and is rock steady
  in between, whatever the boat's heading does.
- *Course up* (no route): the course over ground averaged over the last 15 s. The chart turns
  only once that is more than 15° from the chart's rotation, then follows it at most 10°/s,
  easing in and out, until it is on it again. Below 1 kn (drifting, at anchor) it holds.
- Nothing turns while a finger is on the chart; a turn under way waits until it lifts. While
  following the ship it sits in the lower third of the screen, so more of the way ahead shows.
- Course up works only while following the ship. On the phone, panning away (the locate arrow
  goes off) drops it to north up but holds the chart at its angle, no snap to north; the locate
  arrow follows again and turns the chart to north in one eased turn of about a second. (On a
  computer, course up stays picked and turns the chart again once the ship is mid-screen.)
- Two fingers twisted on the chart (or a trackpad rotation on a Mac) turn it about the middle of
  the gesture, in either mode: only once the twist adds up to 15°, so pinch-zooming doesn't turn
  it, and from there 1:1 with the fingers, without a jump. Turning by hand stops following, like
  panning (otherwise the mode would turn the chart straight back). Within 3° of north the chart
  sticks at north while twisting, and follows the fingers again past that; let go within 5° of
  north and it eases onto north (in about 0.15 s). Right-drag does not turn it: the right button
  opens the menu.
- The compass's ring shows the mode: a plain outline for north up, solid yellow while course up
  (or leg up) is turning the chart, dashed yellow while course up waits for a fix (or, on a
  computer, for the ship to be mid-screen). Its needle always shows where north is, also on a chart turned by hand.
- A single tap on the compass, no hidden long press: with the chart off north (turned by hand,
  course up, or course up on hold) it turns to north in a quick eased turn of about a third of a
  second and picks north up; with the chart at north it picks course up, without moving the
  chart. On the phone that needs the chart to be following: otherwise the tap only says "Follow
  your position first". Course up driving with the boat heading due north also goes back to north up. Each
  change flashes a short label beside the button, "North up", "Course up" or "Leg up" (on a
  route); without a fix it says "No GPS position", and course up starts once a fix arrives. The
  compass works while the touch lock is on, and north up keeps the lock (still following).
- Labels and point symbols stay upright (only their positions turn); labels along lines (depth
  contours) keep following their line, turned half round where they would read upside down;
  symbols the style turns from north (`icon-rotation-alignment: map`, S-101 `GeographicCRS`
  rotations) turn with the chart.

`--orientation north|course` (or `RUSTCPN_ORIENTATION`) picks the orientation for the run and
`--rotation DEG` fixes the chart's rotation (the bearing at the top) whatever the mode, for
screenshots; headless runs show the rotation the turn would end on.

**Touch lock.** The locate arrow has three states: off (outline, the chart browsed by hand),
following (filled) and locked (filled, with a yellow padlock). A tap turns following on; holding
the arrow half a second locks, and holding it again unlocks, each with a light haptic. A tap
while following only says "Hold to lock". Locking needs a current position: without one the
hold shows "No GPS position" and stays following. While locked the chart ignores every touch (pan, glide, pinch, twist, tap, long
press, double tap, tap-drag and two-finger tap zoom), against a wet sleeve or spray; the + / − buttons, route bar, panel, compass, day/night
and search still work, and course up / leg up go on as while following. A tap on the arrow then
only shows "Hold to unlock". Losing the fix keeps the lock. It is not saved: each start begins following.

Testing on a computer: `RUSTCPN_NAVIGATING=1` starts a trip, `RUSTCPN_SIM_ACCURACY=M` sets the
simulated fix's accuracy (default 5 m) and `RUSTCPN_SIM_AGE=S` makes it that many seconds old,
`RUSTCPN_DEBUG_PIN=LON,LAT` drops a pin and `RUSTCPN_DEBUG_SHEET=2` opens its sheet pulled up,
`RUSTCPN_DEBUG_ROUTE_TO=LON,LAT` routes there as *Route here* does (choosing the start) and
`RUSTCPN_DEBUG_START_PICKER=1` opens the list of starts (`RUSTCPN_BOOKMARKS=FILE` for saved places,
`"home": true` on one of them for the home port), `RUSTCPN_DEBUG_SAVED=1` opens the saved list
`RUSTCPN_DEBUG_LOCKED=1` starts with the touch lock on and `RUSTCPN_DEBUG_FREE=1` starts with
the locate arrow off:

```bash
RUSTCPN_NAVIGATING=1 RUSTCPN_SIM_ACCURACY=45 cargo run --release -- chart.mbtiles --mobile \
  --sim-gps 18.71,59.37,7,60 --route 18.71,59.37:18.80,59.40 --size 402x874 --dpr 2 --screenshot weak.png
RUSTCPN_NAVIGATING=1 cargo run --release -- chart.mbtiles --mobile --orientation course \
  --sim-gps 18.71,59.37,7,60 --route 18.71,59.37:18.80,59.40 --size 402x874 --dpr 2 --screenshot leg-up.png
```

More screenshot and diagnostic knobs: `RUSTCPN_DEBUG_DASH_H=PX` holds the phone dashboard at that
height, `RUSTCPN_DEBUG_QUERY=TEXT` starts the phone search with that text, `RUSTCPN_DEBUG_ZONE=M`
shows the safe zone at that width (and prints how long each safe zone took to build),
`RUSTCPN_DEBUG_SIZES=1` prints the window, renderer and egui sizes once at start-up, and
`RUSTCPN_TIMING=1` prints the time each route-planning step took, and `RUSTCPN_DEBUG_TESS=1`
prints each chart polygon or line that could not be tessellated (it is left out of the chart).
`RUSTCPN_NO_CACHE=1` reads every tile at load instead of taking the load results kept from the
last time (see *Memory and loading*), and keeps none.

All environment variables at a glance (the debug ones are read once, in `src/debug.rs`):

| Kind | Variables |
|---|---|
| Settings files | `RUSTCPN_SETTINGS`, `RUSTCPN_BOOKMARKS`, `RUSTCPN_LAST_CHART`, `RUSTCPN_LAST_STYLE` |
| Run options | `RUSTCPN_ORIENTATION`, `RUSTCPN_NO_CACHE` |
| Screenshot fixtures | `RUSTCPN_NAVIGATING`, `RUSTCPN_DEBUG_LOCKED`, `RUSTCPN_DEBUG_FREE`, `RUSTCPN_DEBUG_SAVED`, `RUSTCPN_DEBUG_QUERY`, `RUSTCPN_DEBUG_START_PICKER`, `RUSTCPN_DEBUG_DASH_H`, `RUSTCPN_DEBUG_PIN`, `RUSTCPN_DEBUG_ROUTE_TO`, `RUSTCPN_DEBUG_SHEET`, `RUSTCPN_DEBUG_ZONE`, `RUSTCPN_DEBUG_KEY`, `RUSTCPN_DEBUG_WHATS_HERE`, `RUSTCPN_SIM_ACCURACY`, `RUSTCPN_SIM_AGE` |
| Diagnostics | `RUSTCPN_DEBUG_IDENTIFY`, `RUSTCPN_DEBUG_ICONS`, `RUSTCPN_NO_DECLUTTER`, `RUSTCPN_DEBUG_SIZES`, `RUSTCPN_NARROW_DEBUG`, `RUSTCPN_TIMING`, `RUSTCPN_DEBUG_TESS`, `RUSTCPN_S101_TRACE`, `RUSTCPN_S101_DUMP` |
| iOS scripts | `RUSTCPN_TEAM`, `RUSTCPN_BUNDLE_ID`, `RUSTCPN_FEATURES` (Cargo features for `ios/build.sh`, e.g. `s101`) |

### iOS

`ios/` holds an Xcode project that builds RustCPN for iPhone and iPad (iOS 16 or later) and bundles
charts, styles and sprite sheets with it. It needs Xcode and the Rust target
(`rustup target add aarch64-apple-ios`).

```bash
# 1. Choose what to bundle (copied to ios/Bundle/, laid out as RustCPN looks for it)
ios/stage.sh --chart path/to/chart.mbtiles --style path/to/style-light.json \
             --style path/to/style-night.json --sprites path/to/symbols/sprites
# 2. Build, sign with your team, install and start on a connected device
RUSTCPN_TEAM=YOURTEAMID ios/deploy.sh "My iPhone"
```

The app's bundle identifier defaults to `rustcpn.<team id>`; set `RUSTCPN_BUNDLE_ID` to change it.
More charts can be added without rebuilding: copy `.mbtiles` files into RustCPN's folder in the
Files app (On My iPhone › RustCPN). Settings are kept in the app's own Library folder. The app
asks for location access when it starts; with the screen locked, positions are not recorded.

### Getting a chart from OpenStreetMap

```bash
cargo run --release -- fetch --bbox 10.12,54.33,10.25,54.45            # writes data/osm.mbtiles
cargo run --release -- fetch --bbox 18.80,59.30,18.95,59.38 --out data/archipelago.mbtiles
```

`fetch` downloads [OpenSeaMap](https://wiki.openstreetmap.org/wiki/Seamarks) seamarks
(`seamark:type`: buoys, beacons, lights, wrecks, rocks, harbours, fairways, cables,
restricted areas…), the coastline, piers and breakwaters, lock gates and island and bay
names for a box (at most 1.5° × 1.5°) from the public Overpass API, and writes them as an
MBTiles chart in the format above: seamark tags become S-57 classes and attributes
(`buoy_lateral` → `BOYLAT` with `CATLAM`, `COLOUR`, `BOYSHP`…; a light's sectors become
separate `LIGHTS` features; topmarks, fog signals and radar reflectors are separate points on
their structure), and land polygons are built from the coastline. Tiles are written for z14
and an overview at z10. The data is © OpenStreetMap contributors, under the ODbL.

OpenStreetMap has no depth areas or soundings, so such a chart shows water as of unknown
depth, and the route planner treats all water as deep enough (and says so). It is for
trying RustCPN out, not for navigation. The Overpass servers are sometimes busy; `fetch`
retries, and otherwise try again later.

Without a path it opens the chart you used last, or else the first one in the **Charts**
folder chosen under Settings. Left on *Automatic*, that is the first `data/` found in the
current folder, its parent, the program's folder or its parent, so a program placed next to
`data/`, `style/` and `symbols/` runs straight from Explorer or Finder with no arguments. If no
charts are found at all, RustCPN asks for the folder (and saves it) instead of quitting.

### Several charts

Every `.mbtiles` file and every tile folder (`Z/X/Y.mvt`) in the Charts folder (or a `data/`
inside it) is a chart you can open.
A folder is skipped when an `.mbtiles` file with the same name is next to it. Files are listed
before folders, each sorted by name. When there is more than one chart, the **Chart** menu in
Settings › Chart switches between them, and `C` moves to the next one. The new
chart loads in the background. The view stays where it is if the new chart covers that spot,
and an A→B route is planned again on the new chart's depths. The chart you open is saved in
`last_chart.txt` in the settings folder (or the path in `RUSTCPN_LAST_CHART`).
The **Style** menu works the same way. It lists S-101, "Style matching the chart", every
day style in `style/`, and Basic. A new choice reloads the chart in the background. The
style you use is saved in `last_style.txt` (or the path in `RUSTCPN_LAST_STYLE`), and
`--portrayal` overrides it. `--switch-to NAME` and `--switch-style STYLE` run the same switches
in a headless run, for testing.

Mapbox GL styles are read from the **Styles** folder chosen under Settings (or a `style/`
inside it). Left on *Automatic*, `style/` is looked for next to the data (in the parent of the
folder that holds the MBTiles file or tile folder), then in the same places as `data/`.
Sprites (`symbols/sprites/{light,night}/`) are looked for beside the style first: in the
style folder's `sprites/` or `symbols/sprites/`, or in `symbols/sprites/` next to it. "Style matching the chart" uses the style whose `nautical`
source URL ends in the chart's name: a style whose source is `…/charts_a.json` for the chart
`charts_a.mbtiles`. Without a match it uses a style that
names no dataset, else the first. Only day styles (light sprites) are listed, since RustCPN
switches between the light and night sheets itself. Styles drawn with other sprite sheets
(aerial hybrids, for example) are left out. Pass `--style STYLE.json` (which implies
`mapbox`) and `--sprites DIR` to point elsewhere.

```
my-chart/
├── data/chart.mbtiles
├── style/light.json
└── symbols/sprites/{light,night}/sprite[@2x].{json,png}
```

Controls: drag to pan, scroll or pinch to zoom (touch screens too: one finger pans, two pinch; double tap or tap-drag zooms in, a two-finger tap out, see *Touch gestures*), twist two fingers (trackpad or touch screen) to turn the chart, right-click for the point menu, `/` or `Cmd+F`
to search, `N` day/night, `C` next chart, `R` reset, `+`/`-`, arrow keys, `Esc` closes the menu.
The window title shows the cursor position, zoom and CPU time per frame (with the UI's share);
waiting for the display (vsync) is not counted. `--bench N` opens the window, pans for N frames
and prints a per-stage timing breakdown (add `--no-ui` to compare without the panel).

### The panel

An egui panel down the left side of the chart: a search box, then two tabs (**Route**,
**Saved**). It always fits the window and scrolls inside. Drag its right edge to
make it wider or narrower (double-click the edge for the default width; the width is saved);
`«` hides it and `/` brings it back. Search results replace the tab while the search box has
text. On the chart: day/night and Settings at the top right (and a note while a chart loads), `+`/`−` zoom at
the bottom right with the compass above them (north up / course up, see the phone layout), and a scale bar with the view centre's position and the zoom level at the bottom
right of the panel. The panel is as tall as its content, at most the window.

- **Search**: fuzzy search over every named feature (`OBJNAM`: places, sea areas, beacons,
  buoys, lighthouses, bridges…). Case- and accent-insensitive (`ingaro` → Ingarö), matches
  abbreviations (`sndhmn` → Sandhamn) and tolerates a typo or two. Ties go to the place
  nearest the view. Typing a position (`59.35 18.72`, `59°21.0'N 18°43.2'E`) offers to go there.
  `↑`/`↓` and `Enter` pick a result; `A`/`B`/`⭐` on a row set it as route start, destination,
  or save it.
- **Saved positions**: right-click the chart → *Save position*, or *Save view centre*. *A*/*B* on a row
  (or a search result) sets the route's start or destination and shows filled once set; click it
  again to clear it. The panel stays where it is until the route is planned, then shows the Route
  tab. Click a
  name to go there, double-click to rename. Stored in
  `~/Library/Application Support/RustCPN/bookmarks.json` (Windows: `%APPDATA%\RustCPN\`; Linux: `~/.config/RustCPN/`;
  override with `RUSTCPN_BOOKMARKS=path`).
- **Route**: set A and B by typing a place or position in the *From*/*To* fields, from the
  right-click menu, a search result or a saved position. A* over a ~10 m depth grid. Presets:
  *Shortest* (no shore margin, depth or fairway preference), *Balanced* (the defaults) and
  *Fairways* (fairways 40 % cheaper). The finer options are in Settings, under *Routing*:
  *Min depth*, *Speed*, a soft *Prefer depth* (default 6 m), a soft *Keep from
  shore* margin (75 m), *Prefer fairways* (0–50 %, default 20 %) with checkboxes for which
  waterways count (*Fairway areas*, *Tracks & routes*), *Corner smoothing* (0–20 %, default
  5 %), *Lock wait* (default 60 min) and *Narrow passages from* (the least width of a narrow
  passage the route may use, default 5 m; see below). Where the route uses one, the route
  avoiding them is offered beside it (drawn thin on the chart; *Use this route* switches). Routes go through locks, counting each lock's wait as
  the distance you would sail meanwhile, and list the locks passed. Bridge clearances are not
  checked. Shows distance, time at the given speed, waits, the share on fairways/tracks, and
  course and distance per leg.
- **What's here?** and **Chart key** (right-click menu): *What's here?* lists the charted
  objects within a few pixels of the point and the areas it lies in, each with the chart's own
  symbol and its details in words (see the phone's pin sheet above). *Chart key* lists the kinds
  of object in view with their symbol and how many there are, updated as the view moves (zoomed
  out too far, it asks you to zoom in). The symbols are shown with Mapbox GL styles only.
  Headless: `RUSTCPN_DEBUG_WHATS_HERE=LON,LAT` and `RUSTCPN_DEBUG_KEY=1` open them;
  `RUSTCPN_DEBUG_IDENTIFY=LON,LAT` prints what is charted at a point.
- **Settings** (the gear, top right), in three tabs: *Routing* (above), *Chart* (chart, style, the
  Charts and Styles folders, the debug grid) and *Display* (anti-aliasing, GPU). The folders (*Choose…* opens a folder picker,
  *Automatic* goes back to looking for `data/` and `style/`; the chart lists update and the
  chart reloads if needed), the route settings, day/night, anti-aliasing, GPU preference
  the panel width and the chart orientation are saved as you change them to `settings.json` next to
  `bookmarks.json` (override with `RUSTCPN_SETTINGS=path`) and restored at start-up.
  Command-line options override them for that run; headless `--screenshot` runs neither read
  nor write them.

Headless: `--search TEXT` fills the search box, `--tab route|saved` picks the tab, `--panel-width PX` sets the panel width and `--settings chart|routing|display` opens Settings at that tab, and `--route LON,LAT:LON,LAT` plans a route,
so both show in `--screenshot` output, and the route summary (locks, warnings) is printed.
Planner options: `--min-depth M`, `--pref-depth M`, `--shore M`, `--fairway-pref PCT`,
`--smoothing PCT`, `--lock-wait MIN`, `--shortest`, `--narrow-width M`. `--grid` shades the depth grid
(red: too shallow, green: waterway, blue: lock chamber, amber: blocked cell with charted water
inside (where a narrow passage may be looked for)). `--no-ui` hides the panel. `--msaa 1|2|4|8` sets
anti-aliasing.

## How the route planner works

See [`src/route.rs`](src/route.rs).

Each z14 tile is rasterised into a 128×128 grid (about 10 m per cell) when a route first needs
it: before a search, the tiles of its window are rasterised in parallel, and other reads of the
grid (the safe zone, tapping the chart) rasterise the tiles they touch. A tile whose cells are
all alike (all land, or all deep water: most of them) keeps one value instead of 16 KB. After
the search the window's tiles stay, so planning again as a marker is dragged or a setting
changed reuses them. Only those within a tile (~1.2 km) of the route are kept once the tiles
pass 48 MB (iOS) or 192 MB, and otherwise: on iOS, when the app goes to the background or iOS
warns it is low on memory (rasterising tiles again costs battery, holding them costs nothing
until then); elsewhere, once routing has been left alone for 30 s. A 37 nm route through the
Stockholm archipelago rasterises about 3,300 of 14,500 tiles (~42 MB) and keeps ~200 (~7 MB);
rasterising the whole data set would take ~240 MB. Shoreline constructions
(quays, piers) are drawn as thin 8-connected lines, one cell per step, so a narrow canal
or a bridge opening between fender walls stays open while piers stay watertight (the search
never cuts a corner). Lighthouses and beacons block their cell like islets (they often stand
in the water off a point). Buoys, piles and mooring posts (`BOYS`, `PILPNT`, `MORFAC`) do not:
a cell is as wide as many a pair of buoys stands apart, so blocking theirs would shut the
passages they mark. Instead the finished route is moved off them and off beacons: a leg that
would pass one closer than a cell (~10 m, or half the way to the next mark where two stand
closer) gets a corner beside it, on the side it already passed on if there is water deep
enough there, else on the other. Where there is no room it passes closer, and one at the
route's start or end is let be. Each cell holds the minimum depth (half metres, up to 31 m) and two
flags: *fairway* for cells in a fairway area (`FAIRWY`), and *track* for cells within ~40 m
of a recommended track, navigation line or deep-water route centreline (`RECTRC`, `NAVLNE`,
`RCRTCL`, `DWRTCL`) or inside a two-way route part. Two-way route parts (`TWRTPT_LINE`) may
be published only as their outline, cut up by tile; the pieces are joined by feature id
across tiles and the area inside is filled, so routes use the whole route area rather than
its edge.

A* searches a window around A and B (the whole grid if that fails), moving in 16 directions with
an exact heuristic, so it finds the cheapest path under the cost model:

Cell cost is `1 + 1.5·(1 − d/m)²` for `d < m`, else 1, where `d` is the distance to land or
too-shallow water and `m` the *Keep from shore* margin (both in cells; ~10 m per cell at
59°N). On a waterway (of the kinds ticked) the shore term counts half and the cost is
multiplied by `1 − Prefer fairways` (0.8 by default). With *Prefer depth* above *Min depth*,
water charted shallower than it costs up to 0.5 more, fading quadratically from *Min depth*
to *Prefer depth*: the route keeps off shallow banks and corners when deeper water is close.
With `m = 0` and 0 % every cell costs 1: the shortest path.

The cell path is then straightened: a shortcut is taken if its line stays in navigable water and
costs at most *Corner smoothing* (5 %) more than the stretch it replaces and passes no
closer to land or obstacles, and through no shallower water (down to *Prefer depth*), than
that stretch does. So smoothing never eats into the shore margin or the depth preference,
however long the shortcut, and waypoints within ~30 m of a straight line are dropped. Points
on land are moved to the nearest navigable cell within ~1 km (drawn as a dashed connector).

**Locks**: lock gates (`GATCON`, `CATGAT` 4) within 300 m of each other form a lock. The
cells along the lines joining its gates, and within ~30 m of each gate, are opened up as
water and count as navigable at any *Min depth* (chambers usually have no charted depth, and
the chamber walls would otherwise block them). Entering a lock costs its wait time at the set
speed in the search, so a lock is used only when it saves more than the wait; the locks
passed are listed with their names (from a gate or a nearby "…sluss"/"…lock" name) and waits.
For example, at 3 m draught Reimersholme → Saltsjön goes via Hammarbyslussen (4.7 nm + 60 min,
planned in 43 ms). A 30 nm route takes about 1 s.

Depth is each depth area's shallowest depth, so channels charted in a 0–3 m area count as 0 m.

**Fallback**: if there is no water route at the set *Min depth*, the planner searches again with
blocked cells passable at a high cost: 50 cells of open water for each cell of land, shoreline
construction or too-shallow water alike, and for squeezing diagonally past one. One cost for all,
since thin structures such as fenders block whole cells, and a dearer "land" sends the route around
them through longer shallows. The route then crosses as short a stretch as possible. Smoothing may
not add crossing: a shortcut crosses no more than the stretch it replaces, and the *Corner
smoothing* slack applies only to the open-water part. Crossings within ~30 m of each other are
merged. No crossing may be longer than ~150 m; otherwise no route is found. Each search
window is tried for a water route and then for the fallback, so a fallback near A and B is found
without first searching all the water connected to A.

**Refining crossings**: most crossings are passages narrower than a ~10 m cell, e.g. a ~10 m
wide channel under a bridge between two fender walls, which the grid draws as walls. So each
crossing is planned again on a 4× finer grid (~2.4 m cells) from ~115 m before it to ~115 m
after (overlapping stretches together, at most 3×3 tiles), rasterised on demand from the
tiles, read again from the file. If that
route crosses less, it replaces the stretch: a real passage then needs no crossing at all,
otherwise the crossing is measured at the finer resolution. Each remaining crossing is listed
as a warning with its position, length and the shallowest charted depth on it. The finer grid
has no lock chambers or two-way route areas, so stretches near a lock are not refined.

**Narrow passages**: the grid samples each ~10 m cell at its centre, so a passage
narrower than about a cell and a half can be cut, and the planner then takes any detour that
exists, however long, without noticing. So narrow passages are looked for as well: as each tile is rasterised, cells that have deeper charted water
somewhere inside than their centre shows (the edge of a deeper depth area crosses them, or a
thin shoreline construction is drawn over them; not where a rock, wreck or beacon stands) are
remembered as candidates, one bit per cell, kept apart from the depth grid (2 KB per tile
that has any). The search may pass through candidate cells that are too shallow or blocked at an
extra cost (each counts as 20 cells, ~200 m), so open water still wins when the detour is
short. A route that uses candidates is not trusted: each such stretch is checked against the
chart's own outlines. The depth-area, land and shoreline-construction edges within ~150 m of
the stretch are triangulated (constrained Delaunay), each triangle is water or not by the same
rules as the grid, rocks and wrecks are ~5 m-radius obstacles (buoys and posts ~1 m: they stand
at the edge of the water they mark and
must not take its width away), and a passage counts only if a channel of triangles at least *Min width*
wide (`--narrow-width M`, default 5 m) joins the two ends (widths as in triangulation-based
pathfinding: the clearance around each corner the channel turns past). The route then follows
that channel, keeping up to a cell off the corners of land, shallows and obstacles it turns
past (never beyond the middle 40% of the gap), and the warning gives the passage's
narrowest width. If there is such a passage, the cells along it are opened and remembered for
later routes (until the chart is reloaded); either way the candidates tried, and those within
~120 m, are dropped for this route and it is planned again (six rounds at most). A route that
ends up using opened cells has those stretches checked once more and follows the checked path
there. With no water route even so, the answer is the normal planner's. Limits: depth is still the depth area's shallowest value,
so a canal charted inside a 0–3 m area stays closed at *Min depth* above 0; bridge clearances
are not checked; stretches near locks are not refined; each passage used is listed as a warning.
`RUSTCPN_NARROW_DEBUG=1` prints each round.

A route through a narrow passage is not for every boat or every day, so with it the planner
as it was before (above: no candidates, no outlines) plans the route that keeps to water the
grid shows, and that is offered as the other route unless it takes the same passages after
all (there being no other way round) or has to cross land or shallows. The route is shown as
soon as it is found, the other one when it is: it can take far longer (the 14 nm way round
Strömma kanal: ~1 s, against 40 ms for the 0.7 nm through it). Headless runs print it as
`other route, avoiding narrow passages: …`.

Limits: it is a planning sketch on simplified data, not a navigation tool. Traffic rules,
opening hours, bridge clearances and depth contours inside an area are ignored.

## How the renderer works

| Stage | File | Notes |
|---|---|---|
| Decode | `src/mvt.rs` | Hand-written protobuf/MVT decoder, no codegen. |
| Style | `src/style.rs` | S-57 layer and attributes → fill, stroke, symbol or label. Colours are palette indices (like S-52 colour tokens), so switching day/night only changes one uniform. |
| Build | `src/scene.rs` | At load, every tile of every zoom level is read in parallel (rayon) for its labels, icons, named places, lock gates and two-way route outlines, and the tiles are grouped into blocks of 8×8 (the results are kept on disk for next time, see *Memory and loading*). A block's fills and lines are built only when it is needed: polygons are clipped to the tile square and tessellated with lyon, lines are clipped and stroke-tessellated once at unit width, and the block's geometry is merged into buffers sorted by draw priority. |
| Streaming | `src/stream.rs` | Each time the chart is drawn, the blocks it is missing (in view first, nearest the middle first, then those one view-width around) go to two worker threads, and finished blocks are uploaded to the GPU between frames. When the streamed geometry passes a budget (384 MB on iOS, 1.5 GB elsewhere) the blocks drawn least recently are freed. |
| Zoom levels | `src/lod.rs` | Each frame the most detailed level is used until the camera is 4 zoom levels below it (z14 down to zoom 10, exclusive), then the next level down. The chosen level draws first and marks its tiles in a stencil mask; other levels only fill the gaps. Blocks that are off-screen or fully covered by a better level are skipped on the CPU; while a block is still streaming in, the coarser level's block under it is drawn instead. |
| Icons | `src/mbstyle.rs`, `src/sprites.rs` | The style's `icon-image`, `filter`, `icon-size`, `icon-rotate` and min/max zoom rules are evaluated by a small Mapbox-expression interpreter. Icons come from the day/night sprite sheets (1× or 2× by display scale) and are drawn centred on the feature, as in Mapbox GL. `line-pattern` (cables, pipelines, restricted-area edges, ferries…) and `fill-pattern` (unsurveyed areas, woods, reed…) use the same rules: line patterns stretch across the line width and repeat along it; fill patterns tile at their pixel size per integer zoom. |
| Text | `src/text.rs` | Glyphs are rasterised at their exact on-screen pixel size from a system font (Helvetica Neue Medium on macOS and iOS, with fallbacks for Linux and Windows, or a `.ttf` in a `fonts/` folder next to the program), snapped to the pixel grid and sampled 1:1. The halo is pre-dilated into a second channel. The atlas is rebuilt when the display scale changes. Labels are laid out once and decluttered on the CPU in priority order with a screen grid whenever the camera moves. Labels along lines are turned in the vertex shader (and filtered, as they no longer land 1:1 on pixels). |
| Icon declutter | `src/text.rs` (`IconPlacer`) | With the labels, icons are placed greedily: buoys, beacons, lights, topmarks and dangers (rocks, wrecks, obstructions) are always shown; harbour and navigation facilities, then area information symbols, then the rest (buildings, seabed, land) give way where they would overlap an icon already placed. Sprites at the same point form one symbol and are shown or hidden together. The result is a per-sprite visibility buffer the sprite shader reads. `RUSTCPN_NO_DECLUTTER=1` shows every icon; `RUSTCPN_DEBUG_ICONS=1` prints how many were hidden. |
| Tiles | `src/tiles.rs` | Tile folder or MBTiles file, each tile read when needed (MBTiles: by SQLite query, one connection per thread reading). |
| Routing | `src/route.rs` | Depth grid, locks, route planner. |
| | `src/mesh.rs` | Narrow passages checked against the chart outlines (constrained Delaunay triangulation, `spade`). |
| UI | `src/ui.rs`, `src/mobile.rs`, `src/state.rs`, `src/draw.rs`, `src/persist.rs`, `src/search.rs`, `src/geo.rs`, `src/units.rs` | the shared phone/tablet/desktop layout (`mobile.rs`; the old desktop panel `ui.rs` with `--classic`) drawn into the same frame after the chart, both driving the shared state in `state.rs` (route, saved places, planner settings; saved by `persist.rs`); markers and the route are painted by egui in screen space from the camera (`draw.rs`). |
| Orientation | `src/orient.rs`, `Camera` in `src/main.rs` | The camera has a rotation (the bearing at the top) besides its centre and scale; `world_to_screen`/`screen_to_world`, panning, the overlays and hit tests all go through it, and the shader turns world offsets (positions, line normals) the same way while icon and glyph quads stay screen-aligned. Culling and label/icon declutter use the bounding box of the turned view. `Rotator` decides the rotation each frame (leg up, averaged course with a dead band and rate limit, held while the chart is being moved). |
| Render | `src/render.rs`, `src/shader.wgsl` | Pipelines for fills, lines, symbols, sprites and text with configurable MSAA, drawn to a non-sRGB target so blending happens in gamma space as in a browser. The chart is drawn into an overscan cache larger than the window, so panning within the margin is a texture copy. Lines are extruded along their normals in the vertex shader, so widths and dash patterns stay in screen pixels at every zoom. Built-in symbols are instanced quads drawn with SDF shapes. |

Panning within loaded blocks only updates the uniform buffer and the visible glyph list.

### Memory and loading

Nothing proportional to the chart's size is held but its labels and icons (~25 MB for 620k
features). The tiles stay in their file and are read again when needed: a block's fills and lines
as it comes into view (`src/stream.rs`), a depth-grid tile when a route needs it (`src/route.rs`),
the features under a tap. What reading every tile at load gives (labels, icons, named places, lock
gates, two-way route outlines) is kept in `~/Library/Caches/RustCPN/charts/` (Linux:
`~/.cache/RustCPN/charts/`), one file per chart, so opening a chart again reads that file instead
of its tiles. It is made again when the chart file, the style or sprite sheets, or the program
change. S-101 load results are not kept: its rules keep state about the chart as its tiles are
read.

A 14.5k-tile data set (z10 + z14, 620k features, 66 MB MBTiles) on an M1 Max opens in 0.6 s
(0.13 s with the kept load results) and holds ~95 MB once loaded (peak ~130 MB while loading).
In the window at harbour scale it uses ~570 MB in all, most of it the
GPU's: the streamed blocks, and the overscan cache with its MSAA and stencil targets (~180 MB
at 4× MSAA on a Retina display). The whole geometry would take 5 GB.

## Limitations

- Tiles are read from a local folder or MBTiles file; there is no fetching from a tile server.
  The first time a chart is opened (with a given style) all its tiles are read, for labels,
  icons and search, so that takes time in proportion to its size.
- Marks, lights and dangers are never hidden, so where they crowd at small scale they still
  overlap. Area labels sit on the published label point. Labels along lines are straight,
  turned to the line where it runs straight; they don't bend with it.
- The built-in style's depth colours use the Swedish 3/6 m scheme for every country.
- S-101: the geometry the rules build around a feature (augmented rays, arcs and paths) is not
  drawn (light sectors are drawn by RustCPN's own style instead, see Portrayal); nor are symbol offsets, text placement features or
  information types. Lines and fills ignore scale minimums. Loading takes several times
  longer than with the built-in style, since every feature goes through the Lua rules.
  The settings panel's *Min depth* doesn't change the safety contour of an open chart.
