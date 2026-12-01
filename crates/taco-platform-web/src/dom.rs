//! The browser host: a canvas, the input element, the clipboard events, the mirror of the
//! accessibility tree in the DOM, and the loop that runs an [`App`]. Everything here runs on
//! the one thread of the page, so the state is an `Rc<RefCell<Inner>>` shared by the listeners.
//! A listener that fires while the state is borrowed (the browser delivers some events
//! synchronously from our own DOM calls) drops the event instead of panicking.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use taco_platform::{App, Context, CursorIcon, Event, Lifecycle, PlatformError, ResizeEdge, Window};
use taco_render::{Rect, Renderer, WindowSurface};
use taco_ui::{Button, Keystroke, Modifiers, TextInput, Touch, TouchPhase};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{
    ClipboardEvent, CompositionEvent, Document, Element, HtmlCanvasElement, HtmlElement, HtmlTextAreaElement,
    InputEvent, KeyboardEvent, PointerEvent, WheelEvent,
};

use crate::WebPlatform;
use crate::aria::{Mirror, Op};
use crate::keys::{self, KeyAction, KeyFields};

/// How the page starts the host.
#[derive(Clone, Debug)]
pub struct WebOptions {
    pub title: String,
}

impl Default for WebOptions {
    fn default() -> WebOptions {
        WebOptions { title: "Taco".to_owned() }
    }
}

/// A handle on the running host, for code that finishes later (a network answer) and wants a
/// frame drawn.
#[derive(Clone)]
pub struct WebHandle {
    inner: Rc<RefCell<Inner>>,
}

impl WebHandle {
    /// Asks for a frame: something the app polls for has changed. A frame is drawn even when the UI
    /// itself has nothing to animate, because the app reads what arrived at the start of a frame.
    pub fn wake(&self) {
        if let Ok(mut inner) = self.inner.try_borrow_mut() {
            inner.win.redraw = true;
            inner.schedule();
        }
    }

    /// How many frames have been drawn.
    pub fn frames(&self) -> u64 {
        self.inner.try_borrow().map_or(0, |i| i.frames)
    }
}

fn js_err(what: &str, e: wasm_bindgen::JsValue) -> PlatformError {
    PlatformError(format!("{what}: {}", e.as_string().unwrap_or_else(|| format!("{e:?}"))))
}

/// Starts `app` on `canvas`. Awaits the GPU, so it resolves once the first frame can be drawn.
pub async fn start(
    canvas: HtmlCanvasElement,
    platform: WebPlatform,
    app: Box<dyn App>,
    options: WebOptions,
) -> Result<WebHandle, PlatformError> {
    let window = web_sys::window().ok_or_else(|| PlatformError("no window".into()))?;
    let document = window.document().ok_or_else(|| PlatformError("no document".into()))?;
    let body = document.body().ok_or_else(|| PlatformError("no body".into()))?;
    let style = canvas.style();
    for (k, v) in [
        ("position", "fixed"),
        ("left", "0"),
        ("top", "0"),
        ("width", "100%"),
        ("height", "100%"),
        ("touch-action", "none"),
        ("outline", "none"),
        ("display", "block"),
    ] {
        let _ = style.set_property(k, v);
    }
    canvas.set_tab_index(-1);
    let scale = window.device_pixel_ratio() as f32;
    let size = (
        ((canvas.client_width() as f32 * scale).round() as u32).max(1),
        ((canvas.client_height() as f32 * scale).round() as u32).max(1),
    );
    canvas.set_width(size.0);
    canvas.set_height(size.1);
    let gpu = Renderer::for_canvas(canvas.clone(), size).await.map_err(|e| PlatformError(e.to_string()))?;
    log::info!("rendering with {}", gpu.0.backend);
    let _ = canvas.set_attribute("data-backend", &gpu.0.backend);

    let input = make_input(&document)?;
    let mirror_root = make_mirror_root(&document)?;
    let _ = body.append_child(&input);
    let _ = body.append_child(&mirror_root);
    document.set_title(&options.title);

    let performance = window.performance().ok_or_else(|| PlatformError("no performance clock".into()))?;
    let inner = Rc::new_cyclic(|me| {
        RefCell::new(Inner {
            app,
            platform,
            gpu,
            win: WindowState {
                canvas: canvas.clone(),
                input: input.clone(),
                mirror: MirrorDom::new(document.clone(), mirror_root.clone()),
                size,
                scale,
                redraw: true,
                cursor: CursorIcon::Default,
                text_input: None,
                title: options.title.clone(),
            },
            keys: KeyState::default(),
            start_ms: performance.now(),
            frame_scheduled: false,
            timer: None,
            frames: 0,
            me: me.clone(),
        })
    });
    listen_all(&inner, &window, &document, &canvas, &input, &mirror_root);
    dispatch(&inner, Event::Lifecycle(Lifecycle::Resumed));
    dispatch(&inner, Event::Resized { width: size.0, height: size.1, scale });
    if let Ok(mut i) = inner.try_borrow_mut() {
        i.schedule();
    }
    Ok(WebHandle { inner })
}

