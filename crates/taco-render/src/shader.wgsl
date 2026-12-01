// 16 bytes: WebGL2 binds uniform blocks only in multiples of that (the buffer is 16 bytes already).
struct Screen {
    size: vec2<f32>,
    unused: vec2<f32>,
}

@group(0) @binding(0) var<uniform> screen: Screen;
@group(0) @binding(1) var atlas: texture_2d<f32>;

fn to_clip(position: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(position.x / screen.size.x * 2.0 - 1.0, 1.0 - position.y / screen.size.y * 2.0, 0.0, 1.0);
}

// Quads: flat colour.

struct QuadIn {
    @location(0) position: vec2<f32>,
    @location(1) color: vec4<f32>,
}

struct QuadOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
}

@vertex
fn vs_quad(in: QuadIn) -> QuadOut {
    var out: QuadOut;
    out.clip = to_clip(in.position);
    out.color = in.color;
    return out;
}

@fragment
fn fs_quad(in: QuadOut) -> @location(0) vec4<f32> {
    return in.color;
}

// Glyphs: texels are read by integer coordinates, so glyphs stay pixel exact. A monochrome
// glyph is white with its coverage in alpha and takes the text colour; a colour glyph keeps its
// own colour and takes only the alpha of the text colour.

struct GlyphIn {
    @location(0) position: vec2<f32>,
    @location(1) texel: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) kind: f32,
}

struct GlyphOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) texel: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) @interpolate(flat) kind: f32,
}

@vertex
fn vs_glyph(in: GlyphIn) -> GlyphOut {
    var out: GlyphOut;
    out.clip = to_clip(in.position);
    out.texel = in.texel;
    out.color = in.color;
    out.kind = in.kind;
    return out;
}

@fragment
fn fs_glyph(in: GlyphOut) -> @location(0) vec4<f32> {
    let t = textureLoad(atlas, vec2<i32>(floor(in.texel)), 0);
    if (in.kind > 0.5) {
        return vec4<f32>(t.rgb, t.a * in.color.a);
    }
    return vec4<f32>(in.color.rgb, in.color.a * t.a);
}
