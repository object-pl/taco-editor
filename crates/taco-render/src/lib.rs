//! Rendering for Taco: a scene of primitives grouped into batches, a glyph atlas, text shaped
//! with parley and one wgpu backend for every platform.
//!
//! - [`Scene`] is plain data in logical pixels: quads, borders, images and glyph runs, with clip
//!   rectangles and layers. It needs no GPU, so widget tests can inspect it.
//! - [`TextSystem`] shapes and lays out text (parley, with system font fallback including
//!   emoji) and measures it for layout.
//! - [`Frame`] turns a scene into vertex buffers and draw batches, rasterizing glyphs into the
//!   [`GlyphAtlas`] on first use (swash).
//! - [`Renderer`] draws a frame through wgpu: DirectX 12 or Vulkan on Windows, Vulkan with a
//!   GLES fallback on Android, WebGL2 in the browser. [`Renderer::render_to_image`] draws
//!   without a window, which the gallery uses for screenshots in tests.
//!
//! Pattern: Bridge between `taco-ui` widgets and the GPU. Flyweight: one atlas bitmap per glyph
//! and size.

mod atlas;
mod color;
mod frame;
mod geometry;
mod gpu;
mod image;
mod scene;
mod text;

pub use atlas::{AtlasFull, GlyphAtlas, GlyphKey, Slot};
pub use color::Color;
pub use frame::{Batch, BatchKind, Frame, RoundedVertex};
pub use geometry::Rect;
pub use gpu::{RenderError, Renderer, RgbaImage, WindowSurface};
pub use image::{Image, ImageError};
pub use scene::{Primitive, Scene};
pub use text::{Family, ShapedGlyph, ShapedRun, ShapedText, TextStyle, TextSystem};
