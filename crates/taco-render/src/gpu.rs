//! The wgpu backend: three pipelines (quads, glyphs, rounded shapes), one atlas texture, one vertex
//! buffer per kind rebuilt every frame, one render pass with a scissor rectangle per batch.
//!
//! wgpu picks the API: DirectX 12 or Vulkan on Windows, Vulkan then GLES on Android, WebGL2
//! in the browser. Nothing here is specific to one of them.

use std::collections::HashMap;

use bytemuck::Pod;

use crate::atlas::{GlyphAtlas, Upload};
use crate::frame::{BatchKind, Frame, GlyphVertex, QuadVertex, RoundedVertex};
use crate::{Color, Scene};

#[derive(Debug, Clone)]
pub struct RenderError(pub String);

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "render: {}", self.0)
    }
}

impl std::error::Error for RenderError {}

fn err(e: impl std::fmt::Display) -> RenderError {
    RenderError(e.to_string())
}

/// A picture read back from the GPU: straight RGBA, 4 bytes per pixel, rows top to bottom.
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [self.pixels[i], self.pixels[i + 1], self.pixels[i + 2], self.pixels[i + 3]]
    }
}

/// A window's drawing surface.
pub struct WindowSurface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
}

impl WindowSurface {
    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }
}

struct Pipelines {
    quads: wgpu::RenderPipeline,
    glyphs: wgpu::RenderPipeline,
    rounded: wgpu::RenderPipeline,
}

/// A vertex buffer that grows when a frame needs more.
struct Growing {
    buffer: wgpu::Buffer,
    capacity: u64,
}

impl Growing {
    fn new(device: &wgpu::Device, label: &str) -> Growing {
        let capacity = 64 * 1024;
        Growing { buffer: Self::create(device, label, capacity), capacity }
    }

    fn create(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn write<T: Pod>(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, label: &str, data: &[T]) {
        let bytes: &[u8] = bytemuck::cast_slice(data);
        if bytes.is_empty() {
            return;
        }
        if bytes.len() as u64 > self.capacity {
            self.capacity = (bytes.len() as u64).next_power_of_two();
            self.buffer = Self::create(device, label, self.capacity);
        }
        queue.write_buffer(&self.buffer, 0, bytes);
    }
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// The adapter in use, for logs (it is not put into the window title).
    pub backend: String,
    pub atlas: GlyphAtlas,
    atlas_texture: wgpu::Texture,
    layout: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    screen: wgpu::Buffer,
    shader: wgpu::ShaderModule,
    pipelines: HashMap<wgpu::TextureFormat, Pipelines>,
    quad_buffer: Growing,
    glyph_buffer: Growing,
    rounded_buffer: Growing,
}

impl Renderer {
    /// A renderer and the surface of a window (anything winit's `Window` in an `Arc` converts
    /// from), `size` in physical pixels. The surface is created first so the adapter is one that
    /// can draw to it, which Android needs.
    pub fn for_window(
        target: impl Into<wgpu::SurfaceTarget<'static>>,
        size: (u32, u32),
    ) -> Result<(Renderer, WindowSurface), RenderError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance.create_surface(target).map_err(err)?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .map_err(err)?;
        let renderer = Self::with_adapter(&adapter)?;
        let config = renderer.configure_surface(&surface, &adapter, size);
        Ok((renderer, WindowSurface { surface, config }))
    }

