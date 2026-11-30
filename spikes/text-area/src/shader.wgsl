struct Screen {
    size: vec2<f32>,
}

@group(0) @binding(0) var<uniform> screen: Screen;
@group(0) @binding(1) var atlas: texture_2d<f32>;

struct VertexIn {
    @location(0) position: vec2<f32>,
    @location(1) texel: vec2<f32>,
    @location(2) color: vec4<f32>,
}

struct VertexOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) texel: vec2<f32>,
    @location(1) color: vec4<f32>,
}

@vertex
fn vs_main(in: VertexIn) -> VertexOut {
    var out: VertexOut;
    let ndc = vec2<f32>(in.position.x / screen.size.x * 2.0 - 1.0, 1.0 - in.position.y / screen.size.y * 2.0);
    out.clip = vec4<f32>(ndc, 0.0, 1.0);
    out.texel = in.texel;
    out.color = in.color;
    return out;
}

// Rectangles sample the one white texel at (0, 0); glyphs sample their coverage. Texels are
// read by integer coordinates, so glyphs stay pixel exact.
@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let coverage = textureLoad(atlas, vec2<i32>(floor(in.texel)), 0).r;
    return vec4<f32>(in.color.rgb, in.color.a * coverage);
}
