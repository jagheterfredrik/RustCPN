//! wgpu renderer: pipelines for fills, lines, symbols and text, plus a
//! stencil-only pipeline that masks tiles already drawn by a better zoom level,
//! all drawing from static GPU buffers; only a uniform block and the decluttered glyph
//! list change from frame to frame.
//!
//! The chart is drawn into an overscan cache [`OVERSCAN`] px larger than the
//! window on every side; each frame copies the visible window out of it at
//! an integer pixel offset. Panning within the margin redraws nothing but
//! that copy; the caller decides when the cache must be drawn again.

use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;
use winit::window::Window;

use crate::lod::FramePlan;
use crate::scene::{BlockGeo, Chunked, DrawRange, GpuFill, GpuLine, GpuPatFill, GpuPatLine, GpuSprite, GpuSymbol, Scene};
use crate::sprites;
use crate::style::PALETTE_LEN;
use crate::text::{self, Atlas, GpuGlyph, Labels};

/// GPU choices made by the user (Settings pane).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct GpuOptions {
    /// MSAA samples per pixel (1 = off). Falls back to the nearest count
    /// the GPU supports.
    pub msaa: u32,
    /// Ask for the high-performance (discrete) GPU instead of the
    /// low-power one. Only read at start-up.
    pub high_performance: bool,
}

/// Sample counts offered in the settings.
pub const MSAA_CHOICES: [u32; 4] = [1, 2, 4, 8];

/// Extra physical pixels drawn on each side of the window, so the view can
/// move this far before the chart has to be drawn again.
pub const OVERSCAN: u32 = 256;

/// Chart frame to draw into the cache before showing it.
pub struct ChartFrame<'a> {
    /// `viewport` must be the cache size ([`Renderer::cache_size`]).
    pub globals: &'a Globals,
    pub clear: [f32; 4],
    pub plan: &'a FramePlan,
}

/// The overscan cache: the resolved chart plus its MSAA and stencil targets.
struct Cache {
    width: u32,
    height: u32,
    samples: u32,
    /// None without MSAA: the chart is drawn straight into `view`.
    msaa_view: Option<wgpu::TextureView>,
    stencil_view: wgpu::TextureView,
    view: wgpu::TextureView,
    blit_bg: wgpu::BindGroup,
    /// The title bar's frosting: the boxed quarter-size copy of the top of
    /// the chart, and the bind group that fills it.
    glass_view: wgpu::TextureView,
    glass_size: [u32; 2],
    down_bg: wgpu::BindGroup,
}

impl Cache {
    /// VRAM: resolved colour, stencil and (with MSAA) the multisampled colour.
    fn bytes(&self) -> usize {
        let px = (self.width * self.height) as usize;
        px * (4 + self.samples as usize + if self.msaa_view.is_some() { 4 * self.samples as usize } else { 0 })
    }

    fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        w: u32,
        h: u32,
        msaa: u32,
        layout: &wgpu::BindGroupLayout,
        blit_buf: &wgpu::Buffer,
        down_layout: &wgpu::BindGroupLayout,
        glass_sampler: &wgpu::Sampler,
    ) -> Self {
        let (width, height) = (w + 2 * OVERSCAN, h + 2 * OVERSCAN);
        let view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("chart cache"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let glass_size = [w.div_ceil(4).max(1), GLASS_ROWS];
        let glass_view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("title bar glass"),
                size: wgpu::Extent3d { width: glass_size[0], height: glass_size[1], depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let blit_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("blit"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: blit_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&glass_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(glass_sampler) },
            ],
        });
        let down_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("glass down"),
            layout: down_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: blit_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
            ],
        });
        Self {
            width,
            height,
            samples: msaa,
            msaa_view: (msaa > 1).then(|| msaa_target(device, format, width, height, msaa)),
            stencil_view: stencil_target(device, width, height, msaa),
            view,
            blit_bg,
            glass_view,
            glass_size,
            down_bg,
        }
    }
}

/// Rows of the title bar's frosting texture (a quarter of the resolution):
/// enough for the bar and the blur's reach below it.
const GLASS_ROWS: u32 = 64;

