struct Globals {
    center: vec2<f32>,    // world units
    viewport: vec2<f32>,  // physical px
    scale: f32,           // physical px per world unit
    zoom: f32,            // web-map zoom level equivalent
    dpr: f32,             // device pixel ratio
    night: f32,           // 1.0 = night sprite sheet
    rot: vec2<f32>,       // cos, sin of the bearing at the top of the screen
    _pad: vec2<f32>,
    palette: array<vec4<f32>, 256>,
};

@group(0) @binding(0) var<uniform> g: Globals;

// A world direction turned to the screen (the chart turned by -bearing).
fn turn(v: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(v.x * g.rot.x + v.y * g.rot.y, v.y * g.rot.x - v.x * g.rot.y);
}

fn world_to_px(p: vec2<f32>) -> vec2<f32> {
    return turn((p - g.center) * g.scale);
}

// Physical-pixel offset from screen centre (y down) to clip space.
fn px_to_clip(px: vec2<f32>) -> vec4<f32> {
    let c = px / (g.viewport * 0.5);
    return vec4<f32>(c.x, -c.y, 0.0, 1.0);
}

// ------------------------------------------------------------ fills

struct FillOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_fill(@location(0) pos: vec2<f32>, @location(1) color: u32) -> FillOut {
    var o: FillOut;
    o.pos = px_to_clip(world_to_px(pos));
    o.color = g.palette[color];
    return o;
}

@fragment
fn fs_fill(i: FillOut) -> @location(0) vec4<f32> {
    return i.color;
}

// ------------------------------------------------------------ lines
// Tessellated once with unit width; extruded along the lyon normal here so
// line width stays constant in screen pixels at every zoom.

struct LineOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) dist_px: f32,
    @location(2) @interpolate(flat) dash: u32,
};

@vertex
fn vs_line(
    @location(0) pos: vec2<f32>,
    @location(1) normal: vec2<f32>,
    @location(2) advance: f32,
    @location(3) width: f32,
    @location(4) color: u32,
    @location(5) dash: u32,
) -> LineOut {
    var o: LineOut;
    let w = max(width * g.dpr, 1.0);
    let px = world_to_px(pos) + turn(normal) * (w * 0.5);
    o.pos = px_to_clip(px);
    var c = g.palette[color];
    // Hairlines thinner than a pixel fade instead of aliasing.
    c.a = c.a * clamp(width * g.dpr, 0.4, 1.0);
    o.color = c;
    o.dist_px = advance * g.scale / g.dpr;
    o.dash = dash;
    return o;
}

@fragment
fn fs_line(i: LineOut) -> @location(0) vec4<f32> {
    var on = 0.0;
    var period = 1.0;
    if (i.dash == 1u) { on = 6.0; period = 10.0; }
    else if (i.dash == 2u) { on = 2.0; period = 4.5; }
    else if (i.dash == 3u) { on = 10.0; period = 15.0; }
    if (i.dash != 0u && (i.dist_px % period) > on) {
        discard;
    }
    return i.color;
}

// ------------------------------------------------------------ symbols

struct SymOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) local: vec2<f32>,  // logical px from centre
    @location(1) @interpolate(flat) shape: u32,
    @location(2) fill: vec4<f32>,
    @location(3) stroke: vec4<f32>,
    @location(4) radius: f32,
};

fn quad_corner(vi: u32) -> vec2<f32> {
    var c = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, 1.0), vec2<f32>(-1.0, 1.0),
    );
    return c[vi];
}

@vertex
fn vs_symbol(
    @builtin(vertex_index) vi: u32,
    @location(0) pos: vec2<f32>,
    @location(1) size: f32,
    @location(2) min_zoom: f32,
    @location(3) shape: u32,
    @location(4) fill: u32,
    @location(5) stroke: u32,
) -> SymOut {
    var o: SymOut;
    // Shrink symbols when zoomed out so the overview doesn't drown in them.
    let sz = size * clamp(1.0 - (13.5 - g.zoom) * 0.2, 0.5, 1.0);
    let half = sz * 0.5 + 1.5;
    let corner = quad_corner(vi);
    o.local = corner * half;
    o.pos = px_to_clip(world_to_px(pos) + o.local * g.dpr);
    if (g.zoom < min_zoom) {
        o.pos = vec4<f32>(2.0, 2.0, 2.0, 1.0); // culled
    }
    o.shape = shape;
    o.fill = g.palette[fill];
    o.stroke = g.palette[stroke];
    o.radius = sz * 0.5;
    return o;
}