fn make_input(document: &Document) -> Result<HtmlTextAreaElement, PlatformError> {
    let input: HtmlTextAreaElement = document
        .create_element("textarea")
        .map_err(|e| js_err("create the input", e))?
        .dyn_into()
        .map_err(|_| PlatformError("the input is not a textarea".into()))?;
    // Invisible, but focusable: a soft keyboard and an IME attach to what has the focus. The font
    // is 16px so mobile browsers do not zoom the page when it is focused.
    let style = input.style();
    for (k, v) in [
        ("position", "fixed"),
        ("left", "0"),
        ("top", "0"),
        ("width", "1px"),
        ("height", "1px"),
        ("opacity", "0"),
        ("padding", "0"),
        ("border", "0"),
        ("resize", "none"),
        ("overflow", "hidden"),
        ("font-size", "16px"),
        ("caret-color", "transparent"),
        ("background", "transparent"),
        ("color", "transparent"),
        ("z-index", "-1"),
    ] {
        let _ = style.set_property(k, v);
    }
    for (k, v) in [
        ("autocomplete", "off"),
        ("autocorrect", "off"),
        ("autocapitalize", "off"),
        ("spellcheck", "false"),
        ("aria-label", "Text input"),
        ("data-taco", "input"),
        ("tabindex", "-1"),
    ] {
        let _ = input.set_attribute(k, v);
    }
    Ok(input)
}

fn make_mirror_root(document: &Document) -> Result<HtmlElement, PlatformError> {
    let root: HtmlElement = document
        .create_element("div")
        .map_err(|e| js_err("create the mirror", e))?
        .dyn_into()
        .map_err(|_| PlatformError("the mirror is not an element".into()))?;
    // Out of sight and not `display: none`, which would hide it from a screen reader too.
    let style = root.style();
    for (k, v) in [
        ("position", "absolute"),
        ("left", "0"),
        ("top", "0"),
        ("width", "1px"),
        ("height", "1px"),
        ("overflow", "hidden"),
        ("clip", "rect(0 0 0 0)"),
        ("white-space", "nowrap"),
        ("pointer-events", "none"),
    ] {
        let _ = style.set_property(k, v);
    }
    let _ = root.set_attribute("data-taco", "a11y");
    let _ = root.set_attribute("aria-label", "Taco");
    Ok(root)
}

// ---------------------------------------------------------------------------------------------
// State

#[derive(Default)]
struct KeyState {
    composing: bool,
    /// A paste key went down; its text arrives with the `paste` event.
    pending_paste: Option<Keystroke>,
    cursor: (f32, f32),
}

struct WindowState {
    canvas: HtmlCanvasElement,
    input: HtmlTextAreaElement,
    mirror: MirrorDom,
    size: (u32, u32),
    scale: f32,
    redraw: bool,
    cursor: CursorIcon,
    text_input: Option<Option<Rect>>,
    title: String,
}

struct Inner {
    app: Box<dyn App>,
    platform: WebPlatform,
    gpu: (Renderer, WindowSurface),
    win: WindowState,
    keys: KeyState,
    start_ms: f64,
    frame_scheduled: bool,
    timer: Option<i32>,
    frames: u64,
    me: Weak<RefCell<Inner>>,
}

fn window() -> web_sys::Window {
    web_sys::window().expect("a window")
}

impl Inner {
    fn now(&self) -> f64 {
        window().performance().map_or(0.0, |p| (p.now() - self.start_ms) / 1000.0)
    }