/// Copies the window-sized part of the cache at an integer texel offset.
/// `glass` is the see-through title bar's frosting (a Mac's): its height
/// (px) and strength (per mille). `fs_down` first boxes the top of the
/// chart into a quarter-size texture (from 96 px above the window, out of
/// the overscan); under the bar the blit frosts that evenly (a wide blur,
/// a little more colour and light) with a lit lower edge.
const BLIT_WGSL: &str = r#"
struct Blit { offset: vec2<i32>, glass: vec2<i32> };
@group(0) @binding(0) var<uniform> b: Blit;
@group(0) @binding(1) var src: texture_2d<f32>;
@group(0) @binding(2) var glass: texture_2d<f32>;
@group(0) @binding(3) var smp: sampler;

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let t = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    return vec4<f32>(t * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_down(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let top = vec2<i32>(textureDimensions(src)) - 1;
    let base = vec2<i32>(i32(p.x) * 4, i32(p.y) * 4 - 96) + b.offset;
    var acc = vec3<f32>(0.0);
    for (var j = 0; j < 4; j++) {
        for (var i = 0; i < 4; i++) {
            acc += textureLoad(src, clamp(base + vec2<i32>(i, j), vec2<i32>(0), top), 0).rgb;
        }
    }
    return vec4<f32>(acc / 16.0, 1.0);
}

@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let top = vec2<i32>(textureDimensions(src)) - 1;
    let q = clamp(vec2<i32>(p.xy) + b.offset, vec2<i32>(0), top);
    var c = textureLoad(src, q, 0).rgb;
    let h = f32(b.glass.x);
    let k = f32(b.glass.y) / 1000.0;
    if (k > 0.0 && p.y < h) {
        let dims = vec2<f32>(textureDimensions(glass));
        let c0 = vec2<f32>(p.x / 4.0, (p.y + 96.0) / 4.0);
        // Frosted evenly over the whole bar: a wide gaussian (sigma half
        // the bar's height, 28 px on a 2x screen) leaves only the colours.
        let sigma = h * 0.5 / 4.0;
        var acc = vec3<f32>(0.0);
        var wsum = 0.0;
        // Taps at most 1.75 texels apart, so the linear filter leaves no
        // gaps (a grid would show on fine lines).
        for (var j = -8; j <= 8; j++) {
            for (var i = -8; i <= 8; i++) {
                let d = vec2<f32>(f32(i), f32(j)) * min(sigma / 4.0, 1.75);
                let w = exp(-0.5 * dot(d, d) / (sigma * sigma));
                acc += textureSampleLevel(glass, smp, (c0 + d) / dims, 0.0).rgb * w;
                wsum += w;
            }
        }
        var g = acc / wsum;
        // A little more colour and light, as the glass looks on screen.
        let l = dot(g, vec3<f32>(0.2126, 0.7152, 0.0722));
        g = clamp(mix(vec3<f32>(l), g, 1.35), vec3<f32>(0.0), vec3<f32>(1.0));
        g = 1.0 - (1.0 - g) * 0.92;
        // A crisp, lit lower edge, as glass catches the light.
        if (p.y > h - 1.0) {
            g = mix(g, vec3<f32>(1.0), 0.45);
        }
        c = mix(c, g, k);
    }
    return vec4<f32>(c, 1.0);
}
"#;

/// Draws on top of the finished chart (the UI): gets the device, queue,
/// the frame's encoder and its resolved colour view.
pub type Overlay<'a> = &'a mut dyn FnMut(&wgpu::Device, &wgpu::Queue, &mut wgpu::CommandEncoder, &wgpu::TextureView);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Globals {
    pub center: [f32; 2],
    pub viewport: [f32; 2],
    pub scale: f32,
    pub zoom: f32,
    pub dpr: f32,
    /// 1.0 for the night sprite sheet.
    pub night: f32,
    /// The chart's rotation: cos and sin of the bearing at the top.
    pub rot: [f32; 2],
    pub _pad: [f32; 2],
    pub palette: [[f32; 4]; PALETTE_LEN],
}

pub struct Renderer {
    pub window: Option<Arc<Window>>,
    /// Last frame's CPU time in ms: [waiting for the surface texture,
    /// encoding, submit + present].
    pub timings: [f64; 3],
    surface: Option<wgpu::Surface<'static>>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    cache: Cache,
    blit_pipe: wgpu::RenderPipeline,
    blit_layout: wgpu::BindGroupLayout,
    blit_buf: wgpu::Buffer,
    /// The title bar's frosting: height (px) and strength (0 to 1).
    pub glass: (u32, f32),
    down_layout: wgpu::BindGroupLayout,
    down_pipe: wgpu::RenderPipeline,
    glass_sampler: wgpu::Sampler,
    pipes: Pipelines,
    globals_layout: wgpu::BindGroupLayout,
    /// MSAA samples per pixel, and the counts this GPU allows.
    msaa: u32,
    msaa_counts: Vec<u32>,
    adapter_name: String,

    globals_buf: wgpu::Buffer,
    globals_bg: wgpu::BindGroup,
    atlas_bg: wgpu::BindGroup,
    atlas_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,

    rect_buf: wgpu::Buffer,
    pat_fills: Vec<Option<(wgpu::Buffer, wgpu::Buffer, u32)>>,
    pat_lines: Vec<Option<(wgpu::Buffer, wgpu::Buffer, u32)>>,
    sprite_buf: wgpu::Buffer,
    sprite_vis_buf: wgpu::Buffer,
    icons: text::IconPlacer,
    sprite_bg: wgpu::BindGroup,
    sprite_layout: wgpu::BindGroupLayout,
    sprite_sampler: wgpu::Sampler,
    sprite_src: SpriteSource,

    /// (vertex buffer, index buffer, index count) per chunk, in draw order.
    fills: Vec<Option<(wgpu::Buffer, wgpu::Buffer, u32)>>,
    lines: Vec<Option<(wgpu::Buffer, wgpu::Buffer, u32)>>,
    sym_buf: wgpu::Buffer,
    glyph_buf: wgpu::Buffer,
    glyph_count: u32,

    pub labels: Labels,
    dpr: f32,
    visible_glyphs: Vec<GpuGlyph>,
}

fn buffer<T: Pod>(device: &wgpu::Device, label: &str, data: &[T], usage: wgpu::BufferUsages) -> wgpu::Buffer {
    let mut bytes = bytemuck::cast_slice(data).to_vec();
    if bytes.is_empty() {
        bytes.resize(16, 0);
    }
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents: &bytes, usage })
}

