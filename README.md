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

`--mobile` shows the phone layout instead of the panel: map buttons down the right edge (day/night,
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

Controls: drag to pan, scroll or pinch to zoom (touch screens too: one finger pans, two pinch), right-click for the point menu, `/` or `Cmd+F`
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
the bottom right, and a scale bar with the view centre's position and the zoom level at the bottom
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
- **Settings** (the gear, top right), in three tabs: *Routing* (above), *Chart* (chart, style, the
  Charts and Styles folders, the debug grid) and *Display* (anti-aliasing, GPU). The folders (*Choose…* opens a folder picker,
  *Automatic* goes back to looking for `data/` and `style/`; the chart lists update and the
  chart reloads if needed), the route settings, day/night, anti-aliasing, GPU preference
  and the panel width are saved as you change them to `settings.json` next to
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

Each z14 tile is rasterised at load time into a 128×128 grid (about 10 m per cell; 237 MB
for a 14k-tile data set, built in parallel with the geometry). Shoreline constructions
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
tiles, whose bytes are kept after loading for this (for MBTiles, still compressed). If that
route crosses less, it replaces the stretch: a real passage then needs no crossing at all,
otherwise the crossing is measured at the finer resolution. Each remaining crossing is listed
as a warning with its position, length and the shallowest charted depth on it. The finer grid
has no lock chambers or two-way route areas, so stretches near a lock are not refined.

**Narrow passages**: the grid samples each ~10 m cell at its centre, so a passage
narrower than about a cell and a half can be cut, and the planner then takes any detour that
exists, however long, without noticing. So narrow passages are looked for as well: at load, cells that have deeper charted water
somewhere inside than their centre shows (the edge of a deeper depth area crosses them, or a
thin shoreline construction is drawn over them; not where a rock, wreck or beacon stands) are
remembered as candidates, one bit per cell, kept apart from the depth grid (~12 MB more for
14k tiles). The search may pass through candidate cells that are too shallow or blocked at an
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
| Build | `src/scene.rs` | At load, every tile of every zoom level is read in parallel (rayon) for its labels, icons, named places and routing data, and the tiles are grouped into blocks of 8×8. A block's fills and lines are built only when it is needed: polygons are clipped to the tile square and tessellated with lyon, lines are clipped and stroke-tessellated once at unit width, and the block's geometry is merged into buffers sorted by draw priority. |
| Streaming | `src/stream.rs` | Each time the chart is drawn, the blocks it is missing (in view first, nearest the middle first, then those one view-width around) go to two worker threads, and finished blocks are uploaded to the GPU between frames. When the streamed geometry passes a budget (384 MB on iOS, 1.5 GB elsewhere) the blocks drawn least recently are freed. |
| Zoom levels | `src/lod.rs` | Each frame the most detailed level is used until the camera is 4 zoom levels below it (z14 down to zoom 10, exclusive), then the next level down. The chosen level draws first and marks its tiles in a stencil mask; other levels only fill the gaps. Blocks that are off-screen or fully covered by a better level are skipped on the CPU; while a block is still streaming in, the coarser level's block under it is drawn instead. |
| Icons | `src/mbstyle.rs`, `src/sprites.rs` | The style's `icon-image`, `filter`, `icon-size`, `icon-rotate` and min/max zoom rules are evaluated by a small Mapbox-expression interpreter. Icons come from the day/night sprite sheets (1× or 2× by display scale) and are drawn centred on the feature, as in Mapbox GL. `line-pattern` (cables, pipelines, restricted-area edges, ferries…) and `fill-pattern` (unsurveyed areas, woods, reed…) use the same rules: line patterns stretch across the line width and repeat along it; fill patterns tile at their pixel size per integer zoom. |
| Text | `src/text.rs` | Glyphs are rasterised at their exact on-screen pixel size from a system font (Helvetica Neue Medium on macOS and iOS, with fallbacks for Linux and Windows, or a `.ttf` in a `fonts/` folder next to the program), snapped to the pixel grid and sampled 1:1. The halo is pre-dilated into a second channel. The atlas is rebuilt when the display scale changes. Labels are laid out once and decluttered on the CPU in priority order with a screen grid whenever the camera moves. |
| Tiles | `src/tiles.rs` | Tile folder or MBTiles file. |
| Routing | `src/route.rs` | Depth grid, locks, route planner. |
| | `src/mesh.rs` | Narrow passages checked against the chart outlines (constrained Delaunay triangulation, `spade`). |
| UI | `src/ui.rs`, `src/search.rs`, `src/geo.rs` | egui panel drawn into the same frame after the chart; markers and the route are painted by egui in screen space from the camera. |
| Render | `src/render.rs`, `src/shader.wgsl` | Pipelines for fills, lines, symbols, sprites and text with configurable MSAA, drawn to a non-sRGB target so blending happens in gamma space as in a browser. The chart is drawn into an overscan cache larger than the window, so panning within the margin is a texture copy. Lines are extruded along their normals in the vertex shader, so widths and dash patterns stay in screen pixels at every zoom. Built-in symbols are instanced quads drawn with SDF shapes. |

A 14.5k-tile data set (z10 + z14, 620k features) opens in about 1 s on an M1 Max, using
about 1 GB of memory at harbour scale instead of the 5 GB its whole geometry takes. Panning
within loaded blocks only updates the uniform buffer and the visible glyph list.

## Limitations

- Tiles are read from a local folder or MBTiles file; there is no fetching from a tile server.
  All tiles are read once at load (for labels, search and routing), so opening a chart still
  takes time in proportion to its size.
- Icons are not decluttered. Area labels sit on the published label point. Text does not
  follow lines.
- The built-in style's depth colours use the Swedish 3/6 m scheme for every country.
- S-101: light sector arcs and other geometry the rules build around a feature (augmented
  rays, arcs and paths) are not drawn; nor are symbol offsets, text placement features or
  information types. Lines and fills ignore scale minimums. Loading takes several times
  longer than with the built-in style, since every feature goes through the Lua rules.
  The settings panel's *Min depth* doesn't change the safety contour of an open chart.
