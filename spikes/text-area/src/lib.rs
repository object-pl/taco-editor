//! Spike: a winit window, wgpu rendering, and a Rustaco text area that takes keyboard input.
//!
//! The same code runs on Windows (`src/main.rs`) and on Android (`android_main`, built as a
//! `cdylib` for GameActivity). Environment variables for checking it without a person at the
//! keyboard (desktop only):
//!
//! - `TACO_SPIKE_TYPE=text` types `text` into the area after the third frame,
//! - `TACO_SPIKE_EXIT_AFTER=n` exits after `n` frames and prints the document to stderr.

#[cfg(target_os = "android")]
mod android_ime;
mod editor;
mod font;
mod gpu;

use std::sync::Arc;

use editor::{TextArea, key_press};
use font::Font;
use gpu::Renderer;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition};
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::ModifiersState;
#[cfg(not(target_os = "android"))]
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::window::{Window, WindowId};

const SAMPLE: &str = "Taco spike: a Rustaco text area drawn with wgpu.\n\
\n\
Type here. Arrows, Home, End, PageUp, PageDown, Ctrl+Z, Ctrl+A, Backspace and Delete\n\
come from the Rustaco keymap. Click, double click and drag select text.\n\
\n\
fn main() {\n    println!(\"hello from Taco\");\n}\n";

/// Font size in logical pixels.
const FONT_SIZE: f32 = 16.0;

/// A finger on the screen: tap to place the caret, drag to scroll.
struct Touch {
    id: u64,
    start: PhysicalPosition<f64>,
    last: PhysicalPosition<f64>,
    moved: bool,
}

struct App {
    window: Option<Arc<Window>>,
    gpu: Option<Renderer>,
    area: Option<TextArea>,
    modifiers: ModifiersState,
    cursor: LogicalPosition<f64>,
    touch: Option<Touch>,
    frames: u32,
    type_text: Option<String>,
    exit_after: Option<u32>,
    /// The activity, to read the soft keyboard's text (see `android_ime`).
    #[cfg(target_os = "android")]
    android: Option<winit::platform::android::activity::AndroidApp>,
    /// The soft keyboard's buffer at the last read (see `android_ime`).
    #[cfg(target_os = "android")]
    ime_text: String,
}

impl App {
    fn new() -> Self {
        Self {
            window: None,
            gpu: None,
            area: None,
            modifiers: ModifiersState::empty(),
            cursor: LogicalPosition::new(0.0, 0.0),
            touch: None,
            frames: 0,
            type_text: std::env::var("TACO_SPIKE_TYPE").ok(),
            exit_after: std::env::var("TACO_SPIKE_EXIT_AFTER").ok().and_then(|v| v.parse().ok()),
            #[cfg(target_os = "android")]
            android: None,
            #[cfg(target_os = "android")]
            ime_text: String::new(),
        }
    }