/// GPU buffers for a scene's static geometry.
struct SceneBufs {
    /// (vertex buffer, index buffer, index count) per chunk, in draw order.
    fills: Vec<Option<(wgpu::Buffer, wgpu::Buffer, u32)>>,
    lines: Vec<Option<(wgpu::Buffer, wgpu::Buffer, u32)>>,
    pat_fills: Vec<Option<(wgpu::Buffer, wgpu::Buffer, u32)>>,
    pat_lines: Vec<Option<(wgpu::Buffer, wgpu::Buffer, u32)>>,
    sym_buf: wgpu::Buffer,
    rect_buf: wgpu::Buffer,
    sprite_buf: wgpu::Buffer,
    /// Per sprite visibility (f32), written by `Renderer::update_icons`.
    sprite_vis_buf: wgpu::Buffer,
}

impl SceneBufs {
    /// The scene's instance data. Fills and lines start empty: blocks are
    /// uploaded into slots as they stream in (`Renderer::upload_block`).
    fn new(device: &wgpu::Device, scene: &Scene) -> Self {
        use wgpu::BufferUsages as U;
        SceneBufs {
            fills: Vec::new(),
            lines: Vec::new(),
            pat_fills: Vec::new(),
            pat_lines: Vec::new(),
            sym_buf: buffer(device, "symbols", &scene.symbols, U::VERTEX),
            rect_buf: buffer(device, "tile rects", &scene.tile_rects, U::VERTEX),
            sprite_buf: buffer(device, "sprites", &scene.sprites, U::VERTEX),
            sprite_vis_buf: buffer(device, "sprite visibility", &vec![1.0f32; scene.sprites.len().max(1)], U::VERTEX | U::COPY_DST),
        }
    }
}

/// A block's fills and lines on the GPU: its slots per kind, the draw ranges
/// pointing into them, and their size.
pub struct GpuBlock {
    pub fills: Vec<DrawRange>,
    pub pat_fills: Vec<DrawRange>,
    pub pat_lines: Vec<DrawRange>,
    pub lines: Vec<DrawRange>,
    pub bytes: usize,
}

/// Puts `c`'s meshes into free slots of `slots` and returns its ranges
/// renumbered to those slots.
fn upload_chunked<V: Pod>(
    device: &wgpu::Device,
    name: &str,
    slots: &mut Vec<Option<(wgpu::Buffer, wgpu::Buffer, u32)>>,
    c: &Chunked<V>,
) -> Vec<DrawRange> {
    let ids: Vec<u32> = c
        .meshes
        .iter()
        .map(|m| {
            // An empty mesh has no ranges: it needs no slot.
            if m.indices.is_empty() {
                return u32::MAX;
            }
            let b = Some((
                buffer(device, name, &m.vertices, wgpu::BufferUsages::VERTEX),
                buffer(device, name, &m.indices, wgpu::BufferUsages::INDEX),
                m.indices.len() as u32,
            ));
            match slots.iter().position(Option::is_none) {
                Some(i) => {
                    slots[i] = b;
                    i as u32
                }
                None => {
                    slots.push(b);
                    (slots.len() - 1) as u32
                }
            }
        })
        .collect();
    c.ranges.iter().map(|r| DrawRange { chunk: ids[r.chunk as usize], indices: r.indices.clone() }).collect()
}

fn free_ranges(slots: &mut [Option<(wgpu::Buffer, wgpu::Buffer, u32)>], ranges: &[DrawRange]) {
    for r in ranges {
        if let Some(s) = slots.get_mut(r.chunk as usize) {
            *s = None;
        }
    }
}

fn stencil_target(device: &wgpu::Device, width: u32, height: u32, samples: u32) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("stencil"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Stencil8,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default())
}

fn msaa_target(device: &wgpu::Device, format: wgpu::TextureFormat, width: u32, height: u32, samples: u32) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("msaa"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default())
}

/// The chart pipelines; rebuilt when the MSAA sample count changes.
struct Pipelines {
    fill_pipe: wgpu::RenderPipeline,
    line_pipe: wgpu::RenderPipeline,
    sym_pipe: wgpu::RenderPipeline,
    sprite_pipe: wgpu::RenderPipeline,
    patfill_pipe: wgpu::RenderPipeline,
    patline_pipe: wgpu::RenderPipeline,
    cover_pipe: wgpu::RenderPipeline,
    text_pipe: wgpu::RenderPipeline,
}

