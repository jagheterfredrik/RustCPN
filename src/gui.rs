//! The egui context, its winit glue and its wgpu painter.

/// egui context, its winit glue (absent when headless) and its wgpu painter.
pub struct Gui {
    pub ctx: egui::Context,
    pub winit: Option<egui_winit::State>,
    renderer: egui_wgpu::Renderer,
    jobs: Vec<egui::ClippedPrimitive>,
    textures: egui::TexturesDelta,
    ppp: f32,
}

impl Gui {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, window: Option<&winit::window::Window>) -> Gui {
        let ctx = egui::Context::default();
        let winit =
            window.map(|w| egui_winit::State::new(ctx.clone(), egui::ViewportId::ROOT, w, Some(w.scale_factor() as f32), None, None));
        Gui {
            ctx,
            winit,
            renderer: egui_wgpu::Renderer::new(device, format, None, 1, false),
            jobs: Vec::new(),
            textures: Default::default(),
            ppp: 1.0,
        }
    }

    /// Keeps the output of `ctx.run` for painting; returns how soon egui
    /// wants another frame.
    pub fn finish(&mut self, out: egui::FullOutput, window: Option<&winit::window::Window>) -> std::time::Duration {
        if let (Some(st), Some(w)) = (self.winit.as_mut(), window) {
            st.handle_platform_output(w, out.platform_output);
        }
        self.ppp = out.pixels_per_point;
        self.jobs = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        self.textures.append(out.textures_delta);
        out.viewport_output.get(&egui::ViewportId::ROOT).map(|v| v.repaint_delay).unwrap_or(std::time::Duration::MAX)
    }

    pub fn paint(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        size: [u32; 2],
    ) {
        for (id, delta) in &self.textures.set {
            self.renderer.update_texture(device, queue, *id, delta);
        }
        let sd = egui_wgpu::ScreenDescriptor { size_in_pixels: size, pixels_per_point: self.ppp };
        let extra = self.renderer.update_buffers(device, queue, enc, &self.jobs, &sd);
        debug_assert!(extra.is_empty());
        {
            let mut pass = enc
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("egui"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                })
                .forget_lifetime();
            self.renderer.render(&mut pass, &self.jobs, &sd);
        }
        for id in std::mem::take(&mut self.textures).free {
            self.renderer.free_texture(&id);
        }
    }
}
