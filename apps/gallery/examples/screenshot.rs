//! Renders the gallery offscreen to a PNG:
//! `cargo run -p taco-gallery --example screenshot -- out.png [width height scale] [hc] [menu] [type=text]`

use taco_render::Renderer;
use taco_ui::{Button, Keystroke, Modifiers, TextInput};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = args.first().cloned().unwrap_or_else(|| "gallery.png".into());
    let num = |i: usize, d: f32| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(d);
    let (w, h, scale) = (num(1, 1280.0), num(2, 800.0), num(3, 1.0));
    let flag = |f: &str| args.iter().any(|a| a == f);

    let (mut ui, mut gallery) = taco_gallery::new_gallery(flag("touch"));
    ui.set_viewport(w, h, scale);
    let mut now = 0.0;
    let frame = |ui: &mut taco_ui::Ui, gallery: &mut taco_gallery::Gallery, now: &mut f64| {
        *now += 0.05;
        ui.set_time(*now);
        ui.frame(*now, &mut |cx| gallery.view(cx));
    };
    frame(&mut ui, &mut gallery, &mut now);
    if flag("hc") {
        gallery.apply_theme(&mut ui.cx, <taco_ui::Theme as taco_ui::ThemeExt>::high_contrast());
    }
    if flag("reduced") {
        ui.cx.set_reduced_motion(true);
    }
    frame(&mut ui, &mut gallery, &mut now);
    if flag("menu") {
        let r = ui.rect_of(taco_gallery::ids::tree().with("rows")).expect("tree");
        ui.pointer_down(r.x + 60.0, r.y + 30.0, Button::Secondary, Modifiers::NONE, false);
        ui.pointer_up(r.x + 60.0, r.y + 30.0, Button::Secondary, Modifiers::NONE, false);
        frame(&mut ui, &mut gallery, &mut now);
        frame(&mut ui, &mut gallery, &mut now);
    }
    if let Some(t) = args.iter().find_map(|a| a.strip_prefix("type=")) {
        let r = ui.rect_of(taco_gallery::ids::filter()).expect("filter");
        ui.pointer_down(r.x + 10.0, r.y + 10.0, Button::Primary, Modifiers::NONE, false);
        ui.pointer_up(r.x + 10.0, r.y + 10.0, Button::Primary, Modifiers::NONE, false);
        frame(&mut ui, &mut gallery, &mut now);
        ui.text_input(&TextInput::Insert(t.to_owned()));
        frame(&mut ui, &mut gallery, &mut now);
        frame(&mut ui, &mut gallery, &mut now);
    }
    if flag("down") {
        ui.key_down(&Keystroke::new("arrowdown", Modifiers::NONE), None);
        frame(&mut ui, &mut gallery, &mut now);
    }
    let mut renderer = Renderer::headless().expect("a GPU adapter");
    let size = ((w * scale) as u32, (h * scale) as u32);
    let img = renderer.render_to_image(ui.scene(), size, scale, ui.clear_color()).expect("render");
    let file = std::fs::File::create(&out).expect("create the file");
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().expect("header").write_image_data(&img.pixels).expect("pixels");
    eprintln!("{} on {}, {} primitives, wrote {out}", ui.scene().primitive_count(), renderer.backend, size.0);
}
