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
- **Style (optional)**: a Mapbox GL style JSON and its sprite sheets
  (`sprite[@2x].{json,png}`, day and night). Its `icon-image`, `line-pattern` and
  `fill-pattern` rules pick the symbols. Without a style, simple built-in symbols are drawn.

The built-in colours, labels and depth shading follow S-52 conventions, with the Swedish
3/6 m depth scheme.

## Running

Requires a recent stable Rust toolchain (edition 2024).

```bash
cargo run --release -- path/to/chart.mbtiles
cargo run --release -- path/to/tiles --night --center 18.71,59.37 --zoom 13
cargo run --release -- chart.mbtiles --screenshot out.png --size 1400x900 --zoom 14   # headless
cargo run --release -- chart.mbtiles --screenshot out.png --dpr 2                     # headless, 2× scale
cargo run --release -- --help
```

Without a path it opens the first `.mbtiles` file in `data/` (or `../data/`).

The style and sprites are found next to the data: from the folder that holds the MBTiles file
(or the tile folder), its parent is searched for `style/*.json` (preferring a name with
`light` or `day`) and `symbols/sprites/{light,night}/`. Pass `--style STYLE.json` and
`--sprites DIR` to point elsewhere.

```
my-chart/
├── data/chart.mbtiles
├── style/light.json
└── symbols/sprites/{light,night}/sprite[@2x].{json,png}
```

