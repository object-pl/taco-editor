use std::sync::Arc;
use std::time::{Duration, Instant};

use accesskit_winit::{Adapter, WindowEvent as AccessEvent};
use taco_platform::{
    App, Context, CursorIcon, Event, Insets, Lifecycle, Platform, PlatformError, ResizeEdge, Window as _,
};
use taco_render::{Rect, Renderer, WindowSurface};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{CursorIcon as WinitCursor, Icon, ResizeDirection, Window, WindowId};

use crate::convert::Converter;

/// Events the loop receives from other threads: AccessKit calls from the platform's
/// accessibility thread.
#[derive(Debug)]
pub enum UserEvent {
    Accessibility(accesskit_winit::Event),
}

impl From<accesskit_winit::Event> for UserEvent {
    fn from(e: accesskit_winit::Event) -> UserEvent {
        UserEvent::Accessibility(e)
    }
}

/// How the window starts.
#[derive(Clone, Debug)]
pub struct Options {
    pub title: String,
    /// The initial inner size in logical pixels (ignored on Android).
    pub size: (f64, f64),
    /// Exit after this many frames; for checks without a person at the keyboard. Falls back to
    /// `TACO_EXIT_AFTER`.
    pub exit_after_frames: Option<u32>,
    /// Draw the title bar and the window buttons in the app: the system frame is off. The window
    /// still has its title for the taskbar and Alt+Tab.
    pub client_decorations: bool,
    /// The icon of the window and the taskbar entry.
    pub icon: Option<WindowIcon>,
    /// Linux: the application id of the window (the Wayland `app_id`, the X11 class of `WM_CLASS`). Shells match it
    /// to the desktop file of the same name (`<app_id>.desktop`) to give the window the icon and name of its
    /// launcher. Other systems ignore it.
    pub app_id: Option<String>,
}

/// An RGBA bitmap for the window icon.
#[derive(Clone, Debug)]
pub struct WindowIcon {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            title: "Taco".to_owned(),
            size: (1280.0, 800.0),
            exit_after_frames: None,
            client_decorations: false,
            icon: None,
            app_id: None,
        }
    }
}

/// The event loop for the desktop. Android builds its own with `with_android_app`.
pub fn event_loop() -> Result<EventLoop<UserEvent>, PlatformError> {
    EventLoop::<UserEvent>::with_user_event().build().map_err(|e| PlatformError(e.to_string()))
}

/// Runs `app` until its window closes.
pub fn run<P: Platform + 'static>(
    event_loop: EventLoop<UserEvent>,
    platform: P,
    app: impl App + 'static,
    options: Options,
) -> Result<(), PlatformError> {
    run_with_window(event_loop, platform, app, options, |_| {})
}

/// Like [`run`], calling `on_window` once when the native winit window is created (used by
/// desktop platforms to attach child views such as `wry` WebView2).
pub fn run_with_window<P: Platform + 'static>(
    event_loop: EventLoop<UserEvent>,
    platform: P,
    app: impl App + 'static,
    options: Options,
    on_window: impl FnMut(Arc<Window>) + 'static,
) -> Result<(), PlatformError> {
    let exit_after =
        options.exit_after_frames.or_else(|| std::env::var("TACO_EXIT_AFTER").ok().and_then(|v| v.parse().ok()));
    let mut host = Host {
        proxy: event_loop.create_proxy(),
        options,
        platform,
        app: Box::new(app),
        on_window: Box::new(on_window),
        window: None,
        adapter: None,
        gpu: None,
        converter: Converter::default(),
        insets: Insets::default(),
        text_scale: 1.0,
        text_input: None,
        start: Instant::now(),
        frames: 0,
        exit_after,
        exit: false,
        unfocused: false,
    };
    event_loop.run_app(&mut host).map_err(|e| PlatformError(e.to_string()))
}