    /// Makes sure a frame or a timer is pending when the app wants one.
    fn schedule(&mut self) {
        let now = self.now();
        let wanted = self.win.redraw || self.app.needs_frame(now);
        if wanted {
            if !self.frame_scheduled
                && let Some(me) = self.me.upgrade()
            {
                self.frame_scheduled = true;
                let callback = Closure::once_into_js(move || frame(&me));
                let _ = window().request_animation_frame(callback.unchecked_ref());
            }
            return;
        }
        if let Some(t) = self.app.next_frame_at()
            && self.timer.is_none()
            && let Some(me) = self.me.upgrade()
        {
            let ms = ((t - now) * 1000.0).max(0.0).ceil() as i32;
            let callback = Closure::once_into_js(move || {
                if let Ok(mut i) = me.try_borrow_mut() {
                    i.timer = None;
                    i.win.redraw = true;
                    i.schedule();
                }
            });
            self.timer =
                window().set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), ms).ok();
        }
    }

    /// Resizes the canvas and the surface when the page's size or the pixel ratio changed.
    fn sync_size(&mut self) -> Option<Event> {
        let scale = window().device_pixel_ratio() as f32;
        let canvas = &self.win.canvas;
        let size = (
            ((canvas.client_width() as f32 * scale).round() as u32).max(1),
            ((canvas.client_height() as f32 * scale).round() as u32).max(1),
        );
        if size == self.win.size && scale == self.win.scale {
            return None;
        }
        canvas.set_width(size.0);
        canvas.set_height(size.1);
        self.gpu.0.resize(&mut self.gpu.1, size.0, size.1);
        self.win.size = size;
        self.win.scale = scale;
        Some(Event::Resized { width: size.0, height: size.1, scale })
    }

    fn run_frame(&mut self) {
        self.frame_scheduled = false;
        self.win.redraw = false;
        let resized = self.sync_size();
        let now = self.now();
        {
            let mut w = WebWindow(&mut self.win);
            let mut cx = Context { platform: &mut self.platform, window: &mut w, now };
            if let Some(e) = resized {
                self.app.event(&mut cx, e);
            }
            self.app.frame(&mut cx);
        }
        let (scene, clear) = self.app.scene();
        if let Err(e) = self.gpu.0.render(&mut self.gpu.1, scene, self.win.scale, clear) {
            log::error!("{e}");
        }
        {
            let tree = &*self.app;
            WebWindow(&mut self.win).update_accessibility(&mut || tree.accessibility());
        }
        let area = self.app.text_input_area();
        if self.win.text_input != Some(area) {
            self.win.text_input = Some(area);
            WebWindow(&mut self.win).set_text_input(area);
        }
        self.frames += 1;
        let _ = self.win.canvas.set_attribute("data-frames", &self.frames.to_string());
        self.after_event();
    }

    /// Work that follows any event or frame: text the app copied goes to the system clipboard,
    /// and the next frame is arranged.
    fn after_event(&mut self) {
        if let Some(text) = self.platform.page_clipboard().take_dirty() {
            write_system_clipboard(&text);
        }
        self.schedule();
    }

    /// Focuses the input element while the app takes text. Called from pointer events, where the
    /// browser lets a soft keyboard open.
    fn focus_input_if_wanted(&mut self) {
        if self.app.text_input_area().is_some() {
            let active = web_sys::window()
                .and_then(|w| w.document())
                .and_then(|d| d.active_element())
                .is_some_and(|a| a.is_same_node(Some(&self.win.input)));
            if !active {
                let _ = self.win.input.focus();
            }
        }
    }
}

/// Puts text on the system clipboard when the browser allows it (a secure page). Failing is
/// normal: the `copy` event path covers the keyboard shortcut.
fn write_system_clipboard(text: &str) {
    let navigator = window().navigator();
    let clipboard = navigator.clipboard();
    let promise = clipboard.write_text(text);
    wasm_bindgen_futures::spawn_local(async move {
        let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
    });
}

fn frame(rc: &Rc<RefCell<Inner>>) {
    let Ok(mut inner) = rc.try_borrow_mut() else { return };
    inner.run_frame();
}

fn dispatch(rc: &Rc<RefCell<Inner>>, event: Event) {
    let Ok(mut guard) = rc.try_borrow_mut() else { return };
    let inner = &mut *guard;
    let pointer = matches!(event, Event::PointerDown { .. } | Event::PointerUp { .. } | Event::Touch(_));
    let now = inner.now();
    {
        let mut w = WebWindow(&mut inner.win);
        let mut cx = Context { platform: &mut inner.platform, window: &mut w, now };
        inner.app.event(&mut cx, event);
    }
    if pointer {
        inner.focus_input_if_wanted();
    }
    inner.after_event();
}