Controls: drag to pan, scroll or pinch to zoom, right-click for the point menu, `/` or `Cmd+F`
to search, `N` day/night, `R` reset, `+`/`-`, arrow keys, `Esc`.
The window title shows the cursor position, zoom and CPU time per frame (with the UI's share);
waiting for the display (vsync) is not counted. `--bench N` opens the window, pans for N frames
and prints a per-stage timing breakdown (add `--no-ui` to compare without the panel).

### Chart tools panel

An egui panel (top left) over the chart:

- **Search**: fuzzy search over every named feature (`OBJNAM`: places, sea areas, beacons,
  buoys, lighthouses, bridges…). Case- and accent-insensitive (`ingaro` → Ingarö), matches
  abbreviations (`sndhmn` → Sandhamn) and tolerates a typo or two. Ties go to the place
  nearest the view. Typing a position (`59.35 18.72`, `59°21.0'N 18°43.2'E`) offers to go there.
  `↑`/`↓` and `Enter` pick a result; `A`/`B`/`⭐` on a row set it as route start, destination,
  or save it.
- **Saved positions**: right-click the chart → *Save position*, or *Save view centre*. Click a
  name to go there, double-click to rename. Stored in
  `~/Library/Application Support/RustCPN/bookmarks.json` (Linux: `~/.config/RustCPN/`;
  override with `RUSTCPN_BOOKMARKS=path`).
- **Route**: set A and B from the right-click menu, a search result or a saved position.
  A* over a ~10 m depth grid. Always shown: *Min depth* and *Speed*. Under *Advanced
  routing* (collapsed by default): a soft *Prefer depth* (default 6 m), a soft *Keep from
  shore* margin (75 m), *Prefer fairways* (0–50 %, default 20 %) with checkboxes for which
  waterways count (*Fairway areas*, *Tracks & routes*), *Corner smoothing* (0–20 %, default
  5 %) and *Lock wait* (default 60 min). Routes go through locks, counting each lock's wait as
  the distance you would sail meanwhile, and list the locks passed. Bridge clearances are not
  checked. Shows distance, time at the given speed, waits, the share on fairways/tracks, and
  course and distance per leg.
- **Settings**: the route settings, day/night, anti-aliasing, GPU preference and whether
  *Advanced routing* is open are saved as you change them to `settings.json` next to
  `bookmarks.json` (override with `RUSTCPN_SETTINGS=path`) and restored at start-up.
  Command-line options override them for that run; headless `--screenshot` runs neither read
  nor write them.

Headless: `--search TEXT` fills the search box and `--route LON,LAT:LON,LAT` plans a route,
so both show in `--screenshot` output, and the route summary (locks, warnings) is printed.
Planner options: `--min-depth M`, `--pref-depth M`, `--shore M`, `--fairway-pref PCT`,
`--smoothing PCT`, `--lock-wait MIN`, `--shortest`. `--grid` shades the depth grid (red: too
shallow, green: waterway, blue: lock chamber). `--no-ui` hides the panel. `--msaa 1|2|4|8`
sets anti-aliasing.

## How the route planner works

See [`src/route.rs`](src/route.rs).

Each z14 tile is rasterised at load time into a 128×128 grid (about 10 m per cell; 237 MB
for a 14k-tile data set, built in parallel with the geometry). Shoreline constructions
(quays, piers) are drawn as thin 8-connected lines, one cell per step, so a narrow canal
or a bridge opening between fender walls stays open while piers stay watertight (the search
never cuts a corner). Lighthouses and beacons block their cell like islets (they often stand
in the water off a point). Each cell holds the minimum depth (half metres, up to 31 m) and two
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

Limits: it is a planning sketch on simplified data, not a navigation tool. Traffic rules,
opening hours, bridge clearances and depth contours inside an area are ignored.

## How the renderer works

| Stage | File | Notes |
|---|---|---|
| Decode | `src/mvt.rs` | Hand-written protobuf/MVT decoder, no codegen. |
| Style | `src/style.rs` | S-57 layer and attributes → fill, stroke, symbol or label. Colours are palette indices (like S-52 colour tokens), so switching day/night only changes one uniform. |
| Build | `src/scene.rs` | Tiles of every zoom level are loaded in parallel (rayon) and grouped into blocks of 8×8 tiles. Polygons are clipped to the tile square and tessellated with lyon; lines are clipped and stroke-tessellated once at unit width. Everything is merged into a few large buffers, sorted by draw priority. |
| Zoom levels | `src/lod.rs` | Each frame the most detailed level is used until the camera is 4 zoom levels below it (z14 down to zoom 10, exclusive), then the next level down. The chosen level draws first and marks its tiles in a stencil mask; other levels only fill the gaps. Blocks that are off-screen or fully covered by a better level are skipped on the CPU. |
| Icons | `src/mbstyle.rs`, `src/sprites.rs` | The style's `icon-image`, `filter`, `icon-size`, `icon-rotate` and min/max zoom rules are evaluated by a small Mapbox-expression interpreter. Icons come from the day/night sprite sheets (1× or 2× by display scale) and are drawn centred on the feature, as in Mapbox GL. `line-pattern` (cables, pipelines, restricted-area edges, ferries…) and `fill-pattern` (unsurveyed areas, woods, reed…) use the same rules: line patterns stretch across the line width and repeat along it; fill patterns tile at their pixel size per integer zoom. |
| Text | `src/text.rs` | Glyphs are rasterised at their exact on-screen pixel size from a system font (Helvetica Neue Medium on macOS, with fallbacks for Linux and Windows), snapped to the pixel grid and sampled 1:1. The halo is pre-dilated into a second channel. The atlas is rebuilt when the display scale changes. Labels are laid out once and decluttered on the CPU in priority order with a screen grid whenever the camera moves. |
| Tiles | `src/tiles.rs` | Tile folder or MBTiles file. |
| Routing | `src/route.rs` | Depth grid, locks, route planner. |
| UI | `src/ui.rs`, `src/search.rs`, `src/geo.rs` | egui panel drawn into the same frame after the chart; markers and the route are painted by egui in screen space from the camera. |
| Render | `src/render.rs`, `src/shader.wgsl` | Pipelines for fills, lines, symbols, sprites and text with configurable MSAA, drawn to a non-sRGB target so blending happens in gamma space as in a browser. The chart is drawn into an overscan cache larger than the window, so panning within the margin is a texture copy. Lines are extruded along their normals in the vertex shader, so widths and dash patterns stay in screen pixels at every zoom. Built-in symbols are instanced quads drawn with SDF shapes. |

A 14.5k-tile data set (z10 + z14, 410k features, about 8M fill and 8.5M line triangles)
loads in about 1 s on an M1 Max. The whole chart sits in GPU memory, so panning and zooming
only update the uniform buffer and the visible glyph list.

## Limitations

- All tiles stay in GPU memory. There is no streaming, eviction or fetching from a tile server.
- Icons are not decluttered. Area labels sit on the published label point. Text does not
  follow lines.
- The depth colours use the Swedish 3/6 m scheme for every country.
