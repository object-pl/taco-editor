//! The winit host: window, GPU surface, event conversion and the frame loop. This is what
//! `taco-platform-windows` and `taco-platform-android` become in phase 3; it lives here until
//! the `Platform` trait is filled in.
//!
//! Environment variables for checking it without a person at the keyboard (desktop):
//! `TACO_EXIT_AFTER=n` exits after `n` frames.

use std::sync::Arc;
use std::time::{Duration, Instant};

use taco_app::App;
use taco_render::{Renderer, WindowSurface};
use taco_ui::{Button, Keystroke, Modifiers, TextInput, Touch, TouchPhase, Ui};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
#[cfg(not(target_os = "android"))]
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::window::{Window, WindowId};

struct Host {
    window: Option<Arc<Window>>,
    gpu: Option<(Renderer, WindowSurface)>,
    ui: Ui,
    app: App,
    mods: ModifiersState,
    cursor: (f32, f32),
    start: Instant,
    frames: u32,
    exit_after: Option<u32>,
    #[cfg(target_os = "android")]
    android: Option<winit::platform::android::activity::AndroidApp>,
    #[cfg(target_os = "android")]
    ime: crate::android_ime::ImeSync,
}

impl Host {
    fn new(launch: crate::Launch) -> Host {
        let (ui, app) = taco_app::new_app(cfg!(target_os = "android"), launch.specs(), launch.host);
        Host {
            window: None,
            gpu: None,
            ui,
            app,
            mods: ModifiersState::empty(),
            cursor: (0.0, 0.0),
            start: Instant::now(),
            frames: 0,
            exit_after: std::env::var("TACO_EXIT_AFTER").ok().and_then(|v| v.parse().ok()),
            #[cfg(target_os = "android")]
            android: None,
            #[cfg(target_os = "android")]
            ime: Default::default(),
        }
    }

    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    fn modifiers(&self) -> Modifiers {
        Modifiers {
            ctrl: self.mods.control_key(),
            shift: self.mods.shift_key(),
            alt: self.mods.alt_key(),
            meta: self.mods.super_key(),
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        let (Some(window), Some((renderer, surface))) = (&self.window, &mut self.gpu) else { return };
        let scale = window.scale_factor() as f32;
        let size = window.inner_size();
        let logical = size.to_logical::<f32>(scale as f64);
        let now = self.start.elapsed().as_secs_f64();
        #[cfg(target_os = "android")]
        if let Some(app) = &self.android {
            let r = app.content_rect();
            let (w, h) = (size.width as i32, size.height as i32);
            let s = scale;
            self.ui.set_insets(
                (r.top.max(0) as f32 / s).max(30.0),
                (w - r.right).max(0) as f32 / s,
                ((h - r.bottom).max(0) as f32 / s).max(48.0),
                r.left.max(0) as f32 / s,
            );
        }
        self.ui.set_viewport(logical.width, logical.height, scale);
        let app = &mut self.app;
        self.ui.frame(now, &mut |cx| app.view(cx));
        match renderer.render(surface, self.ui.scene(), scale, self.ui.clear_color()) {
            Ok(_) => {}
            Err(e) => {
                log::error!("{e}");
                eprintln!("{e}");
            }
        }
        window.set_ime_allowed(self.ui.wants_text_input());
        if let Some(r) = self.ui.text_cursor_rect() {
            window.set_ime_cursor_area(LogicalPosition::new(r.x, r.y), LogicalSize::new(r.w.max(1.0), r.h.max(1.0)));
        }
        self.frames += 1;
        if self.exit_after.is_some_and(|n| self.frames >= n) {
            event_loop.exit();
        }
    }
}

/// The keymap's name of a key, `None` for keys it does not know (modifiers alone).
fn key_name(key: &Key) -> Option<String> {
    Some(match key {
        Key::Character(s) => s.to_lowercase(),
        Key::Named(n) => match n {
            NamedKey::ArrowUp => "arrowup",
            NamedKey::ArrowDown => "arrowdown",
            NamedKey::ArrowLeft => "arrowleft",
            NamedKey::ArrowRight => "arrowright",
            NamedKey::Enter => "enter",
            NamedKey::Tab => "tab",
            NamedKey::Space => " ",
            NamedKey::Backspace => "backspace",
            NamedKey::Delete => "delete",
            NamedKey::Escape => "escape",
            NamedKey::Home => "home",
            NamedKey::End => "end",
            NamedKey::PageUp => "pageup",
            NamedKey::PageDown => "pagedown",
            NamedKey::Insert => "insert",
            NamedKey::F2 => "f2",
            NamedKey::F10 => "f10",
            _ => return None,
        }
        .to_owned(),
        _ => return None,
    })
}

impl ApplicationHandler for Host {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }
        let window = match self.window.clone() {
            Some(w) => w,
            None => {
                let attributes =
                    Window::default_attributes().with_title("Taco").with_inner_size(LogicalSize::new(1280.0, 800.0));
                let w = Arc::new(event_loop.create_window(attributes).expect("create a window"));
                self.window = Some(w.clone());
                w
            }
        };
        #[cfg(target_os = "android")]
        if let Some(app) = &self.android {
            use winit::platform::android::activity::input::{ImeOptions, InputType, TextInputAction};
            app.set_ime_editor_info(
                InputType::TYPE_CLASS_TEXT | InputType::TYPE_TEXT_FLAG_MULTI_LINE,
                TextInputAction::None,
                ImeOptions::IME_FLAG_NO_ENTER_ACTION,
            );
        }
        let size = window.inner_size();
        match Renderer::for_window(window.clone(), (size.width, size.height)) {
            Ok((renderer, surface)) => {
                log::info!("rendering with {}", renderer.backend);
                eprintln!("rendering with {}", renderer.backend);
                window.set_title(&format!("Taco ({})", renderer.backend));
                self.gpu = Some((renderer, surface));
            }
            Err(e) => {
                log::error!("{e}");
                eprintln!("{e}");
                event_loop.exit();
                return;
            }
        }
        window.request_redraw();
    }

    #[cfg(target_os = "android")]
    fn suspended(&mut self, _: &ActiveEventLoop) {
        self.gpu = None;
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let scale = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
        let now = self.now();
        self.ui.set_time(now);
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some((renderer, surface)) = &mut self.gpu {
                    renderer.resize(surface, size.width, size.height);
                }
            }
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                #[cfg(not(target_os = "android"))]
                let key = event.key_without_modifiers();
                #[cfg(target_os = "android")]
                let key = event.logical_key.clone();
                let mods = self.modifiers();
                match key_name(&key) {
                    Some(name) => {
                        let typed = if mods.ctrl || mods.meta { None } else { event.text.as_deref() };
                        self.ui.key_down(&Keystroke::new(&name, mods), typed);
                    }
                    None => {
                        // A soft keyboard sends text with no key the keymap knows.
                        if let Some(t) = event.text.as_deref() {
                            self.ui.text_input(&TextInput::Insert(t.to_owned()));
                        }
                    }
                }
            }
            WindowEvent::Ime(Ime::Preedit(text, _)) => {
                self.ui.text_input(&TextInput::Preedit(text));
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                self.ui.text_input(&TextInput::Insert(text));
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = position.to_logical::<f32>(scale);
                self.cursor = (p.x, p.y);
                let mods = self.modifiers();
                self.ui.pointer_move(p.x, p.y, mods, false);
            }
            WindowEvent::CursorLeft { .. } => self.ui.pointer_left(),
            WindowEvent::MouseInput { state, button, .. } => {
                let b = match button {
                    MouseButton::Left => Button::Primary,
                    MouseButton::Right => Button::Secondary,
                    MouseButton::Middle => Button::Middle,
                    _ => return,
                };
                let mods = self.modifiers();
                let (x, y) = self.cursor;
                if state == ElementState::Pressed {
                    self.ui.pointer_down(x, y, b, mods, false);
                } else {
                    self.ui.pointer_up(x, y, b, mods, false);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (-x * 48.0, -y * 48.0),
                    MouseScrollDelta::PixelDelta(p) => (-(p.x / scale) as f32, -(p.y / scale) as f32),
                };
                let (x, y) = self.cursor;
                self.ui.scroll(x, y, dx, dy);
            }
            WindowEvent::Touch(t) => {
                let p = t.location.to_logical::<f32>(scale);
                let phase = match t.phase {
                    winit::event::TouchPhase::Started => TouchPhase::Start,
                    winit::event::TouchPhase::Moved => TouchPhase::Move,
                    winit::event::TouchPhase::Ended => TouchPhase::End,
                    winit::event::TouchPhase::Cancelled => TouchPhase::Cancel,
                };
                self.ui.touch(Touch { id: t.id, phase, x: p.x, y: p.y });
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = self.now();
        self.ui.set_time(now);
        #[cfg(target_os = "android")]
        if let Some(app) = &self.android {
            self.ime.sync(app, &mut self.ui, &self.app);
        }
        if self.ui.needs_frame() {
            if let Some(w) = &self.window {
                w.request_redraw();
            }
            event_loop.set_control_flow(ControlFlow::Poll);
        } else if let Some(t) = self.ui.next_frame_at() {
            event_loop.set_control_flow(ControlFlow::WaitUntil(self.start + Duration::from_secs_f64(t.max(now))));
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }
}