// ---------------------------------------------------------------------------------------------
// The Window port

struct WebWindow<'a>(&'a mut WindowState);

impl Window for WebWindow<'_> {
    fn size(&self) -> (u32, u32) {
        self.0.size
    }

    fn scale(&self) -> f32 {
        self.0.scale
    }

    fn set_title(&mut self, title: &str) {
        if self.0.title != title {
            self.0.title = title.to_owned();
            if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
                doc.set_title(title);
            }
        }
    }

    fn request_redraw(&mut self) {
        self.0.redraw = true;
    }

    fn set_text_input(&mut self, area: Option<Rect>) {
        let style = self.0.input.style();
        match area {
            Some(r) => {
                let _ = style.set_property("left", &format!("{}px", r.x));
                let _ = style.set_property("top", &format!("{}px", r.y));
                let _ = style.set_property("height", &format!("{}px", r.h.max(1.0)));
                let _ = self.0.input.focus();
            }
            None => {
                let _ = self.0.input.blur();
                self.0.input.set_value("");
            }
        }
    }

    fn client_decorations(&self) -> bool {
        false
    }

    fn is_maximized(&self) -> bool {
        false
    }

    fn drag_window(&mut self) {}

    fn drag_resize(&mut self, _edge: ResizeEdge) {}

    fn minimize(&mut self) {}

    fn toggle_maximize(&mut self) {}

    fn set_cursor(&mut self, cursor: CursorIcon) {
        if self.0.cursor != cursor {
            self.0.cursor = cursor;
            let name = match cursor {
                CursorIcon::Default => "default",
                CursorIcon::ResizeHorizontal => "ew-resize",
                CursorIcon::ResizeVertical => "ns-resize",
                CursorIcon::ResizeNwSe => "nwse-resize",
                CursorIcon::ResizeNeSw => "nesw-resize",
            };
            let _ = self.0.canvas.style().set_property("cursor", name);
        }
    }

    fn exit(&mut self) {}

    fn update_accessibility(&mut self, build: &mut dyn FnMut() -> accesskit::TreeUpdate) {
        let update = build();
        let focus_takes_text = self.0.mirror.apply(&update);
        // Keep the DOM focus where typing goes: the input element for a text field, else the
        // canvas, so the keyboard and a screen reader's focus mode both reach the app.
        let _ = focus_takes_text;
    }
}

// ---------------------------------------------------------------------------------------------
// The mirror in the DOM

struct MirrorDom {
    document: Document,
    root: HtmlElement,
    mirror: Mirror,
    elements: HashMap<u64, HtmlElement>,
    applied: HashMap<u64, Vec<&'static str>>,
}

impl MirrorDom {
    fn new(document: Document, root: HtmlElement) -> MirrorDom {
        MirrorDom { document, root, mirror: Mirror::new(), elements: HashMap::new(), applied: HashMap::new() }
    }

    fn element(&mut self, id: u64) -> HtmlElement {
        if let Some(e) = self.elements.get(&id) {
            return e.clone();
        }
        let el: HtmlElement = self.document.create_element("div").expect("create an element").unchecked_into();
        let _ = el.set_attribute("id", &format!("taco-a-{id}"));
        let _ = el.set_attribute("data-nid", &id.to_string());
        self.elements.insert(id, el.clone());
        el
    }

    /// Applies a tree update; true when the focused node takes text.
    fn apply(&mut self, update: &accesskit::TreeUpdate) -> bool {
        for op in self.mirror.apply(update) {
            match op {
                Op::Upsert { id, spec } => {
                    let el = self.element(id);
                    if spec.role.is_empty() {
                        let _ = el.remove_attribute("role");
                    } else {
                        let _ = el.set_attribute("role", spec.role);
                    }
                    for name in self.applied.remove(&id).unwrap_or_default() {
                        if !spec.attrs.contains_key(name) {
                            let _ = el.remove_attribute(name);
                        }
                    }
                    for (name, value) in &spec.attrs {
                        let _ = el.set_attribute(name, value);
                    }
                    self.applied.insert(id, spec.attrs.keys().copied().collect());
                    if spec.focusable {
                        let _ = el.set_attribute("tabindex", "-1");
                    } else {
                        let _ = el.remove_attribute("tabindex");
                    }
                    el.set_text_content(spec.text.as_deref());
                    if spec.text.is_none() {
                        for child in &spec.children {
                            let c = self.element(*child);
                            let _ = el.append_child(&c);
                        }
                    }
                }
                Op::Remove { id } => {
                    if let Some(el) = self.elements.remove(&id) {
                        el.remove();
                    }
                    self.applied.remove(&id);
                }
                Op::Root(id) => {
                    let el = self.element(id);
                    let _ = self.root.append_child(&el);
                }
                Op::Focus(focus) => {
                    match focus {
                        Some(id) => {
                            let _ = self.root.set_attribute("aria-activedescendant", &format!("taco-a-{id}"));
                        }
                        None => {
                            let _ = self.root.remove_attribute("aria-activedescendant");
                        }
                    };
                }
            }
        }
        self.mirror.focus_takes_text()
    }
}