fn sd_box(p: vec2<f32>, b: vec2<f32>) -> f32 {
    let d = abs(p) - b;
    return length(max(d, vec2<f32>(0.0))) + min(max(d.x, d.y), 0.0);
}

fn sd_triangle(p_in: vec2<f32>, r: f32) -> f32 {
    let k = sqrt(3.0);
    // Equilateral triangle, apex up (screen y is down, hence the flip).
    var p = vec2<f32>(abs(p_in.x) - r, -p_in.y + r / k);
    if (p.x + k * p.y > 0.0) {
        p = vec2<f32>(p.x - k * p.y, -k * p.x - p.y) / 2.0;
    }
    p.x = p.x - clamp(p.x, -2.0 * r, 0.0);
    return -length(p) * sign(p.y);
}

@fragment
fn fs_symbol(i: SymOut) -> @location(0) vec4<f32> {
    let p = i.local;
    let r = i.radius;
    var d: f32;
    var outline_only = false;
    switch i.shape {
        case 0u: { d = length(p) - r; }
        case 1u: { d = sd_box(p, vec2<f32>(r * 0.8)); }
        case 2u: { d = sd_triangle(p, r * 0.9); }
        case 3u: { d = (abs(p.x) + abs(p.y) - r) * 0.7071; }
        case 4u: {
            d = min(sd_box(p, vec2<f32>(r, r * 0.12)), sd_box(p, vec2<f32>(r * 0.12, r)));
            outline_only = true;
        }
        case 5u: { d = abs(length(p) - r * 0.8) - 0.6; outline_only = true; }
        case 6u: { d = sd_box(p, vec2<f32>(r * 0.28, r)); }
        default: {
            let q = vec2<f32>(p.x + p.y, p.x - p.y) * 0.7071;
            d = min(sd_box(q, vec2<f32>(r, r * 0.12)), sd_box(q, vec2<f32>(r * 0.12, r)));
            outline_only = true;
        }
    }
    let aa = 0.75;
    let shape_a = 1.0 - smoothstep(-aa, aa, d);
    if (outline_only) {
        return vec4<f32>(i.stroke.rgb, i.stroke.a * shape_a);
    }
    // 1px outline in the stroke colour, fill inside.
    let inner = 1.0 - smoothstep(-aa, aa, d + 1.0);
    let c = mix(i.stroke, i.fill, inner);
    return vec4<f32>(c.rgb, c.a * shape_a);
}

// ------------------------------------------------------------ sprites
// Sprite-sheet icons, centred on the feature like Mapbox GL does.

@group(1) @binding(0) var sprite_day: texture_2d<f32>;
@group(1) @binding(1) var sprite_night: texture_2d<f32>;
@group(1) @binding(2) var sprite_sampler: sampler;

struct SpriteOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) night: u32,
};

// icon-size sampled at zoom 12, 15, 17, linear in between (clamped).
fn icon_scale(s: vec3<f32>) -> f32 {
    let z = g.zoom;
    if (z <= 12.0) { return s.x; }
    if (z <= 15.0) { return mix(s.x, s.y, (z - 12.0) / 3.0); }
    if (z <= 17.0) { return mix(s.y, s.z, (z - 15.0) / 2.0); }
    return s.z;
}

@vertex
fn vs_sprite(
    @builtin(vertex_index) vi: u32,
    @location(0) pos: vec2<f32>,
    @location(1) uv_day: vec4<f32>,
    @location(2) uv_night: vec4<f32>,
    @location(3) size_day: vec2<f32>,
    @location(4) size_night: vec2<f32>,
    @location(5) scale: vec3<f32>,
    @location(6) rotate: f32,
    @location(7) zoom_range: vec2<f32>,
    @location(8) vis: f32,
    @location(9) map_aligned: f32,
) -> SpriteOut {
    var o: SpriteOut;
    let night = g.night > 0.5;
    let uvr = select(uv_day, uv_night, night);
    let size = select(size_day, size_night, night) * icon_scale(scale) * g.dpr;
    let t = quad_corner(vi) * 0.5 + 0.5;
    let half = g.viewport * 0.5;
    var centre = world_to_px(pos);
    // Icons stay upright on a turned chart unless their rotation is
    // relative to north (`icon-rotation-alignment: map`).
    var a = radians(rotate);
    if (map_aligned > 0.5) {
        a = a - atan2(g.rot.y, g.rot.x);
    }
    if (a == 0.0) {
        // Snap the top-left corner to the pixel grid for crisp 1:1 icons.
        centre = round(centre + half - size * 0.5) + size * 0.5 - half;
    }
    let l = (t - 0.5) * size;
    let r = vec2<f32>(l.x * cos(a) - l.y * sin(a), l.x * sin(a) + l.y * cos(a));
    o.pos = px_to_clip(centre + r);
    // Hidden by the zoom range or the icon declutter.
    if (g.zoom < zoom_range.x || g.zoom >= zoom_range.y || vis < 0.5) {
        o.pos = vec4<f32>(2.0, 2.0, 2.0, 1.0); // culled
    }
    o.uv = mix(uvr.xy, uvr.zw, t);
    o.night = select(0u, 1u, night);
    return o;
}