impl Pipelines {
    fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        msaa: u32,
        globals_layout: &wgpu::BindGroupLayout,
        sprite_layout: &wgpu::BindGroupLayout,
        atlas_layout: &wgpu::BindGroupLayout,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("shader.wgsl"));
        let layout_g = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[globals_layout],
            push_constant_ranges: &[],
        });
        let layout_s = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[globals_layout, sprite_layout],
            push_constant_ranges: &[],
        });
        let layout_t = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[globals_layout, atlas_layout],
            push_constant_ranges: &[],
        });
        // Geometry only draws where the stencil is still 0 (no better zoom
        // level drew there); the cover pass writes 1 over a level's tiles.
        let test = wgpu::StencilFaceState {
            compare: wgpu::CompareFunction::Equal,
            fail_op: wgpu::StencilOperation::Keep,
            depth_fail_op: wgpu::StencilOperation::Keep,
            pass_op: wgpu::StencilOperation::Keep,
        };
        let always = wgpu::StencilFaceState { compare: wgpu::CompareFunction::Always, ..test };
        let write = wgpu::StencilFaceState { pass_op: wgpu::StencilOperation::Replace, ..always };
        let make_full = |name: &str,
                         layout: &wgpu::PipelineLayout,
                         vs: &str,
                         fs: &str,
                         buffers: &[wgpu::VertexBufferLayout],
                         stencil: wgpu::StencilFaceState,
                         write_mask: wgpu::ColorWrites| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(name),
                layout: Some(layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some(vs), compilation_options: Default::default(), buffers },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::ALPHA_BLENDING), write_mask })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Stencil8,
                    depth_write_enabled: false,
                    depth_compare: wgpu::CompareFunction::Always,
                    stencil: wgpu::StencilState { front: stencil, back: stencil, read_mask: 0xff, write_mask: 0xff },
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count: msaa, ..Default::default() },
                multiview: None,
                cache: None,
            })
        };
        let make = |name: &str, layout: &wgpu::PipelineLayout, vs: &str, fs: &str, buffers: &[wgpu::VertexBufferLayout]| {
            make_full(name, layout, vs, fs, buffers, test, wgpu::ColorWrites::ALL)
        };
        let fill_pipe = make(
            "fill",
            &layout_g,
            "vs_fill",
            "fs_fill",
            &[wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<GpuFill>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Uint32],
            }],
        );
        let line_pipe = make(
            "line",
            &layout_g,
            "vs_line",
            "fs_line",
            &[wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<GpuLine>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![
                    0 => Float32x2, 1 => Float32x2, 2 => Float32, 3 => Float32, 4 => Uint32, 5 => Uint32
                ],
            }],
        );
        let sym_pipe = make(
            "symbol",
            &layout_g,
            "vs_symbol",
            "fs_symbol",
            &[wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<GpuSymbol>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![
                    0 => Float32x2, 1 => Float32, 2 => Float32, 3 => Uint32, 4 => Uint32, 5 => Uint32
                ],
            }],
        );
        let sprite_pipe = make(
            "sprite",
            &layout_s,
            "vs_sprite",
            "fs_sprite",
            &[
                wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<GpuSprite>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x2, 1 => Float32x4, 2 => Float32x4, 3 => Float32x2,
                        4 => Float32x2, 5 => Float32x3, 6 => Float32, 7 => Float32x2, 9 => Float32
                    ],
                },
                wgpu::VertexBufferLayout {
                    // Per sprite: shown (1) or hidden by the icon declutter (0).
                    array_stride: 4,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![8 => Float32],
                },
            ],
        );
        let patfill_pipe = make(
            "pattern fill",
            &layout_s,
            "vs_patfill",
            "fs_patfill",
            &[wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<GpuPatFill>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![
                    0 => Float32x2, 1 => Float32x4, 2 => Float32x4, 3 => Float32x2, 4 => Float32x2, 5 => Float32x2
                ],
            }],
        );
        let patline_pipe = make(
            "pattern line",
            &layout_s,
            "vs_patline",
            "fs_patline",
            &[wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<GpuPatLine>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![
                    0 => Float32x2, 1 => Float32x2, 2 => Float32, 3 => Float32, 4 => Float32x4,
                    5 => Float32x4, 6 => Float32x4, 7 => Float32x2, 8 => Float32x2, 9 => Float32x2
                ],
            }],
        );
        let cover_pipe = make_full(
            "cover",
            &layout_g,
            "vs_cover",
            "fs_cover",
            &[wgpu::VertexBufferLayout {
                array_stride: 16,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![0 => Float32x4],
            }],
            write,
            wgpu::ColorWrites::empty(),
        );
        let text_pipe = make_full(
            "text",
            &layout_t,
            "vs_text",
            "fs_text",
            &[wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<GpuGlyph>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![
                    0 => Float32x2, 1 => Float32x2, 2 => Float32x2, 3 => Float32x4,
                    4 => Uint32, 5 => Uint32, 6 => Float32
                ],
            }],
            always,
            wgpu::ColorWrites::ALL,
        );

        Self { fill_pipe, line_pipe, sym_pipe, sprite_pipe, patfill_pipe, patline_pipe, cover_pipe, text_pipe }
    }
}