// ---------------------------------------------------------------------------------------------
// Listeners

fn listen<E: wasm_bindgen::convert::FromWasmAbi + 'static>(
    target: &web_sys::EventTarget,
    name: &str,
    mut handler: impl FnMut(E) + 'static,
) {
    let closure = Closure::<dyn FnMut(E)>::new(move |e| handler(e));
    let _ = target.add_event_listener_with_callback(name, closure.as_ref().unchecked_ref());
    closure.forget();
}

/// Like [`listen`], for events the handler may cancel (wheel, touch): the browser treats those
/// listeners as passive unless asked otherwise.
fn listen_active<E: wasm_bindgen::convert::FromWasmAbi + 'static>(
    target: &web_sys::EventTarget,
    name: &str,
    mut handler: impl FnMut(E) + 'static,
) {
    let closure = Closure::<dyn FnMut(E)>::new(move |e| handler(e));
    let options = web_sys::AddEventListenerOptions::new();
    options.set_passive(false);
    let _ = target.add_event_listener_with_callback_and_add_event_listener_options(
        name,
        closure.as_ref().unchecked_ref(),
        &options,
    );
    closure.forget();
}

/// Elements of the page that take their own keystrokes (a form), which the host leaves alone.
fn is_native_target(target: Option<web_sys::EventTarget>) -> bool {
    target
        .and_then(|t| t.dyn_into::<Element>().ok())
        .and_then(|e| e.closest("[data-taco-native]").ok().flatten())
        .is_some()
}

fn mods_of(e: &web_sys::MouseEvent) -> Modifiers {
    Modifiers { ctrl: e.ctrl_key(), shift: e.shift_key(), alt: e.alt_key(), meta: e.meta_key() }
}

fn button_of(e: &web_sys::MouseEvent) -> Option<Button> {
    match e.button() {
        0 => Some(Button::Primary),
        1 => Some(Button::Middle),
        2 => Some(Button::Secondary),
        _ => None,
    }
}

fn local_xy(canvas: &HtmlCanvasElement, e: &web_sys::MouseEvent) -> (f32, f32) {
    let r = canvas.get_bounding_client_rect();
    (e.client_x() as f32 - r.left() as f32, e.client_y() as f32 - r.top() as f32)
}