struct Host<P: Platform> {
    proxy: EventLoopProxy<UserEvent>,
    options: Options,
    platform: P,
    app: Box<dyn App>,
    on_window: Box<dyn FnMut(Arc<Window>)>,
    window: Option<Arc<Window>>,
    adapter: Option<Adapter>,
    gpu: Option<(Renderer, WindowSurface)>,
    converter: Converter,
    insets: Insets,
    /// The multiplier of the system's font size, asked once per frame (see `Platform::text_scale`).
    text_scale: f32,
    /// What the window was last told about text input, so a frame that changes nothing does not
    /// ask the system again (every ask can show or hide the soft keyboard).
    text_input: Option<Option<Rect>>,
    start: Instant,
    frames: u32,
    exit_after: Option<u32>,
    exit: bool,
    /// The window lost the focus and has not got it back: the app was told `Paused`.
    unfocused: bool,
}

/// The `Window` port over a winit window and its accessibility adapter.
struct WinitWindow<'a> {
    window: &'a Window,
    adapter: &'a mut Option<Adapter>,
    exit: &'a mut bool,
    client_decorations: bool,
    /// The system's font size multiplier, part of the scale the UI is drawn at.
    text_scale: f32,
}

impl taco_platform::Window for WinitWindow<'_> {
    fn size(&self) -> (u32, u32) {
        let s = self.window.inner_size();
        (s.width, s.height)
    }

    fn scale(&self) -> f32 {
        self.window.scale_factor() as f32 * self.text_scale
    }

    fn set_title(&mut self, title: &str) {
        self.window.set_title(title);
    }

    fn request_redraw(&mut self) {
        self.window.request_redraw();
    }

    fn set_text_input(&mut self, area: Option<Rect>) {
        self.window.set_ime_allowed(area.is_some());
        if let Some(r) = area {
            self.window
                .set_ime_cursor_area(LogicalPosition::new(r.x, r.y), LogicalSize::new(r.w.max(1.0), r.h.max(1.0)));
        }
    }

    fn exit(&mut self) {
        *self.exit = true;
    }

    fn client_decorations(&self) -> bool {
        self.client_decorations
    }

    fn is_maximized(&self) -> bool {
        self.window.is_maximized()
    }

    fn corner_radius(&self) -> f32 {
        if !self.client_decorations {
            return 0.0;
        }
        let preference = crate::corner::preference(self.window);
        let fullscreen = self.window.fullscreen().is_some();
        let at_96 = crate::corner::radius_at_96_dpi(preference, self.window.is_maximized(), fullscreen);
        crate::corner::logical_radius(at_96, self.window.scale_factor() as f32, self.scale())
    }

    fn drag_window(&mut self) {
        if let Err(e) = self.window.drag_window() {
            log::warn!("drag the window: {e}");
        }
    }

    fn drag_resize(&mut self, edge: ResizeEdge) {
        let direction = match edge {
            ResizeEdge::North => ResizeDirection::North,
            ResizeEdge::South => ResizeDirection::South,
            ResizeEdge::East => ResizeDirection::East,
            ResizeEdge::West => ResizeDirection::West,
            ResizeEdge::NorthEast => ResizeDirection::NorthEast,
            ResizeEdge::NorthWest => ResizeDirection::NorthWest,
            ResizeEdge::SouthEast => ResizeDirection::SouthEast,
            ResizeEdge::SouthWest => ResizeDirection::SouthWest,
        };
        if let Err(e) = self.window.drag_resize_window(direction) {
            log::warn!("resize the window: {e}");
        }
    }

    fn minimize(&mut self) {
        self.window.set_minimized(true);
    }

    fn toggle_maximize(&mut self) {
        self.window.set_maximized(!self.window.is_maximized());
    }

    fn set_cursor(&mut self, cursor: CursorIcon) {
        self.window.set_cursor(match cursor {
            CursorIcon::Default => WinitCursor::Default,
            CursorIcon::ResizeHorizontal => WinitCursor::EwResize,
            CursorIcon::ResizeVertical => WinitCursor::NsResize,
            CursorIcon::ResizeNwSe => WinitCursor::NwseResize,
            CursorIcon::ResizeNeSw => WinitCursor::NeswResize,
            CursorIcon::Grab => WinitCursor::Grab,
            CursorIcon::Grabbing => WinitCursor::Grabbing,
        });
    }

    fn update_accessibility(&mut self, build: &mut dyn FnMut() -> accesskit::TreeUpdate) {
        if let Some(adapter) = self.adapter {
            adapter.update_if_active(build);
        }
    }
}

