//! Renders the editor offscreen to a PNG:
//!
//! `cargo run -p taco-editor --example screenshot -- out.png folder [width height scale] [flags]`
//!
//! Flags: `theme=<id>` (one of the eight themes), `open=src/main.rs` (repeatable), `palette`, `files=query`, `search=text`, `menu=File`,
//! `terminal=command`, `problems`, `hc`, `touch`, `fold`, `type=text`, `nosidebar`, `frameless` (the
//! window without a system title bar, as on Windows), `maximized` (with `frameless`),
//! `corner=8` (with `frameless`: the radius of the rounded window corners, logical px),
//! `hover=View` (the pointer over a menu title after `menu=` opened another menu), `focus=File` (the focus on a menu title,
//! so its outline shows), `update` or `update=<version>` (shows the update notice under the top bar).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use taco_app::{HostPaths, MenuKind, Msg, PaletteMode, WorkspaceSpec, ids, new_app};
use taco_render::Renderer;
use taco_ui::{Button, Keystroke, Modifiers, TextInput, WindowChrome};
use taco_update::{Channel, CheckResult, Current, Download, Update, UpdateSource, Version};

struct ShotUpdate(String);

impl UpdateSource for ShotUpdate {
    fn current(&self) -> Option<Current> {
        Some(Current::new(Version::parse("0.1.0").expect("version")))
    }

    fn check(&self) -> Receiver<CheckResult> {
        let (tx, rx) = channel();
        let version = Version::parse(&self.0).expect("a release version");
        let _ = tx.send(Ok(Some(Update {
            version,
            channel: Channel::Preview,
            notes: "https://example.test/notes".into(),
            url: "https://example.test/taco".into(),
            sha256: "0".repeat(64),
            size: 1000,
        })));
        rx
    }

    fn download(&self, _: &Update) -> Download {
        let (_tx, rx) = channel();
        Download::new(rx, Arc::new(AtomicBool::new(false)))
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = args.first().cloned().unwrap_or_else(|| "taco.png".into());
    let folder = args.get(1).cloned().unwrap_or_else(|| ".".into());
    let num = |i: usize, d: f32| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(d);
    let (w, h, scale) = (num(2, 1280.0), num(3, 800.0), num(4, 1.0));
    let flag = |f: &str| args.iter().any(|a| a == f);
    let values = |key: &str| -> Vec<String> {
        args.iter().filter_map(|a| a.strip_prefix(&format!("{key}=")).map(str::to_owned)).collect()
    };

    let config = std::env::temp_dir().join(format!("taco-shot-config-{}", std::process::id()));
    if let Some(theme) = values("theme").first() {
        std::fs::create_dir_all(&config).expect("a config folder");
        std::fs::write(config.join("machine.toml"), format!("theme = \"{theme}\"\n")).expect("machine.toml");
    }
    let host = HostPaths {
        group: Some(config.join("group.toml")),
        machine: Some(config.join("machine.toml")),
        identity: Some(config.join("identity")),
    };
    let spec = WorkspaceSpec::local(&folder).expect("a folder");
    let (mut ui, mut app) = new_app(flag("touch"), vec![spec], host);
    if let Some(version) =
        values("update").first().cloned().or_else(|| flag("update").then(|| "0.1.1-preview.20261206.46".into()))
    {
        app.set_update_source(Arc::new(ShotUpdate(version)));
    }
    let mut platform = taco_platform_desktop::DesktopPlatform::new();
    ui.set_viewport(w, h, scale);
    let mut now = 0.0;
    macro_rules! frames {
        ($n:expr) => {
            for _ in 0..$n {
                now += 0.05;
                ui.set_time(now);
                app.service(&mut ui.cx, &mut platform);
                ui.frame(now, &mut |cx| app.view(cx));
            }
        };
    }
    if flag("frameless") || flag("maximized") {
        let corner_radius = values("corner").first().and_then(|v| v.parse().ok()).unwrap_or(0.0);
        ui.cx.set_chrome(WindowChrome { client_decorations: true, maximized: flag("maximized"), corner_radius });
        frames!(3);
    }
    frames!(3);
    if flag("hc") {
        app.run_command(&mut ui.cx, "theme.toggle_contrast");
        frames!(3);
    }
    if flag("nosidebar") {
        app.run_command(&mut ui.cx, "view.sidebar");
    }
    for path in values("open") {
        app.handle(&mut ui.cx, Msg::Open(path));
        frames!(4);
    }
    if flag("fold") {
        app.run_command(&mut ui.cx, "editor.fold");
        frames!(3);
    }
    if let Some(t) = values("type").first() {
        ui.text_input(&TextInput::Insert(t.clone()));
        frames!(3);
    }
    if let Some(q) = values("search").first() {
        app.run_command(&mut ui.cx, "search.open");
        frames!(3);
        let r = ui.rect_of(ids::search_input()).expect("the search field");
        ui.pointer_down(r.x + 10.0, r.y + 10.0, Button::Primary, Modifiers::NONE, false);
        ui.pointer_up(r.x + 10.0, r.y + 10.0, Button::Primary, Modifiers::NONE, false);
        frames!(2);
        ui.text_input(&TextInput::Insert(q.clone()));
        frames!(2);
        ui.key_down(&Keystroke::new("enter", Modifiers::NONE), None);
        frames!(4);
    }
    if flag("problems") {
        app.handle(&mut ui.cx, Msg::TogglePanel(taco_app::Panel::Problems));
        frames!(3);
    }
    if let Some(cmd) = values("terminal").first() {
        app.handle(&mut ui.cx, Msg::TogglePanel(taco_app::Panel::Terminal));
        frames!(3);
        std::thread::sleep(Duration::from_millis(800));
        frames!(2);
        ui.text_input(&TextInput::Insert(cmd.clone()));
        ui.key_down(&Keystroke::new("enter", Modifiers::NONE), None);
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(100));
            frames!(1);
        }
    }
    if let Some(q) = values("files").first() {
        app.handle(&mut ui.cx, Msg::PaletteOpen(PaletteMode::Files));
        frames!(3);
        ui.text_input(&TextInput::Insert(q.clone()));
        frames!(3);
    } else if flag("palette") {
        app.handle(&mut ui.cx, Msg::PaletteOpen(PaletteMode::Commands));
        frames!(3);
        ui.text_input(&TextInput::Insert("view".into()));
        frames!(3);
    }
    if let Some(m) = values("menu").first() {
        let kind = match m.as_str() {
            "View" => MenuKind::View,
            "Go" => MenuKind::Go,
            _ => MenuKind::File,
        };
        let anchor = ui.rect_of(ids::menu_button(kind.name())).expect("the menu button");
        app.handle(&mut ui.cx, Msg::ShowMenu(kind, anchor));
        frames!(4);
    }
    if let Some(m) = values("hover").first() {
        let r = ui.rect_of(ids::menu_button(m)).expect("the menu button");
        ui.pointer_move(r.x + r.w / 2.0, r.y + r.h / 2.0, Modifiers::NONE, false);
        frames!(4);
    }
    if let Some(m) = values("focus").first() {
        ui.set_focus(Some(ids::menu_button(m)));
        frames!(3);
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
    let _ = std::fs::remove_dir_all(config);
}
