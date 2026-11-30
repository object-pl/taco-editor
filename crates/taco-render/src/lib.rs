//! Rendering backends on wgpu: DirectX 12 and Vulkan on desktop, Vulkan with a GLES fallback
//! on Android, WebGL2 in the browser, WebGPU optionally (spec 2).
//!
//! Pattern: Bridge between `taco-ui` widgets and the backends. Rustaco paints through its own
//! `Painter` trait, and Taco needs that trait to be public (see the README).
//!
//! Nothing is implemented yet. `spikes/text-area` holds a working wgpu glyph and rectangle
//! pipeline that will move here.