    fn scale(&self) -> f64 {
        self.window.as_ref().map_or(1.0, |w| w.scale_factor())
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        let (Some(window), Some(gpu), Some(area)) = (&self.window, &mut self.gpu, &mut self.area) else { return };
        let size = window.inner_size();
        area.draw(gpu, size.width, size.height);
        if let Some(r) = area.caret_rect() {
            window.set_ime_cursor_area(LogicalPosition::new(r.x, r.y), LogicalSize::new(r.width, r.height));
        }
        self.frames += 1;
        if self.frames == 3
            && let Some(text) = self.type_text.take()
        {
            area.insert_text(&text);
            window.request_redraw();
        }
        if self.exit_after.is_some_and(|n| self.frames >= n) {
            eprintln!("document: {:?}", area.doc.text());
            event_loop.exit();
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        // On Android the surface is gone after `suspended` and comes back here.
        if self.gpu.is_some() {
            return;
        }
        let window = match self.window.clone() {
            Some(w) => w,
            None => {
                let attributes = Window::default_attributes()
                    .with_title("Taco spike")
                    .with_inner_size(LogicalSize::new(900.0, 600.0));
                let w = Arc::new(event_loop.create_window(attributes).expect("create a window"));
                self.window = Some(w.clone());
                w
            }
        };
        // Multi-line text with no action key, so the soft keyboard shows Enter, not "Done".
        #[cfg(target_os = "android")]
        if let Some(app) = &self.android {
            use winit::platform::android::activity::input::{ImeOptions, InputType, TextInputAction};
            app.set_ime_editor_info(
                InputType::TYPE_CLASS_TEXT | InputType::TYPE_TEXT_FLAG_MULTI_LINE,
                TextInputAction::None,
                ImeOptions::IME_FLAG_NO_ENTER_ACTION,
            );
        }
        window.set_ime_allowed(true);
        let gpu = match Renderer::new(window.clone()) {
            Ok(g) => g,
            Err(e) => {
                log::error!("renderer: {e}");
                eprintln!("renderer: {e}");
                event_loop.exit();
                return;
            }
        };
        log::info!("rendering with {}", gpu.backend);
        eprintln!("rendering with {}", gpu.backend);
        window.set_title(&format!("Taco spike ({})", gpu.backend));
        let scale = window.scale_factor() as f32;
        if self.area.is_none() {
            let font = Font::system_monospace((FONT_SIZE * scale).round()).expect("a monospace font");
            let size = window.inner_size().to_logical::<f32>(scale as f64);
            self.area = Some(TextArea::new(SAMPLE, font, size.width, size.height, scale));
        }
        self.gpu = Some(gpu);
        window.request_redraw();
    }

    #[cfg(target_os = "android")]
    fn suspended(&mut self, _: &ActiveEventLoop) {
        self.gpu = None;
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let scale = self.scale();
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let (Some(gpu), Some(area)) = (&mut self.gpu, &mut self.area) {
                    gpu.resize(size.width, size.height);
                    let logical = size.to_logical::<f32>(scale);
                    area.resize(logical.width, logical.height, scale as f32, gpu);
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let (Some(gpu), Some(area), Some(w)) = (&mut self.gpu, &mut self.area, &self.window) {
                    let logical = w.inner_size().to_logical::<f32>(scale_factor);
                    area.resize(logical.width, logical.height, scale_factor as f32, gpu);
                }
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                #[cfg(not(target_os = "android"))]
                let key = event.key_without_modifiers();
                #[cfg(target_os = "android")]
                let key = event.logical_key.clone();
                let Some(press) = key_press(&key, self.modifiers) else {
                    // A soft keyboard sends text without a key the keymap knows.
                    if let (Some(area), Some(text)) = (&mut self.area, event.text.as_deref()) {
                        area.insert_text(text);
                    }
                    return;
                };
                if let Some(area) = &mut self.area {
                    let typed = if press.ctrl || press.meta { None } else { event.text.as_deref() };
                    area.key_down(press, typed);
                }
            }
            WindowEvent::Ime(Ime::Preedit(text, _)) => {
                if let Some(area) = &mut self.area {
                    area.ime_preedit(&text);
                }
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                if let Some(area) = &mut self.area {
                    area.ime_commit(&text);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = position.to_logical(scale);
                if let Some(area) = &mut self.area {
                    area.pointer_move(self.cursor.x as f32, self.cursor.y as f32);
                }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                let Some(area) = &mut self.area else { return };
                if state == ElementState::Pressed {
                    area.pointer_down(self.cursor.x as f32, self.cursor.y as f32, self.modifiers.shift_key());
                } else {
                    area.pointer_up();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if let Some(area) = &mut self.area {
                    let lh = area.view.metrics.line_height;
                    let (dx, dy) = match delta {
                        MouseScrollDelta::LineDelta(x, y) => (-x * lh * 3.0, -y * lh * 3.0),
                        MouseScrollDelta::PixelDelta(p) => (-(p.x / scale) as f32, -(p.y / scale) as f32),
                    };
                    area.scroll(dx, dy);
                }
            }
            WindowEvent::Touch(t) => {
                let Some(area) = &mut self.area else { return };
                match t.phase {
                    TouchPhase::Started => {
                        self.touch = Some(Touch { id: t.id, start: t.location, last: t.location, moved: false });
                    }
                    TouchPhase::Moved => {
                        if let Some(f) = self.touch.as_mut().filter(|f| f.id == t.id) {
                            let slop = 10.0 * scale;
                            if (t.location.x - f.start.x).hypot(t.location.y - f.start.y) > slop {
                                f.moved = true;
                            }
                            if f.moved {
                                let dy = (f.last.y - t.location.y) / scale;
                                let dx = (f.last.x - t.location.x) / scale;
                                area.scroll(dx as f32, dy as f32);
                            }
                            f.last = t.location;
                        }
                    }
                    TouchPhase::Ended => {
                        if let Some(f) = self.touch.take().filter(|f| f.id == t.id && !f.moved) {
                            let p = f.start.to_logical::<f32>(scale);
                            area.tap(p.x, p.y);
                            if let Some(w) = &self.window {
                                w.set_ime_allowed(true);
                            }
                        }
                    }
                    TouchPhase::Cancelled => self.touch = None,
                }
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _: &ActiveEventLoop) {
        #[cfg(target_os = "android")]
        if let (Some(app), Some(area)) = (&self.android, &mut self.area) {
            android_ime::poll(app, area, &mut self.ime_text);
        }
        // The test hooks count frames, so they keep the loop drawing until they have fired.
        let hooks_pending = self.type_text.is_some() || self.exit_after.is_some();
        if let (Some(window), Some(area)) = (&self.window, &self.area)
            && (area.dirty || hooks_pending)
        {
            window.request_redraw();
        }
    }
}

/// Runs the spike on `event_loop` until the window closes.
pub fn run(event_loop: EventLoop<()>) {
    let mut app = App::new();
    event_loop.run_app(&mut app).expect("run the event loop");
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    use winit::platform::android::EventLoopBuilderExtAndroid;

    android_logger::init_once(android_logger::Config::default().with_max_level(log::LevelFilter::Info));
    let event_loop = EventLoop::builder().with_android_app(app.clone()).build().expect("an event loop");
    let mut spike = App::new();
    spike.android = Some(app);
    event_loop.run_app(&mut spike).expect("run the event loop");
}
