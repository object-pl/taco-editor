//! wgpu rendering of rectangles and glyphs: one pipeline, one vertex buffer rebuilt every frame,
//! one R8 atlas texture holding a white texel (for rectangles) and the glyphs seen so far.

use std::collections::HashMap;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use winit::window::Window;

use crate::font::Font;

const ATLAS_SIZE: u32 = 2048;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    position: [f32; 2],
    texel: [f32; 2],
    color: [f32; 4],
}

#[derive(Clone, Copy)]
struct Slot {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    left: i32,
    top: i32,
}

/// Shelf-packed glyph atlas (Flyweight: one bitmap per char and size).
struct Atlas {
    slots: HashMap<char, Slot>,
    cursor_x: u32,
    cursor_y: u32,
    row_height: u32,
}

impl Atlas {
    fn new() -> Self {
        // Texel (0, 0) holds the white texel, so the first shelf starts after it.
        Self { slots: HashMap::new(), cursor_x: 2, cursor_y: 0, row_height: 2 }
    }
}

pub struct Renderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    screen: wgpu::Buffer,
    texture: wgpu::Texture,
    vertex_buffer: wgpu::Buffer,
    vertex_capacity: u64,
    atlas: Atlas,
    vertices: Vec<Vertex>,
    /// The adapter in use, for the window title and the log.
    pub backend: String,
}

/// 0xRRGGBBAA to floats.
fn rgba(c: u32) -> [f32; 4] {
    let channel = |shift: u32| ((c >> shift) & 0xff) as f32 / 255.0;
    [channel(24), channel(16), channel(8), channel(0)]
}

impl Renderer {
    pub fn new(window: Arc<Window>) -> Result<Self, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance.create_surface(window.clone()).map_err(|e| e.to_string())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;
        let info = adapter.get_info();
        let backend = format!("{:?} on {}", info.backend, info.name);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .map_err(|e| e.to_string())?;

        let size = window.inner_size();
        let caps = surface.get_capabilities(&adapter);
        // Colours come from the theme as sRGB values and are blended as they are, like the
        // software renderer does, so take a format without the sRGB conversion.
        let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0]);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &config);

        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("atlas"),
            size: wgpu::Extent3d { width: ATLAS_SIZE, height: ATLAS_SIZE, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let screen = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("screen"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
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
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: screen.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
            ],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let attributes = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32x4];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("text"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Vertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &attributes,
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let vertex_capacity = 64 * 1024;
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vertices"),
            size: vertex_capacity,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let renderer = Self {
            surface,
            device,
            queue,
            config,
            pipeline,
            bind_group,
            screen,
            texture,
            vertex_buffer,
            vertex_capacity,
            atlas: Atlas::new(),
            vertices: Vec::new(),
            backend,
        };
        renderer.write_texels(0, 0, 1, 1, &[255]);
        Ok(renderer)
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
    }

    /// Forgets all glyphs, after the font size changed.
    pub fn reset_glyphs(&mut self) {
        self.atlas = Atlas::new();
    }

    fn write_texels(&self, x: u32, y: u32, width: u32, height: u32, data: &[u8]) {
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(width), rows_per_image: Some(height) },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
    }

    fn slot(&mut self, font: &Font, c: char) -> Option<Slot> {
        if let Some(slot) = self.atlas.slots.get(&c) {
            return Some(*slot);
        }
        let raster = font.rasterize(c);
        let (w, h) = (raster.width as u32, raster.height as u32);
        if self.atlas.cursor_x + w + 1 > ATLAS_SIZE {
            self.atlas.cursor_x = 2;
            self.atlas.cursor_y += self.atlas.row_height + 1;
            self.atlas.row_height = 0;
        }
        if self.atlas.cursor_y + h > ATLAS_SIZE {
            log::warn!("glyph atlas is full, {c:?} is not drawn");
            return None;
        }
        let slot = Slot {
            x: self.atlas.cursor_x,
            y: self.atlas.cursor_y,
            width: w,
            height: h,
            left: raster.left,
            top: raster.top,
        };
        if w > 0 && h > 0 {
            self.write_texels(slot.x, slot.y, w, h, &raster.coverage);
        }
        self.atlas.cursor_x += w + 1;
        self.atlas.row_height = self.atlas.row_height.max(h);
        self.atlas.slots.insert(c, slot);
        Some(slot)
    }

    fn quad(&mut self, x: f32, y: f32, w: f32, h: f32, uv: (f32, f32, f32, f32), color: [f32; 4]) {
        let (u0, v0, u1, v1) = uv;
        let v = |px: f32, py: f32, u: f32, vv: f32| Vertex { position: [px, py], texel: [u, vv], color };
        let (a, b, c, d) = (v(x, y, u0, v0), v(x + w, y, u1, v0), v(x + w, y + h, u1, v1), v(x, y + h, u0, v1));
        self.vertices.extend([a, b, c, a, c, d]);
    }

    /// A filled rectangle in physical pixels, colour as 0xRRGGBBAA.
    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        // Every corner reads the white texel at (0, 0).
        self.quad(x, y, w, h, (0.5, 0.5, 0.5, 0.5), rgba(color));
    }

    /// A glyph with its pen at (`x`, `baseline`) in physical pixels.
    pub fn glyph(&mut self, font: &Font, c: char, x: f32, baseline: f32, color: u32) {
        let Some(slot) = self.slot(font, c) else { return };
        if slot.width == 0 || slot.height == 0 {
            return;
        }
        let px = x.round() + slot.left as f32;
        let py = baseline - slot.top as f32;
        // A quad of w pixels samples texel centres u0 + 0.5 .. u0 + w - 0.5, which the shader
        // floors to the glyph's own texels.
        let (u0, v0) = (slot.x as f32, slot.y as f32);
        let uv = (u0, v0, u0 + slot.width as f32, v0 + slot.height as f32);
        self.quad(px, py, slot.width as f32, slot.height as f32, uv, rgba(color));
    }

    /// Draws everything queued since the last call over `clear` and presents it.
    pub fn present(&mut self, clear: u32) {
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                self.vertices.clear();
                return;
            }
            _ => {
                self.vertices.clear();
                return;
            }
        };
        let bytes: &[u8] = bytemuck::cast_slice(&self.vertices);
        if bytes.len() as u64 > self.vertex_capacity {
            self.vertex_capacity = (bytes.len() as u64).next_power_of_two();
            self.vertex_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vertices"),
                size: self.vertex_capacity,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !bytes.is_empty() {
            self.queue.write_buffer(&self.vertex_buffer, 0, bytes);
        }
        let size = [self.config.width as f32, self.config.height as f32, 0.0, 0.0];
        self.queue.write_buffer(&self.screen, 0, bytemuck::cast_slice(&size));

        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let c = rgba(clear);
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: c[0] as f64,
                            g: c[1] as f64,
                            b: c[2] as f64,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if !self.vertices.is_empty() {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.set_vertex_buffer(0, self.vertex_buffer.slice(..bytes.len() as u64));
                pass.draw(0..self.vertices.len() as u32, 0..1);
            }
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(frame);
        self.vertices.clear();
    }
}