fn listen_all(
    rc: &Rc<RefCell<Inner>>,
    window: &web_sys::Window,
    document: &Document,
    canvas: &HtmlCanvasElement,
    input: &HtmlTextAreaElement,
    mirror_root: &HtmlElement,
) {
    // Resize and pixel ratio (browser zoom fires `resize`).
    {
        let rc = rc.clone();
        listen::<web_sys::Event>(window, "resize", move |_| {
            if let Ok(mut i) = rc.try_borrow_mut() {
                i.win.redraw = true;
                i.schedule();
            }
        });
    }
    // Focus and visibility: the session takes a snapshot when the page goes away (spec 6).
    {
        let rc2 = rc.clone();
        listen::<web_sys::Event>(window, "blur", move |_| {
            dispatch(&rc2, Event::FocusChanged(false));
            dispatch(&rc2, Event::Lifecycle(Lifecycle::Paused));
        });
        let rc2 = rc.clone();
        listen::<web_sys::Event>(window, "focus", move |_| dispatch(&rc2, Event::FocusChanged(true)));
        let rc2 = rc.clone();
        listen::<web_sys::Event>(document, "visibilitychange", move |_| {
            let hidden = web_sys::window().and_then(|w| w.document()).is_some_and(|d| d.hidden());
            dispatch(&rc2, Event::Lifecycle(if hidden { Lifecycle::Paused } else { Lifecycle::Resumed }));
        });
    }

    // Pointer, touch and wheel on the canvas.
    {
        let (rc2, cv) = (rc.clone(), canvas.clone());
        listen::<PointerEvent>(canvas, "pointerdown", move |e| {
            let (x, y) = local_xy(&cv, &e);
            let _ = cv.set_pointer_capture(e.pointer_id());
            if e.pointer_type() == "touch" {
                dispatch(&rc2, Event::Touch(Touch { id: e.pointer_id() as u64, phase: TouchPhase::Start, x, y }));
                return;
            }
            if let Some(button) = button_of(&e) {
                e.prevent_default();
                dispatch(&rc2, Event::PointerDown { x, y, button, mods: mods_of(&e) });
            }
        });
        let (rc2, cv) = (rc.clone(), canvas.clone());
        listen::<PointerEvent>(canvas, "pointermove", move |e| {
            let (x, y) = local_xy(&cv, &e);
            if e.pointer_type() == "touch" {
                dispatch(&rc2, Event::Touch(Touch { id: e.pointer_id() as u64, phase: TouchPhase::Move, x, y }));
                return;
            }
            if let Ok(mut i) = rc2.try_borrow_mut() {
                i.keys.cursor = (x, y);
            }
            dispatch(&rc2, Event::PointerMove { x, y, mods: mods_of(&e) });
        });
        for name in ["pointerup", "pointercancel"] {
            let (rc2, cv) = (rc.clone(), canvas.clone());
            listen::<PointerEvent>(canvas, name, move |e| {
                let (x, y) = local_xy(&cv, &e);
                let _ = cv.release_pointer_capture(e.pointer_id());
                if e.pointer_type() == "touch" {
                    let phase = if e.type_() == "pointercancel" { TouchPhase::Cancel } else { TouchPhase::End };
                    dispatch(&rc2, Event::Touch(Touch { id: e.pointer_id() as u64, phase, x, y }));
                    return;
                }
                if let Some(button) = button_of(&e) {
                    dispatch(&rc2, Event::PointerUp { x, y, button, mods: mods_of(&e) });
                }
            });
        }
        let rc2 = rc.clone();
        listen::<PointerEvent>(canvas, "pointerleave", move |e| {
            if e.pointer_type() != "touch" {
                dispatch(&rc2, Event::PointerLeft);
            }
        });
        listen::<web_sys::Event>(canvas, "contextmenu", |e| e.prevent_default());
        let (rc2, cv) = (rc.clone(), canvas.clone());
        listen_active::<WheelEvent>(canvas, "wheel", move |e| {
            e.prevent_default();
            let (x, y) = local_xy(&cv, &e);
            let unit = match e.delta_mode() {
                1 => 48.0,
                2 => cv.client_height() as f64,
                _ => 1.0,
            };
            dispatch(&rc2, Event::Scroll { x, y, dx: (e.delta_x() * unit) as f32, dy: (e.delta_y() * unit) as f32 });
        });
    }

    // The keyboard, on the document so it works whatever has the focus.
    {
        let rc2 = rc.clone();
        listen_active::<KeyboardEvent>(document, "keydown", move |e| {
            if is_native_target(e.target()) {
                return;
            }
            let composing = rc2.try_borrow().is_ok_and(|i| i.keys.composing);
            if composing || e.is_composing() || e.key_code() == 229 {
                return;
            }
            let fields = KeyFields {
                key: &e.key(),
                code: &e.code(),
                ctrl: e.ctrl_key(),
                shift: e.shift_key(),
                alt: e.alt_key(),
                meta: e.meta_key(),
                alt_graph: e.get_modifier_state("AltGraph"),
            };
            match keys::classify(&fields) {
                KeyAction::Ignore => {}
                KeyAction::Paste(keystroke) => {
                    // The text comes with the `paste` event; the keystroke follows it.
                    if let Ok(mut i) = rc2.try_borrow_mut() {
                        i.keys.pending_paste = Some(keystroke);
                    }
                }
                KeyAction::Send { keystroke, text, prevent_default } => {
                    if prevent_default {
                        e.prevent_default();
                    }
                    dispatch(&rc2, keys::to_event(keystroke, text));
                }
            }
        });
    }

    // Text that does not come from a key the keymap knows: IME composition and soft keyboards.
    {
        let rc2 = rc.clone();
        let el = input.clone();
        listen::<CompositionEvent>(input, "compositionstart", move |_| {
            if let Ok(mut i) = rc2.try_borrow_mut() {
                i.keys.composing = true;
            }
            let _ = &el;
        });
        let rc2 = rc.clone();
        listen::<CompositionEvent>(input, "compositionupdate", move |e| {
            dispatch(&rc2, Event::Text(TextInput::Preedit(e.data().unwrap_or_default())));
        });
        let (rc2, el) = (rc.clone(), input.clone());
        listen::<CompositionEvent>(input, "compositionend", move |e| {
            if let Ok(mut i) = rc2.try_borrow_mut() {
                i.keys.composing = false;
            }
            dispatch(&rc2, Event::Text(TextInput::Preedit(String::new())));
            let text = e.data().unwrap_or_default();
            if !text.is_empty() {
                dispatch(&rc2, Event::Text(TextInput::Insert(text)));
            }
            el.set_value("");
        });
        let (rc2, el) = (rc.clone(), input.clone());
        listen_active::<InputEvent>(input, "beforeinput", move |e| {
            if e.is_composing() {
                return;
            }
            let kind = e.input_type();
            let event = match kind.as_str() {
                "insertText" | "insertReplacementText" => {
                    e.data().filter(|d| !d.is_empty()).map(|d| Event::Text(TextInput::Insert(d)))
                }
                "insertLineBreak" | "insertParagraph" => {
                    Some(keys::to_event(Keystroke::new("enter", Modifiers::NONE), None))
                }
                "deleteContentBackward" => Some(keys::to_event(Keystroke::new("backspace", Modifiers::NONE), None)),
                "deleteContentForward" => Some(keys::to_event(Keystroke::new("delete", Modifiers::NONE), None)),
                _ => None,
            };
            if let Some(event) = event {
                e.prevent_default();
                dispatch(&rc2, event);
                el.set_value("");
            }
        });
    }

    // Clipboard: the page can only touch the system clipboard inside these events.
    {
        let rc2 = rc.clone();
        listen_active::<ClipboardEvent>(document, "paste", move |e| {
            if is_native_target(e.target()) {
                return;
            }
            e.prevent_default();
            let text = e.clipboard_data().and_then(|d| d.get_data("text/plain").ok()).unwrap_or_default();
            let keystroke = {
                let Ok(mut i) = rc2.try_borrow_mut() else { return };
                i.platform.page_clipboard().load(text);
                i.keys.pending_paste.take().unwrap_or_else(|| {
                    Keystroke::new("v", Modifiers { ctrl: true, shift: false, alt: false, meta: false })
                })
            };
            dispatch(&rc2, keys::to_event(keystroke, None));
        });
        for name in ["copy", "cut"] {
            let rc2 = rc.clone();
            listen_active::<ClipboardEvent>(document, name, move |e| {
                if is_native_target(e.target()) {
                    return;
                }
                let Ok(mut i) = rc2.try_borrow_mut() else { return };
                let text = taco_platform::Clipboard::get_text(i.platform.page_clipboard()).unwrap_or_default();
                if let Some(data) = e.clipboard_data() {
                    let _ = data.set_data("text/plain", &text);
                    e.prevent_default();
                }
                let _ = i.platform.page_clipboard().take_dirty();
            });
        }
    }

    // A screen reader acting on the mirror: a click or a focus request on an element.
    {
        let rc2 = rc.clone();
        listen::<web_sys::Event>(mirror_root, "click", move |e| {
            if let Some(id) = node_of(&e) {
                dispatch(&rc2, accessibility_request(accesskit::Action::Click, id));
            }
        });
        let rc2 = rc.clone();
        listen::<web_sys::Event>(mirror_root, "focusin", move |e| {
            if let Some(id) = node_of(&e) {
                dispatch(&rc2, accessibility_request(accesskit::Action::Focus, id));
            }
        });
    }
}

fn node_of(e: &web_sys::Event) -> Option<u64> {
    let target: Element = e.target()?.dyn_into().ok()?;
    let host = target.closest("[data-nid]").ok().flatten()?;
    host.get_attribute("data-nid")?.parse().ok()
}

fn accessibility_request(action: accesskit::Action, id: u64) -> Event {
    Event::Accessibility(accesskit::ActionRequest {
        action,
        target_tree: accesskit::TreeId::ROOT,
        target_node: accesskit::NodeId(id),
        data: None,
    })
}