impl Renderer {
    /// With a window, renders to its surface; without, renders offscreen at
    /// `size` (used for `--screenshot`).
    pub async fn new(
        window: Option<Arc<Window>>,
        size: (u32, u32),
        dpr: f32,
        scene: &Scene,
        sprite_src: SpriteSource,
        opts: GpuOptions,
    ) -> anyhow::Result<Self> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let surface = match &window {
            Some(w) => Some(instance.create_surface(w.clone())?),
            None => None,
        };
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: if opts.high_performance {
                    wgpu::PowerPreference::HighPerformance
                } else {
                    wgpu::PowerPreference::LowPower
                },
                compatible_surface: surface.as_ref(),
                force_fallback_adapter: false,
            })
            .await
            .ok_or_else(|| anyhow::anyhow!("no GPU adapter"))?;
        let info = adapter.get_info();
        let adapter_name = format!("{} ({:?})", info.name, info.backend);
        eprintln!("GPU: {adapter_name}");
        // Sample counts other than 1 and 4 need this feature where the GPU has it.
        let specific = adapter.features() & wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES;
        let (device, queue) = adapter
            .request_device(
                &wgpu::DeviceDescriptor {
                    label: None,
                    required_features: specific,
                    required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
                    memory_hints: wgpu::MemoryHints::Performance,
                },
                None,
            )
            .await?;

        let (format, alpha_mode) = match &surface {
            Some(s) => {
                let caps = s.get_capabilities(&adapter);
                // Non-sRGB target: blend in gamma space like browsers (and Mapbox GL)
                // do. Linear-space blending makes dark text on light ground look thin.
                let f = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0]);
                (f, caps.alpha_modes[0])
            }
            None => (wgpu::TextureFormat::Rgba8Unorm, wgpu::CompositeAlphaMode::Opaque),
        };
        // Counts usable for both the colour and the stencil target.
        let msaa_counts: Vec<u32> = if specific.is_empty() {
            vec![1, 4]
        } else {
            let c = adapter.get_texture_format_features(format).flags;
            let st = adapter.get_texture_format_features(wgpu::TextureFormat::Stencil8).flags;
            MSAA_CHOICES.into_iter().filter(|&n| c.sample_count_supported(n) && st.sample_count_supported(n)).collect()
        };
        let msaa = nearest_count(&msaa_counts, opts.msaa);
        eprintln!("MSAA: {msaa}x (supported: {msaa_counts:?})");
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.0.max(1),
            height: size.1.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        if let Some(s) = &surface {
            s.configure(&device, &config);
        }
        let blit_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blit offset"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let blit_entry = |binding: u32, ty: wgpu::BindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let down_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("glass down"),
            entries: &[
                blit_entry(
                    0,
                    wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                ),
                blit_entry(
                    1,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
            ],
        });
        let glass_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("title bar glass"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let blit_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blit"),
            entries: &[
                blit_entry(
                    2,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                blit_entry(3, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let cache = Cache::new(&device, format, config.width, config.height, msaa, &blit_layout, &blit_buf, &down_layout, &glass_sampler);
        let blit_shader = device
            .create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("blit"), source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()) });
        let blit_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("blit"),
            layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[&blit_layout],
                push_constant_ranges: &[],
            })),
            vertex: wgpu::VertexState {
                module: &blit_shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &blit_shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let down_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("glass down"),
            layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[&down_layout],
                push_constant_ranges: &[],
            })),
            vertex: wgpu::VertexState { module: &blit_shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &blit_shader,
                entry_point: Some("fs_down"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let mb = |b: usize| b as f64 / (1024.0 * 1024.0);
        eprintln!(
            "VRAM: symbols and icons {:.1} MB (fills and lines stream in per block), chart cache + MSAA {:.1} MB at {}x{}",
            mb(std::mem::size_of_val(&scene.symbols[..]) + std::mem::size_of_val(&scene.sprites[..])),
            mb(cache.bytes()),
            cache.width,
            cache.height,
        );

        // --- uniforms
        let globals_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("globals"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            }],
        });
        let globals_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals"),
            layout: &globals_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: globals_buf.as_entire_binding() }],
        });

        // --- glyph atlas
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let atlas_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("atlas"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let (atlas_bg, labels, glyph_buf) = build_text(&device, &queue, &atlas_layout, &sampler, &scene.labels, dpr)?;

        // --- sprite sheets (day + night)
        let sprite_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let sprite_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sprites"),
            entries: &[
                tex_entry(0),
                tex_entry(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sprite_bg = build_sprites(&device, &queue, &sprite_layout, &sprite_sampler, &sprite_src, dpr)?;

        // --- pipelines
        let pipes = Pipelines::new(&device, format, msaa, &globals_layout, &sprite_layout, &atlas_layout);

        // --- static geometry
        let geo = SceneBufs::new(&device, scene);
        Ok(Self {
            window,
            timings: [0.0; 3],
            surface,
            device,
            queue,
            config,
            cache,
            blit_pipe,
            blit_layout,
            blit_buf,
            glass: (0, 0.0),
            down_layout,
            down_pipe,
            glass_sampler,
            pipes,
            globals_layout,
            msaa,
            msaa_counts,
            adapter_name,
            globals_buf,
            globals_bg,
            atlas_bg,
            atlas_layout,
            sampler,
            rect_buf: geo.rect_buf,
            pat_fills: geo.pat_fills,
            pat_lines: geo.pat_lines,
            sprite_buf: geo.sprite_buf,
            sprite_vis_buf: geo.sprite_vis_buf,
            icons: text::IconPlacer::new(&scene.sprite_prio),
            sprite_bg,
            sprite_layout,
            sprite_sampler,
            sprite_src,
            fills: geo.fills,
            lines: geo.lines,
            sym_buf: geo.sym_buf,
            glyph_buf,
            glyph_count: 0,
            visible_glyphs: Vec::with_capacity(labels.glyphs.len()),
            labels,
            dpr,
        })
    }

    /// Uploads a block's fills and lines.
    pub fn upload_block(&mut self, g: &BlockGeo) -> GpuBlock {
        let d = &self.device;
        GpuBlock {
            fills: upload_chunked(d, "fill", &mut self.fills, &g.fills),
            pat_fills: upload_chunked(d, "pattern fills", &mut self.pat_fills, &g.pat_fills),
            pat_lines: upload_chunked(d, "pattern lines", &mut self.pat_lines, &g.pat_lines),
            lines: upload_chunked(d, "line", &mut self.lines, &g.lines),
            bytes: g.bytes(),
        }
    }

    /// Frees a block's buffers.
    pub fn free_block(&mut self, b: &GpuBlock) {
        free_ranges(&mut self.fills, &b.fills);
        free_ranges(&mut self.pat_fills, &b.pat_fills);
        free_ranges(&mut self.pat_lines, &b.pat_lines);
        free_ranges(&mut self.lines, &b.lines);
    }

    /// Replace the chart data (another dataset), keeping the device,
    /// pipelines and sprite sheets.
    pub fn set_scene(&mut self, scene: &Scene) -> anyhow::Result<()> {
        let geo = SceneBufs::new(&self.device, scene);
        let (bg, labels, buf) = build_text(&self.device, &self.queue, &self.atlas_layout, &self.sampler, &scene.labels, self.dpr)?;
        self.fills = geo.fills;
        self.lines = geo.lines;
        self.sym_buf = geo.sym_buf;
        self.rect_buf = geo.rect_buf;
        self.sprite_buf = geo.sprite_buf;
        self.sprite_vis_buf = geo.sprite_vis_buf;
        self.icons = text::IconPlacer::new(&scene.sprite_prio);
        self.pat_fills = geo.pat_fills;
        self.pat_lines = geo.pat_lines;
        self.atlas_bg = bg;
        self.labels = labels;
        self.glyph_buf = buf;
        self.glyph_count = 0;
        self.visible_glyphs.clear();
        Ok(())
    }

    /// Re-rasterise text for a new device pixel ratio (window moved to
    /// another display).
    pub fn set_dpr(&mut self, src: &[crate::scene::Label], dpr: f32) -> anyhow::Result<()> {
        if dpr == self.dpr {
            return Ok(());
        }
        self.dpr = dpr;
        let (bg, labels, buf) = build_text(&self.device, &self.queue, &self.atlas_layout, &self.sampler, src, dpr)?;
        self.atlas_bg = bg;
        self.labels = labels;
        self.glyph_buf = buf;
        self.glyph_count = 0;
        self.sprite_bg = build_sprites(&self.device, &self.queue, &self.sprite_layout, &self.sprite_sampler, &self.sprite_src, dpr)?;
        Ok(())
    }

    /// Use other sprite sheets (another portrayal). Same source: no-op.
    pub fn set_sprites(&mut self, src: &SpriteSource) -> anyhow::Result<()> {
        if self.sprite_src.same(src) {
            return Ok(());
        }
        self.sprite_bg = build_sprites(&self.device, &self.queue, &self.sprite_layout, &self.sprite_sampler, src, self.dpr)?;
        self.sprite_src = src.clone();
        Ok(())
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        self.config.width = w;
        self.config.height = h;
        if let Some(s) = &self.surface {
            s.configure(&self.device, &self.config);
        }
        self.cache = Cache::new(
            &self.device,
            self.config.format,
            w,
            h,
            self.msaa,
            &self.blit_layout,
            &self.blit_buf,
            &self.down_layout,
            &self.glass_sampler,
        );
    }

    /// Switch MSAA (rebuilds the pipelines and the cache). Returns the count
    /// actually used, the nearest one the GPU supports.
    pub fn set_msaa(&mut self, samples: u32) -> u32 {
        let n = nearest_count(&self.msaa_counts, samples);
        if n != self.msaa {
            self.msaa = n;
            self.pipes = Pipelines::new(&self.device, self.config.format, n, &self.globals_layout, &self.sprite_layout, &self.atlas_layout);
            self.cache =
                Cache::new(
                    &self.device,
                    self.config.format,
                    self.config.width,
                    self.config.height,
                    n,
                    &self.blit_layout,
                    &self.blit_buf,
                    &self.down_layout,
                    &self.glass_sampler,
                );
        }
        n
    }

    pub fn msaa(&self) -> u32 {
        self.msaa
    }

    /// Name and backend of the GPU in use.
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    pub fn size(&self) -> [f32; 2] {
        [self.config.width as f32, self.config.height as f32]
    }

    /// Size of the overscan cache the chart is drawn into, physical px.
    pub fn cache_size(&self) -> [f32; 2] {
        [self.cache.width as f32, self.cache.height as f32]
    }

    /// Re-run label placement for the current camera.
    pub fn update_labels(
        &mut self,
        project: impl Fn([f32; 2]) -> [f32; 2],
        logical_viewport: [f32; 2],
        zoom: f32,
        rot: f32,
        shown: impl Fn(u8, [f32; 2]) -> bool,
    ) {
        text::declutter(&self.labels, &mut self.visible_glyphs, project, logical_viewport, zoom, rot, shown);
        self.glyph_count = self.visible_glyphs.len() as u32;
        if !self.visible_glyphs.is_empty() {
            self.queue.write_buffer(&self.glyph_buf, 0, bytemuck::cast_slice(&self.visible_glyphs));
        }
    }

    /// Re-run the icon declutter for the sprites about to be drawn.
    pub fn update_icons(
        &mut self,
        scene: &Scene,
        ranges: &[std::ops::Range<u32>],
        project: impl Fn([f32; 2]) -> [f32; 2],
        logical_viewport: [f32; 2],
        zoom: f32,
    ) {
        if scene.sprites.is_empty() || self.icons.vis.len() != scene.sprites.len() {
            return;
        }
        self.icons.place(&scene.sprites, &scene.sprite_prio, ranges, project, logical_viewport, zoom);
        if crate::debug::debug().icons {
            let drawn: u32 = ranges.iter().map(|r| r.len() as u32).sum();
            let hidden = self.icons.vis.iter().filter(|&&v| v < 0.5).count();
            let mut by = [0usize; 4];
            for (i, v) in self.icons.vis.iter().enumerate() {
                if *v < 0.5 {
                    by[scene.sprite_prio[i].min(3) as usize] += 1;
                }
            }
            eprintln!("declutter: {drawn} icons in drawn blocks, {hidden} hidden (by priority {by:?})");
        }
        self.queue.write_buffer(&self.sprite_vis_buf, 0, bytemuck::cast_slice(&self.icons.vis));
    }

    /// Draws the chart into the cache when given one, then copies the cache
    /// to `view` shifted by `offset` physical px (positive: the view has
    /// moved right/down since the cache was drawn), then the overlay.
    fn encode(&self, view: &wgpu::TextureView, chart: Option<ChartFrame>, offset: [i32; 2], overlay: Overlay) -> wgpu::CommandEncoder {
        let mut enc = self.device.create_command_encoder(&Default::default());
        if let Some(c) = chart {
            self.encode_chart(&mut enc, c.globals, c.clear, c.plan);
        }
        let m = OVERSCAN as i32;
        let o = [offset[0] + m, offset[1] + m, self.glass.0 as i32, (self.glass.1.clamp(0.0, 1.0) * 1000.0) as i32];
        self.queue.write_buffer(&self.blit_buf, 0, bytemuck::cast_slice(&o));
        // The title bar's frosting: box the top of the chart first.
        if self.glass.1 > 0.0 && self.glass.0 > 0 {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("glass down"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.cache.glass_view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.down_pipe);
            pass.set_bind_group(0, &self.cache.down_bg, &[]);
            pass.set_viewport(0.0, 0.0, self.cache.glass_size[0] as f32, self.cache.glass_size[1] as f32, 0.0, 1.0);
            pass.draw(0..3, 0..1);
        }
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("blit"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.blit_pipe);
            pass.set_bind_group(0, &self.cache.blit_bg, &[]);
            pass.draw(0..3, 0..1);
        }
        overlay(&self.device, &self.queue, &mut enc, view);
        enc
    }

    fn encode_chart(&self, enc: &mut wgpu::CommandEncoder, globals: &Globals, clear: [f32; 4], plan: &FramePlan) {
        self.queue.write_buffer(&self.globals_buf, 0, bytemuck::bytes_of(globals));
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("chart"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: self.cache.msaa_view.as_ref().unwrap_or(&self.cache.view),
                    resolve_target: self.cache.msaa_view.as_ref().map(|_| &self.cache.view),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: 1.0 }),
                        // With MSAA only the resolved copy is kept.
                        store: if self.cache.msaa_view.is_some() { wgpu::StoreOp::Discard } else { wgpu::StoreOp::Store },
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.cache.stencil_view,
                    depth_ops: None,
                    stencil_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0), store: wgpu::StoreOp::Discard }),
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_bind_group(0, &self.globals_bg, &[]);

            let draw_ranges = |pass: &mut wgpu::RenderPass, chunks: &[Option<(wgpu::Buffer, wgpu::Buffer, u32)>], ranges: &[DrawRange]| {
                let mut bound = u32::MAX;
                for r in ranges {
                    if r.chunk != bound {
                        let Some(Some((vb, ib, _))) = chunks.get(r.chunk as usize) else { continue };
                        pass.set_vertex_buffer(0, vb.slice(..));
                        pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
                        bound = r.chunk;
                    }
                    pass.draw_indexed(r.indices.clone(), 0, 0..1);
                }
            };
            for lp in &plan.passes {
                pass.set_stencil_reference(0);
                pass.set_pipeline(&self.pipes.fill_pipe);
                draw_ranges(&mut pass, &self.fills, &lp.fills);
                if !lp.pat_fills.is_empty() {
                    pass.set_pipeline(&self.pipes.patfill_pipe);
                    pass.set_bind_group(1, &self.sprite_bg, &[]);
                    draw_ranges(&mut pass, &self.pat_fills, &lp.pat_fills);
                }
                pass.set_pipeline(&self.pipes.line_pipe);
                draw_ranges(&mut pass, &self.lines, &lp.lines);
                if !lp.pat_lines.is_empty() {
                    pass.set_pipeline(&self.pipes.patline_pipe);
                    pass.set_bind_group(1, &self.sprite_bg, &[]);
                    draw_ranges(&mut pass, &self.pat_lines, &lp.pat_lines);
                }
                pass.set_pipeline(&self.pipes.sym_pipe);
                pass.set_vertex_buffer(0, self.sym_buf.slice(..));
                for r in &lp.symbols {
                    pass.draw(0..6, r.clone());
                }
                pass.set_pipeline(&self.pipes.sprite_pipe);
                pass.set_bind_group(1, &self.sprite_bg, &[]);
                pass.set_vertex_buffer(0, self.sprite_buf.slice(..));
                pass.set_vertex_buffer(1, self.sprite_vis_buf.slice(..));
                for r in &lp.sprites {
                    pass.draw(0..6, r.clone());
                }
                if !lp.cover.is_empty() {
                    pass.set_stencil_reference(1);
                    pass.set_pipeline(&self.pipes.cover_pipe);
                    pass.set_vertex_buffer(0, self.rect_buf.slice(..));
                    for r in &lp.cover {
                        pass.draw(0..6, r.clone());
                    }
                }
            }

            if self.glyph_count > 0 {
                pass.set_pipeline(&self.pipes.text_pipe);
                pass.set_bind_group(1, &self.atlas_bg, &[]);
                pass.set_vertex_buffer(0, self.glyph_buf.slice(..));
                pass.draw(0..6, 0..self.glyph_count);
            }
        }
    }

    /// Shows a frame: see [`Self::encode`]. Returns false if nothing was
    /// drawn (surface lost), in which case `chart` did not reach the cache.
    pub fn render(&mut self, chart: Option<ChartFrame>, offset: [i32; 2], overlay: Overlay) -> anyhow::Result<bool> {
        let Some(surface) = &self.surface else { return Ok(false) };
        let t0 = std::time::Instant::now();
        let frame = match surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                surface.configure(&self.device, &self.config);
                return Ok(false);
            }
            Err(e) => anyhow::bail!(e),
        };
        let t1 = std::time::Instant::now();
        let view = frame.texture.create_view(&Default::default());
        let enc = self.encode(&view, chart, offset, overlay);
        let t2 = std::time::Instant::now();
        self.queue.submit([enc.finish()]);
        if let Some(w) = &self.window {
            w.pre_present_notify();
        }
        frame.present();
        let ms = |a: std::time::Instant, b: std::time::Instant| (b - a).as_secs_f64() * 1000.0;
        self.timings = [ms(t0, t1), ms(t1, t2), ms(t2, std::time::Instant::now())];
        Ok(true)
    }

    /// Render one frame offscreen and save it as PNG.
    pub fn screenshot(
        &mut self,
        chart: Option<ChartFrame>,
        offset: [i32; 2],
        path: &std::path::Path,
        overlay: Overlay,
    ) -> anyhow::Result<()> {
        let (w, h) = (self.config.width, self.config.height);
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shot"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let mut enc = self.encode(&view, chart, offset, overlay);
        let row = (w * 4).div_ceil(256) * 256;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: (row * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        enc.copy_texture_to_buffer(
            tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        self.device.poll(wgpu::Maintain::Wait);
        let data = buf.slice(..).get_mapped_range();
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            rgba.extend_from_slice(&data[(y * row) as usize..(y * row + w * 4) as usize]);
        }
        let file = std::io::BufWriter::new(std::fs::File::create(path)?);
        let mut enc = png::Encoder::new(file, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()?.write_image_data(&rgba)?;
        Ok(())
    }
}

fn build_text(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    src: &[crate::scene::Label],
    dpr: f32,
) -> anyhow::Result<(wgpu::BindGroup, Labels, wgpu::Buffer)> {
    let t0 = std::time::Instant::now();
    let atlas = Atlas::build(src, dpr)?;
    let labels = text::layout(src, &atlas);
    eprintln!(
        "text atlas {}x{} @{}x, {} labels / {} glyphs in {:.0} ms",
        atlas.width,
        atlas.height,
        dpr,
        labels.items.len(),
        labels.glyphs.len(),
        t0.elapsed().as_secs_f64() * 1000.0
    );
    let tex = device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some("atlas"),
            size: wgpu::Extent3d { width: atlas.width, height: atlas.height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rg8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        &atlas.pixels,
    );
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("atlas"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&tex.create_view(&Default::default())) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
        ],
    });
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("glyphs"),
        size: (labels.glyphs.len().max(1) * std::mem::size_of::<GpuGlyph>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    Ok((bg, labels, buf))
}