@fragment
fn fs_sprite(i: SpriteOut) -> @location(0) vec4<f32> {
    var c: vec4<f32>;
    if (i.night == 1u) {
        c = textureSampleLevel(sprite_night, sprite_sampler, i.uv, 0.0);
    } else {
        c = textureSampleLevel(sprite_day, sprite_sampler, i.uv, 0.0);
    }
    if (c.a <= 0.0) { discard; }
    // Sheets are premultiplied (clean filtering); blending expects straight.
    return vec4<f32>(c.rgb / c.a, c.a);
}

// ------------------------------------------------------------ sprite patterns

fn sample_sprite(night: u32, rect: vec4<f32>, t: vec2<f32>) -> vec4<f32> {
    // Inset by half a texel so repeats don't bleed into neighbouring icons.
    var c: vec4<f32>;
    if (night == 1u) {
        let h = 0.5 / vec2<f32>(textureDimensions(sprite_night));
        c = textureSampleLevel(sprite_night, sprite_sampler, mix(rect.xy + h, rect.zw - h, t), 0.0);
    } else {
        let h = 0.5 / vec2<f32>(textureDimensions(sprite_day));
        c = textureSampleLevel(sprite_day, sprite_sampler, mix(rect.xy + h, rect.zw - h, t), 0.0);
    }
    return c;
}

fn unpremultiply(c: vec4<f32>) -> vec4<f32> {
    if (c.a <= 0.0) { discard; }
    return vec4<f32>(c.rgb / c.a, c.a);
}

// Line width (logical px) sampled at zoom 12, 14, 15, 17.
fn line_width_at(w: vec4<f32>) -> f32 {
    let z = g.zoom;
    if (z <= 12.0) { return w.x; }
    if (z <= 14.0) { return mix(w.x, w.y, (z - 12.0) / 2.0); }
    if (z <= 15.0) { return mix(w.y, w.z, z - 14.0); }
    if (z <= 17.0) { return mix(w.z, w.w, (z - 15.0) / 2.0); }
    return w.w;
}

struct PatOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) coord: vec2<f32>,   // fill: pattern repeats; line: (px along, side)
    @location(1) @interpolate(flat) rect: vec4<f32>,
    @location(2) @interpolate(flat) night: u32,
    @location(3) @interpolate(flat) repeat_px: f32,
};

