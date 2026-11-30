//! Draws a few lines of text (Latin, accents, CJK, emoji, monospace) offscreen and writes a PNG:
//! `cargo run -p taco-render --example text_png -- out.png [scale]`.

use taco_render::{Color, Renderer, Scene, TextStyle, TextSystem};

fn main() {
    let mut args = std::env::args().skip(1);
    let out = args.next().unwrap_or_else(|| "text.png".into());
    let scale: f32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let mut text = TextSystem::new();
    let mut scene = Scene::new();
    let lines = [
        (TextStyle::sans(20.0), "Explorer, Zażółć gęślą jaźń, fi ffl"),
        (TextStyle::sans(20.0).weight(600), "Semibold: fn main() -> Result<()>"),
        (TextStyle::mono(16.0), "fn main() { println!(\"hello\"); } // mono"),
        (
            TextStyle::sans(20.0),
            "Emoji \u{1F600} \u{1F680} \u{2764}\u{FE0F} \u{1F44D}\u{1F3FD} and CJK \u{4E2D}\u{6587} \u{65E5}\u{672C}\u{8A9E}",
        ),
    ];
    for (i, (style, s)) in lines.iter().enumerate() {
        let shaped = text.shape(s, style, None);
        eprintln!(
            "{s:?}: {} glyphs, {} font(s), {:.0} x {:.0}",
            shaped.glyph_count(),
            shaped.font_ids().len(),
            shaped.width,
            shaped.height
        );
        scene.text(&shaped, (12.0, 10.0 + i as f32 * 36.0), Color::hex(0xf1f9f7));
    }
    let size = ((640.0 * scale) as u32, (170.0 * scale) as u32);
    let mut renderer = Renderer::headless().expect("a GPU adapter");
    eprintln!("backend: {}", renderer.backend);
    let img = renderer.render_to_image(&scene, size, scale, Color::hex(0x0f2d28)).expect("render");
    let file = std::fs::File::create(&out).expect("create the file");
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().expect("header").write_image_data(&img.pixels).expect("pixels");
    eprintln!("wrote {out}");
}