impl<P: Platform> Host<P> {
    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    /// Runs `f` with the app and a context for the current window.
    fn with_context<R>(&mut self, f: impl FnOnce(&mut dyn App, &mut Context<'_>) -> R) -> Option<R> {
        let now = self.now();
        let window = self.window.as_deref()?;
        let mut w = WinitWindow {
            window,
            adapter: &mut self.adapter,
            exit: &mut self.exit,
            client_decorations: self.options.client_decorations,
            text_scale: self.text_scale,
        };
        let mut cx = Context { platform: &mut self.platform, window: &mut w, now };
        Some(f(self.app.as_mut(), &mut cx))
    }

    fn dispatch(&mut self, event_loop: &ActiveEventLoop, event: Event) {
        self.with_context(|app, cx| app.event(cx, event));
        if self.exit {
            event_loop.exit();
        }
    }

    /// Tells the app when what the system draws over the window changed.
    fn poll_insets(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            return;
        }
        self.text_scale = self.platform.text_scale();
        let scale = self.window.as_ref().map_or(1.0, |w| w.scale_factor() as f32) * self.text_scale;
        let insets = self.platform.insets(scale);
        if insets != self.insets {
            self.insets = insets;
            self.dispatch(event_loop, Event::Insets(insets));
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        self.poll_insets(event_loop);
        let Some((renderer, surface)) = &mut self.gpu else { return };
        let Some(window) = self.window.clone() else { return };
        let scale = window.scale_factor() as f32 * self.text_scale;
        let now = self.start.elapsed().as_secs_f64();
        let mut w = WinitWindow {
            window: &window,
            adapter: &mut self.adapter,
            exit: &mut self.exit,
            client_decorations: self.options.client_decorations,
            text_scale: self.text_scale,
        };
        let mut cx = Context { platform: &mut self.platform, window: &mut w, now };
        self.app.frame(&mut cx);
        let (scene, clear) = self.app.scene();
        if let Err(e) = renderer.render(surface, scene, scale, clear) {
            log::error!("{e}");
            eprintln!("{e}");
        }
        let tree = &*self.app;
        w.update_accessibility(&mut || tree.accessibility());
        let area = self.app.text_input_area();
        if self.text_input != Some(area) {
            self.text_input = Some(area);
            w.set_text_input(area);
        }
        self.frames += 1;
        if self.exit_after.is_some_and(|n| self.frames >= n) {
            self.exit = true;
        }
        if self.exit {
            event_loop.exit();
        }
    }
}

impl<P: Platform> ApplicationHandler<UserEvent> for Host<P> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }
        let window = match self.window.clone() {
            Some(w) => w,
            None => {
                // The accessibility adapter must exist before the window is shown.
                let mut attributes = Window::default_attributes()
                    .with_title(self.options.title.clone())
                    .with_inner_size(LogicalSize::new(self.options.size.0, self.options.size.1))
                    .with_decorations(!self.options.client_decorations)
                    .with_visible(false);
                if let Some(icon) = &self.options.icon {
                    match Icon::from_rgba(icon.rgba.clone(), icon.width, icon.height) {
                        Ok(icon) => {
                            // The taskbar and Alt+Tab use the big icon, the title bar the small one.
                            #[cfg(windows)]
                            {
                                use winit::platform::windows::WindowAttributesExtWindows as _;
                                attributes = attributes.with_taskbar_icon(Some(icon.clone()));
                            }
                            attributes = attributes.with_window_icon(Some(icon));
                        }
                        Err(e) => log::warn!("window icon: {e}"),
                    }
                }
                // winit keeps one name for the Wayland app id and the X11 class; either extension trait sets it.
                #[cfg(all(unix, not(target_os = "android"), not(target_os = "macos"), not(target_os = "ios")))]
                if let Some(id) = &self.options.app_id {
                    use winit::platform::wayland::WindowAttributesExtWayland as _;
                    attributes = attributes.with_name(id.clone(), id.clone());
                }
                // A frameless window keeps the shadow and the border of the system.
                #[cfg(windows)]
                if self.options.client_decorations {
                    use winit::platform::windows::WindowAttributesExtWindows as _;
                    attributes = attributes.with_undecorated_shadow(true);
                }
                let w = Arc::new(event_loop.create_window(attributes).expect("create a window"));
                self.adapter = Some(Adapter::with_event_loop_proxy(event_loop, &w, self.proxy.clone()));
                w.set_visible(true);
                (self.on_window)(w.clone());
                self.window = Some(w.clone());
                w
            }
        };
        let size = window.inner_size();
        match Renderer::for_window(window.clone(), (size.width, size.height)) {
            Ok((renderer, surface)) => {
                log::info!("rendering with {}", renderer.backend);
                eprintln!("rendering with {}", renderer.backend);
                self.gpu = Some((renderer, surface));
            }
            Err(e) => {
                log::error!("{e}");
                eprintln!("{e}");
                event_loop.exit();
                return;
            }
        }
        self.dispatch(event_loop, Event::Lifecycle(Lifecycle::Resumed));
        window.request_redraw();
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "android")]
        {
            self.gpu = None;
        }
        self.dispatch(event_loop, Event::Lifecycle(Lifecycle::Suspended));
    }

    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        self.dispatch(event_loop, Event::Lifecycle(Lifecycle::LowMemory));
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        let UserEvent::Accessibility(event) = event;
        match event.window_event {
            AccessEvent::InitialTreeRequested => {
                let app = &*self.app;
                if let Some(adapter) = &mut self.adapter {
                    adapter.update_if_active(|| app.accessibility());
                }
            }
            AccessEvent::ActionRequested(request) => self.dispatch(event_loop, Event::Accessibility(request)),
            AccessEvent::AccessibilityDeactivated => {}
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if let (Some(adapter), Some(window)) = (&mut self.adapter, &self.window) {
            adapter.process_event(window, &event);
        }
        let scale = self.window.as_ref().map_or(1.0, |w| w.scale_factor()) * f64::from(self.text_scale);
        if let WindowEvent::Resized(size) = &event
            && let Some((renderer, surface)) = &mut self.gpu
        {
            renderer.resize(surface, size.width, size.height);
        }
        if let WindowEvent::RedrawRequested = event {
            self.redraw(event_loop);
            return;
        }
        // Losing the focus is where Android's `onPause` shows in winit 0.30, which does not
        // forward the activity callbacks; a desktop window that loses focus is also a good
        // moment for a snapshot (spec 6).
        if let WindowEvent::Focused(false) = event {
            self.unfocused = true;
            self.dispatch(event_loop, Event::Lifecycle(Lifecycle::Paused));
        }
        // The way back: without it the app would stay paused for good, and the node of this device
        // (which follows the lifecycle) would never wake.
        if let WindowEvent::Focused(true) = event
            && std::mem::take(&mut self.unfocused)
        {
            self.dispatch(event_loop, Event::Lifecycle(Lifecycle::Resumed));
        }
        if let Some(e) = self.converter.convert(&event, scale) {
            self.dispatch(event_loop, e);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = self.now();
        // The platform reads its soft keyboard here and applies the difference to the app.
        self.platform.sync_ime(self.app.ime());
        self.poll_insets(event_loop);
        if self.app.needs_frame(now) || self.exit_after.is_some() {
            if let Some(w) = &self.window {
                w.request_redraw();
            }
            event_loop.set_control_flow(ControlFlow::Poll);
        } else if let Some(t) = self.app.next_frame_at() {
            event_loop.set_control_flow(ControlFlow::WaitUntil(self.start + Duration::from_secs_f64(t.max(now))));
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }
}