// fill-pattern: tiled at its pixel size, anchored to the map. Like Mapbox GL
// the tiling keeps a fixed size per integer zoom level.
@vertex
fn vs_patfill(
    @location(0) pos: vec2<f32>,
    @location(1) uv_day: vec4<f32>,
    @location(2) uv_night: vec4<f32>,
    @location(3) size_day: vec2<f32>,
    @location(4) size_night: vec2<f32>,
    @location(5) zoom_range: vec2<f32>,
) -> PatOut {
    var o: PatOut;
    let night = g.night > 0.5;
    let size = select(size_day, size_night, night);
    let scale_int = (g.scale / g.dpr) * exp2(floor(g.zoom) - g.zoom);
    o.pos = px_to_clip(world_to_px(pos));
    if (g.zoom < zoom_range.x || g.zoom >= zoom_range.y) {
        o.pos = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    o.coord = pos * scale_int / size;
    o.rect = select(uv_day, uv_night, night);
    o.night = select(0u, 1u, night);
    o.repeat_px = 0.0;
    return o;
}

@fragment
fn fs_patfill(i: PatOut) -> @location(0) vec4<f32> {
    return unpremultiply(sample_sprite(i.night, i.rect, fract(i.coord)));
}

// line-pattern: the image spans the line width and repeats along the line at
// its aspect ratio.
@vertex
fn vs_patline(
    @location(0) pos: vec2<f32>,
    @location(1) normal: vec2<f32>,
    @location(2) advance: f32,
    @location(3) side: f32,
    @location(4) width: vec4<f32>,
    @location(5) uv_day: vec4<f32>,
    @location(6) uv_night: vec4<f32>,
    @location(7) size_day: vec2<f32>,
    @location(8) size_night: vec2<f32>,
    @location(9) zoom_range: vec2<f32>,
) -> PatOut {
    var o: PatOut;
    let night = g.night > 0.5;
    let size = select(size_day, size_night, night);
    let w = line_width_at(width);
    o.pos = px_to_clip(world_to_px(pos) + turn(normal) * (w * g.dpr * 0.5));
    if (g.zoom < zoom_range.x || g.zoom >= zoom_range.y) {
        o.pos = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    o.coord = vec2<f32>(advance * g.scale / g.dpr, side);
    o.rect = select(uv_day, uv_night, night);
    o.night = select(0u, 1u, night);
    o.repeat_px = size.x * (w / size.y);
    return o;
}

@fragment
fn fs_patline(i: PatOut) -> @location(0) vec4<f32> {
    let u = fract(i.coord.x / i.repeat_px);
    return unpremultiply(sample_sprite(i.night, i.rect, vec2<f32>(u, i.coord.y)));
}

// ------------------------------------------------------------ coverage mask
// Stencil-only quads over a zoom level's tiles (no colour output).

@vertex
fn vs_cover(@builtin(vertex_index) vi: u32, @location(0) rect: vec4<f32>) -> @builtin(position) vec4<f32> {
    let t = quad_corner(vi) * 0.5 + 0.5;
    return px_to_clip(world_to_px(mix(rect.xy, rect.zw, t)));
}

@fragment
fn fs_cover() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0);
}

// ------------------------------------------------------------ text

@group(1) @binding(0) var atlas: texture_2d<f32>;
@group(1) @binding(1) var atlas_sampler: sampler;

struct TextOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) halo: vec4<f32>,
    @location(3) @interpolate(flat) turned: u32,
};

@vertex
fn vs_text(
    @builtin(vertex_index) vi: u32,
    @location(0) anchor: vec2<f32>,
    @location(1) offset: vec2<f32>,
    @location(2) size: vec2<f32>,
    @location(3) uv: vec4<f32>,
    @location(4) color: u32,
    @location(5) halo: u32,
    @location(6) angle: f32,
) -> TextOut {
    var o: TextOut;
    let t = quad_corner(vi) * 0.5 + 0.5;
    // Snap the anchor to the physical pixel grid so glyph texels map 1:1
    // onto screen pixels (no resampling blur).
    let half = g.viewport * 0.5;
    let a = floor(world_to_px(anchor) + half) - half;
    var q = offset + t * size;
    if (angle != 0.0) {
        // Labels along lines: turned about the anchor.
        q = vec2<f32>(q.x * cos(angle) - q.y * sin(angle), q.x * sin(angle) + q.y * cos(angle));
    }
    o.pos = px_to_clip(a + q);
    o.uv = mix(uv.xy, uv.zw, t);
    o.color = g.palette[color];
    o.halo = g.palette[halo];
    o.turned = select(0u, 1u, angle != 0.0);
    return o;
}

@fragment
fn fs_text(i: TextOut) -> @location(0) vec4<f32> {
    var s = textureSample(atlas, atlas_sampler, i.uv);
    if (i.turned == 1u) {
        // Turned glyphs no longer land 1:1 on pixels: filter them.
        let dim = vec2<f32>(textureDimensions(atlas));
        let p = i.uv * dim - 0.5;
        let f = fract(p);
        let b = vec2<i32>(floor(p));
        let t00 = textureLoad(atlas, b, 0);
        let t10 = textureLoad(atlas, b + vec2<i32>(1, 0), 0);
        let t01 = textureLoad(atlas, b + vec2<i32>(0, 1), 0);
        let t11 = textureLoad(atlas, b + vec2<i32>(1, 1), 0);
        s = mix(mix(t00, t10, f.x), mix(t01, t11, f.x), f.y);
    }
    let fill_a = s.r * i.color.a;
    let halo_a = s.g * i.halo.a;
    let a = fill_a + halo_a * (1.0 - fill_a);
    if (a <= 0.0) { discard; }
    let rgb = (i.color.rgb * fill_a + i.halo.rgb * halo_a * (1.0 - fill_a)) / a;
    return vec4<f32>(rgb, a);
}