    /// Like [`for_window`](Self::for_window) for a `<canvas>`. The browser cannot block, so the
    /// adapter and the device are awaited. WebGPU is used where the browser has it, WebGL2
    /// otherwise, so the device asks for the limits of WebGL2 only.
    #[cfg(target_arch = "wasm32")]
    pub async fn for_canvas(
        canvas: wgpu::web_sys::HtmlCanvasElement,
        size: (u32, u32),
    ) -> Result<(Renderer, WindowSurface), RenderError> {
        // wgpu picks WebGPU when the browser has `navigator.gpu`, and then WebGL2 is not tried. A
        // browser that has the object and no adapter (a headless Chrome, a machine without a driver)
        // would end here with nothing, so ask first and go to WebGL2 with an instance of its own. The
        // canvas is not touched before that: it keeps one kind of context for good.
        let mut instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        if instance.request_adapter(&wgpu::RequestAdapterOptions::default()).await.is_err() {
            let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
            descriptor.backends = wgpu::Backends::GL;
            instance = wgpu::Instance::new(descriptor);
        }
        let surface = instance.create_surface(wgpu::SurfaceTarget::Canvas(canvas)).map_err(err)?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions { compatible_surface: Some(&surface), ..Default::default() })
            .await
            .map_err(err)?;
        let descriptor = wgpu::DeviceDescriptor {
            required_limits: wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
            ..Default::default()
        };
        let (device, queue) = adapter.request_device(&descriptor).await.map_err(err)?;
        let renderer = Self::with_device(&adapter, device, queue);
        let config = renderer.configure_surface(&surface, &adapter, size);
        Ok((renderer, WindowSurface { surface, config }))
    }

    fn configure_surface(
        &self,
        surface: &wgpu::Surface<'static>,
        adapter: &wgpu::Adapter,
        size: (u32, u32),
    ) -> wgpu::SurfaceConfiguration {
        let caps = surface.get_capabilities(adapter);
        // Colours come from the theme as sRGB values and are blended as they are, so take a
        // format without the sRGB conversion.
        let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0]);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.0.max(1),
            height: size.1.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&self.device, &config);
        config
    }

    /// A renderer with no window, for [`Renderer::render_to_image`].
    pub fn headless() -> Result<Renderer, RenderError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).map_err(err)?;
        Self::with_adapter(&adapter)
    }

    fn with_adapter(adapter: &wgpu::Adapter) -> Result<Renderer, RenderError> {
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).map_err(err)?;
        Ok(Self::with_device(adapter, device, queue))
    }

    fn with_device(adapter: &wgpu::Adapter, device: wgpu::Device, queue: wgpu::Queue) -> Renderer {
        let info = adapter.get_info();
        let backend = format!("{:?} on {}", info.backend, info.name);
        let atlas = GlyphAtlas::default();
        let atlas_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph atlas"),
            size: wgpu::Extent3d { width: atlas.size(), height: atlas.size(), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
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
        let view = atlas_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: screen.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
            ],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("taco-render"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let quad_buffer = Growing::new(&device, "quads");
        let glyph_buffer = Growing::new(&device, "glyphs");
        let rounded_buffer = Growing::new(&device, "rounded");
        Renderer {
            device,
            queue,
            backend,
            atlas,
            atlas_texture,
            layout,
            bind_group,
            screen,
            shader,
            pipelines: HashMap::new(),
            quad_buffer,
            glyph_buffer,
            rounded_buffer,
        }
    }

    fn pipelines(&mut self, format: wgpu::TextureFormat) -> &Pipelines {
        let device = &self.device;
        let layout = &self.layout;
        let shader = &self.shader;
        self.pipelines.entry(format).or_insert_with(|| {
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            });
            let make = |label: &str,
                        vs: &str,
                        fs: &str,
                        stride: u64,
                        attributes: &[wgpu::VertexAttribute]|
             -> wgpu::RenderPipeline {
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(label),
                    layout: Some(&pipeline_layout),
                    vertex: wgpu::VertexState {
                        module: shader,
                        entry_point: Some(vs),
                        compilation_options: Default::default(),
                        buffers: &[Some(wgpu::VertexBufferLayout {
                            array_stride: stride,
                            step_mode: wgpu::VertexStepMode::Vertex,
                            attributes,
                        })],
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: shader,
                        entry_point: Some(fs),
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
                })
            };
            let quad_attributes = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4];
            let glyph_attributes =
                wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32x4, 3 => Float32];
            let rounded_attributes = wgpu::vertex_attr_array![
                0 => Float32x2, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x2
            ];
            Pipelines {
                quads: make("quads", "vs_quad", "fs_quad", size_of::<QuadVertex>() as u64, &quad_attributes),
                glyphs: make("glyphs", "vs_glyph", "fs_glyph", size_of::<GlyphVertex>() as u64, &glyph_attributes),
                rounded: make(
                    "rounded",
                    "vs_rounded",
                    "fs_rounded",
                    size_of::<RoundedVertex>() as u64,
                    &rounded_attributes,
                ),
            }
        });
        &self.pipelines[&format]
    }

    fn upload_atlas(&self, uploads: Vec<Upload>) {
        for u in uploads {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.atlas_texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: u.x, y: u.y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &u.rgba,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(u.w * 4), rows_per_image: Some(u.h) },
                wgpu::Extent3d { width: u.w, height: u.h, depth_or_array_layers: 1 },
            );
        }
    }

    /// Builds and draws one scene into `view` (of `size` physical pixels and `format`),
    /// submitting the work. The scene is in logical pixels, `scale` physical per logical.
    #[allow(clippy::too_many_arguments, reason = "an internal helper shared by the window and offscreen paths")]
    fn draw(
        &mut self,
        scene: &Scene,
        scale: f32,
        clear: Color,
        view: &wgpu::TextureView,
        size: (u32, u32),
        format: wgpu::TextureFormat,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<(), RenderError> {
        let frame = match Frame::build(scene, &mut self.atlas, scale, size) {
            Ok(f) => f,
            Err(_) => {
                // The atlas is full: start it over and rasterize what this frame needs.
                self.atlas.reset();
                Frame::build(scene, &mut self.atlas, scale, size)
                    .map_err(|_| RenderError("one frame needs more glyphs than the atlas holds".into()))?
            }
        };
        let uploads = self.atlas.take_uploads();
        self.upload_atlas(uploads);
        self.quad_buffer.write(&self.device, &self.queue, "quads", &frame.quads);
        self.glyph_buffer.write(&self.device, &self.queue, "glyphs", &frame.glyphs);
        self.rounded_buffer.write(&self.device, &self.queue, "rounded", &frame.rounded);
        self.queue.write_buffer(&self.screen, 0, bytemuck::cast_slice(&[size.0 as f32, size.1 as f32, 0.0, 0.0]));
        self.pipelines(format);
        let pipelines = &self.pipelines[&format];

        let c = clear.to_f32();
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("taco"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r: c[0] as f64, g: c[1] as f64, b: c[2] as f64, a: 1.0 }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &self.bind_group, &[]);
        for batch in &frame.batches {
            let [x, y, w, h] = batch.clip.unwrap_or([0, 0, size.0, size.1]);
            pass.set_scissor_rect(x, y, w, h);
            match batch.kind {
                BatchKind::Quads => {
                    pass.set_pipeline(&pipelines.quads);
                    pass.set_vertex_buffer(0, self.quad_buffer.buffer.slice(..));
                }
                BatchKind::Glyphs => {
                    pass.set_pipeline(&pipelines.glyphs);
                    pass.set_vertex_buffer(0, self.glyph_buffer.buffer.slice(..));
                }
                BatchKind::Rounded => {
                    pass.set_pipeline(&pipelines.rounded);
                    pass.set_vertex_buffer(0, self.rounded_buffer.buffer.slice(..));
                }
            }
            pass.draw(batch.vertices.clone(), 0..1);
        }
        Ok(())
    }

    pub fn resize(&mut self, surface: &mut WindowSurface, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        surface.config.width = width;
        surface.config.height = height;
        surface.surface.configure(&self.device, &surface.config);
    }

    /// Draws `scene` to the window and presents it. Returns false when the surface was not ready
    /// (it is reconfigured, so the next frame works).
    pub fn render(
        &mut self,
        surface: &mut WindowSurface,
        scene: &Scene,
        scale: f32,
        clear: Color,
    ) -> Result<bool, RenderError> {
        let frame = match surface.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                surface.surface.configure(&self.device, &surface.config);
                return Ok(false);
            }
            _ => return Ok(false),
        };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        self.draw(scene, scale, clear, &view, surface.size(), surface.config.format, &mut encoder)?;
        self.queue.submit([encoder.finish()]);
        self.queue.present(frame);
        Ok(true)
    }

    /// Draws `scene` into an offscreen texture of `size` physical pixels and reads it back.
    pub fn render_to_image(
        &mut self,
        scene: &Scene,
        size: (u32, u32),
        scale: f32,
        clear: Color,
    ) -> Result<RgbaImage, RenderError> {
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen"),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        self.draw(scene, scale, clear, &view, size, format, &mut encoder)?;
        let padded = (size.0 * 4).div_ceil(256) * 256;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: padded as u64 * size.1 as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(size.1),
                },
            },
            wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        );
        self.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.device.poll(wgpu::PollType::wait_indefinitely()).map_err(err)?;
        rx.recv().map_err(err)?.map_err(err)?;
        let data = buffer.slice(..).get_mapped_range().map_err(err)?;
        let mut pixels = Vec::with_capacity((size.0 * size.1 * 4) as usize);
        for row in 0..size.1 {
            let start = (row * padded) as usize;
            pixels.extend_from_slice(&data[start..start + (size.0 * 4) as usize]);
        }
        drop(data);
        buffer.unmap();
        Ok(RgbaImage { width: size.0, height: size.1, pixels })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Rect, TextStyle, TextSystem};

    fn renderer() -> Option<Renderer> {
        match Renderer::headless() {
            Ok(r) => Some(r),
            Err(e) => {
                eprintln!("no GPU adapter here, skipping: {e}");
                None
            }
        }
    }

    #[test]
    fn draws_quads_clips_and_layers_to_an_image() {
        let Some(mut r) = renderer() else { return };
        let mut s = Scene::new();
        s.quad(Rect::new(0.0, 0.0, 40.0, 40.0), Color::hex(0xff0000));
        s.push_clip(Rect::new(0.0, 0.0, 20.0, 40.0));
        s.quad(Rect::new(0.0, 0.0, 40.0, 40.0), Color::hex(0x00ff00));
        s.pop_clip();
        s.push_layer();
        s.quad(Rect::new(10.0, 10.0, 10.0, 10.0), Color::hex(0x0000ff));
        s.pop_layer();
        // Added after the layer, still painted under it.
        s.quad(Rect::new(30.0, 30.0, 5.0, 5.0), Color::hex(0xffffff));
        let img = r.render_to_image(&s, (40, 40), 1.0, Color::hex(0x000000)).unwrap();
        assert_eq!(img.pixel(5, 5), [0, 255, 0, 255]);
        assert_eq!(img.pixel(25, 5), [255, 0, 0, 255]);
        assert_eq!(img.pixel(15, 15), [0, 0, 255, 255]);
        assert_eq!(img.pixel(32, 32), [255, 255, 255, 255]);
    }

    #[test]
    fn draws_rounded_shapes_with_bare_corners_and_a_frame_that_follows_the_curve() {
        let Some(mut r) = renderer() else { return };
        let mut s = Scene::new();
        s.rounded_quad(Rect::new(0.0, 0.0, 40.0, 40.0), Color::hex(0xffffff), [8.0, 8.0, 0.0, 0.0]);
        s.rounded_border(Rect::new(0.0, 0.0, 40.0, 40.0), Color::hex(0xff0000), 1.0, [8.0, 8.0, 0.0, 0.0]);
        let img = r.render_to_image(&s, (40, 40), 1.0, Color::hex(0x000000)).unwrap();
        assert_eq!(img.pixel(0, 0), [0, 0, 0, 255], "the rounded corner is bare");
        assert_eq!(img.pixel(39, 0), [0, 0, 0, 255]);
        assert_eq!(img.pixel(20, 20), [255, 255, 255, 255]);
        assert_eq!(img.pixel(20, 0), [255, 0, 0, 255], "the frame is on the straight edge");
        assert_eq!(img.pixel(0, 39), [255, 0, 0, 255], "and the square corner is painted to its end");
        assert_eq!(img.pixel(20, 1), [255, 255, 255, 255], "one pixel thick");
        // The mask paints the page colour over a square corner of other content.
        let mut s = Scene::new();
        s.quad(Rect::new(0.0, 0.0, 40.0, 40.0), Color::hex(0xffffff));
        s.corner_mask(Rect::new(0.0, 0.0, 40.0, 40.0), Color::hex(0x00ff00), [0.0, 0.0, 8.0, 0.0]);
        let img = r.render_to_image(&s, (40, 40), 1.0, Color::hex(0x000000)).unwrap();
        assert_eq!(img.pixel(39, 39), [0, 255, 0, 255]);
        assert_eq!(img.pixel(0, 0), [255, 255, 255, 255]);
        assert_eq!(img.pixel(30, 30), [255, 255, 255, 255]);
    }

    #[test]
    fn draws_text_with_the_colour_of_the_run() {
        let Some(mut r) = renderer() else { return };
        let mut t = TextSystem::new();
        let text = t.shape("HHHH", &TextStyle::sans(24.0).weight(700), None);
        let mut s = Scene::new();
        s.text(&text, (4.0, 4.0), Color::hex(0xfc9a22));
        let img = r.render_to_image(&s, (120, 48), 1.0, Color::hex(0x0c211d)).unwrap();
        let orange = img.pixels.as_chunks::<4>().0.iter().filter(|p| p[0] > 200 && p[1] > 120 && p[2] < 80).count();
        assert!(orange > 50, "only {orange} orange pixels");
    }

    #[test]
    fn a_tiny_atlas_resets_and_still_draws() {
        let Some(mut r) = renderer() else { return };
        r.atlas = GlyphAtlas::new(64);
        let mut t = TextSystem::new();
        let text = t.shape("Hello", &TextStyle::sans(16.0), None);
        let mut s = Scene::new();
        s.text(&text, (0.0, 0.0), Color::hex(0xffffff));
        assert!(r.render_to_image(&s, (100, 30), 1.0, Color::hex(0)).is_ok());
    }
}