/// Where the sprite sheets come from.
#[derive(Clone)]
pub enum SpriteSource {
    None,
    /// A Mapbox GL sprite folder (`light/` and `night/`).
    Dir(std::path::PathBuf),
    /// Sheets rasterised from the S-101 catalogue's symbols.
    #[cfg(feature = "s101")]
    S101(std::sync::Arc<crate::s101::S101>),
}

impl SpriteSource {
    /// The sprite folder, for a Mapbox GL style.
    pub fn dir(&self) -> Option<std::path::PathBuf> {
        match self {
            SpriteSource::Dir(d) => Some(d.clone()),
            _ => None,
        }
    }
}

impl SpriteSource {
    /// Same sheets (same folder, or any S-101: there is one catalogue).
    pub fn same(&self, o: &SpriteSource) -> bool {
        match (self, o) {
            (SpriteSource::None, SpriteSource::None) => true,
            (SpriteSource::Dir(a), SpriteSource::Dir(b)) => a == b,
            #[cfg(feature = "s101")]
            (SpriteSource::S101(a), SpriteSource::S101(b)) => std::sync::Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// Upload the day and night sprite sheets for `dpr` (1x or 2x art). Without
/// a sprite source, binds empty textures.
fn build_sprites(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    src: &SpriteSource,
    dpr: f32,
) -> anyhow::Result<wgpu::BindGroup> {
    let upload = |img: sprites::SheetImage| {
        device
            .create_texture_with_data(
                queue,
                &wgpu::TextureDescriptor {
                    label: Some("sprite sheet"),
                    size: wgpu::Extent3d { width: img.width, height: img.height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &img.rgba,
            )
            .create_view(&Default::default())
    };
    let empty = || sprites::SheetImage { width: 1, height: 1, rgba: vec![0; 4] };
    let (day, night) = match src {
        SpriteSource::Dir(d) => (sprites::load_sheet(d, "light", dpr)?, sprites::load_sheet(d, "night", dpr)?),
        #[cfg(feature = "s101")]
        SpriteSource::S101(s) => (s.sheets.sheet("light", dpr), s.sheets.sheet("night", dpr)),
        SpriteSource::None => (empty(), empty()),
    };
    let (day, night) = (upload(day), upload(night));
    Ok(device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("sprites"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&day) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&night) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
        ],
    }))
}

/// The supported count closest to `want`, preferring fewer samples on ties.
fn nearest_count(counts: &[u32], want: u32) -> u32 {
    counts.iter().copied().min_by_key(|&n| ((n as i64 - want as i64).abs(), n)).unwrap_or(1)
}