/// Runs the editor on the desktop until the window closes.
pub fn run() {
    let event_loop = EventLoop::new().expect("an event loop");
    let launch = crate::Launch::from_args(std::env::args().skip(1), crate::config_dir());
    let mut host = Host::new(launch);
    event_loop.run_app(&mut host).expect("run the event loop");
}

#[cfg(target_os = "android")]
pub fn run_android(app: winit::platform::android::activity::AndroidApp) {
    use winit::platform::android::EventLoopBuilderExtAndroid;

    android_logger::init_once(android_logger::Config::default().with_max_level(log::LevelFilter::Info));
    let event_loop = EventLoop::builder().with_android_app(app.clone()).build().expect("an event loop");
    let dir = |p: Option<std::path::PathBuf>| p.unwrap_or_else(|| std::path::PathBuf::from("."));
    let workspace = dir(app.external_data_path().map(|p| p.to_path_buf())).join("workspace");
    let _ = std::fs::create_dir_all(&workspace);
    let config = dir(app.internal_data_path().map(|p| p.to_path_buf()));
    let launch = crate::Launch {
        folders: vec![workspace],
        host: taco_app::HostPaths {
            group: Some(config.join("group.toml")),
            machine: Some(config.join("machine.toml")),
        },
    };
    let mut host = Host::new(launch);
    host.android = Some(app);
    event_loop.run_app(&mut host).expect("run the event loop");
}
