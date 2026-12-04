use taco_render::{Color, Rect, Scene};
use taco_ui::{
    Button, Cx, Element, Entity, ImeState, ImeWindow, RustacoEditor, TextInput, Ui, WindowChrome, WindowRequest,
};

use crate::{App, Context, CursorIcon, Event, ImeClient, ImeTarget, Lifecycle, Platform, ResizeEdge, Window};

/// How far from the border of a window without a system frame a press resizes it, in logical
/// pixels.
const RESIZE_BAND: f32 = 5.0;

type View = Box<dyn FnMut(&mut Cx) -> Element>;
type EditorFinder = Box<dyn FnMut(&mut Cx) -> Option<Entity<RustacoEditor>>>;
type LifecycleHook = Box<dyn FnMut(Lifecycle)>;
type ServicesHook = Box<dyn FnMut(&mut Cx, &mut dyn Platform)>;
type SaveHook = Box<dyn FnMut(&mut Cx, SaveMoment)>;

/// A moment at which an app that saves on its own should write what it has: the window lost
/// the focus (or the app went to the background), or the window is about to close.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveMoment {
    Paused,
    Closing,
}

/// The [`App`] that feeds a `taco_ui::Ui`: it turns normalized events into calls on the UI and
/// builds a frame from the view function. It has no window and no GPU, so tests drive it with
/// synthetic events against [`crate::headless`].
pub struct UiShell {
    pub ui: Ui,
    view: View,
    editor: Option<EditorFinder>,
    on_lifecycle: Option<LifecycleHook>,
    services: Option<ServicesHook>,
    on_save: Option<SaveHook>,
    /// How many copies the UI had made when the system clipboard was last written.
    clipboard_writes: u64,
    /// The cursor the window shows now, so it is set only when it changes.
    cursor: CursorIcon,
}

impl UiShell {
    pub fn new(ui: Ui, view: impl FnMut(&mut Cx) -> Element + 'static) -> UiShell {
        UiShell {
            ui,
            view: Box::new(view),
            editor: None,
            on_lifecycle: None,
            services: None,
            on_save: None,
            clipboard_writes: 0,
            cursor: CursorIcon::Default,
        }
    }

    /// How to find the Rustaco text area that has keyboard focus, so a soft keyboard that keeps
    /// its own copy of the text can be kept in step with it.
    pub fn with_editor_finder(
        mut self,
        finder: impl FnMut(&mut Cx) -> Option<Entity<RustacoEditor>> + 'static,
    ) -> UiShell {
        self.editor = Some(Box::new(finder));
        self
    }

    /// Called for every lifecycle change. `Lifecycle::Paused` is the moment to ask the session
    /// for a snapshot.
    pub fn with_lifecycle_hook(mut self, hook: impl FnMut(Lifecycle) + 'static) -> UiShell {
        self.on_lifecycle = Some(Box::new(hook));
        self
    }

    /// Called at the start of every frame with the platform: where the app does what needs a
    /// platform service (watching files, running a program) and picks up what they delivered.
    pub fn with_services(mut self, hook: impl FnMut(&mut Cx, &mut dyn Platform) + 'static) -> UiShell {
        self.services = Some(Box::new(hook));
        self
    }

    /// Called, with the UI's context, when the window loses the focus or is about to close; the
    /// app saves its unsaved files there.
    pub fn with_save_hook(mut self, hook: impl FnMut(&mut Cx, SaveMoment) + 'static) -> UiShell {
        self.on_save = Some(Box::new(hook));
        self
    }

    fn save_now(&mut self, moment: SaveMoment) {
        if let Some(hook) = &mut self.on_save {
            hook(&mut self.ui.cx, moment);
        }
    }

    /// Tells the UI how the window is framed, so it draws the title bar only when the system
    /// does not.
    fn sync_chrome(&mut self, window: &dyn Window) {
        self.ui.cx.set_chrome(WindowChrome {
            client_decorations: window.client_decorations(),
            maximized: window.is_maximized(),
            corner_radius: window.corner_radius(),
        });
    }

    /// The border of a frameless window that resizes it, under the pointer at (`x`, `y`).
    fn edge_at(window: &dyn Window, x: f32, y: f32) -> Option<ResizeEdge> {
        if !window.client_decorations() || window.is_maximized() {
            return None;
        }
        let (w, h) = window.size();
        let scale = window.scale();
        ResizeEdge::at(x, y, w as f32 / scale, h as f32 / scale, RESIZE_BAND)
    }

    fn show_cursor(&mut self, window: &mut dyn Window, cursor: CursorIcon) {
        if self.cursor != cursor {
            self.cursor = cursor;
            window.set_cursor(cursor);
        }
    }

    /// Carries out what the app asked of the window during the event.
    fn carry_out_window_requests(&mut self, window: &mut dyn Window) {
        for request in self.ui.cx.take_window_requests() {
            match request {
                WindowRequest::Minimize => window.minimize(),
                WindowRequest::ToggleMaximize => window.toggle_maximize(),
                WindowRequest::Drag => window.drag_window(),
                WindowRequest::Close => {
                    self.save_now(SaveMoment::Closing);
                    window.exit()
                }
            }
        }
    }

    fn focused_editor(&mut self) -> Option<Entity<RustacoEditor>> {
        let finder = self.editor.as_mut()?;
        finder(&mut self.ui.cx)
    }
}

impl App for UiShell {
    fn event(&mut self, cx: &mut Context<'_>, event: Event) {
        self.ui.set_time(cx.now);
        self.sync_chrome(&*cx.window);
        // The UI pastes from its own copy of the clipboard, so fill it just before a paste key.
        if let Event::Key { keystroke, .. } = &event
            && is_paste(keystroke)
        {
            match cx.platform.clipboard().get_text() {
                Ok(text) => self.ui.cx.load_clipboard(text),
                Err(e) => log::warn!("clipboard: {e}"),
            }
        }
        let press_or_release = matches!(event, Event::PointerDown { .. } | Event::PointerUp { .. });
        match event {
            Event::Resized { .. } => cx.window.request_redraw(),
            Event::CloseRequested => {
                self.save_now(SaveMoment::Closing);
                cx.window.exit()
            }
            Event::Key { keystroke, text } => {
                self.ui.key_down(&keystroke, text.as_deref());
            }
            Event::Text(input) => {
                self.ui.text_input(&input);
            }
            Event::PointerMove { x, y, mods } => {
                let edge = Self::edge_at(&*cx.window, x, y);
                self.ui.pointer_move(x, y, mods, false);
                let cursor = edge.map_or_else(|| ui_cursor(self.ui.cursor()), ResizeEdge::cursor);
                self.show_cursor(&mut *cx.window, cursor);
            }
            Event::PointerDown { x, y, button, mods } => match Self::edge_at(&*cx.window, x, y) {
                // A press on the border of a frameless window resizes it and goes no further.
                Some(edge) if button == Button::Primary => cx.window.drag_resize(edge),
                _ => self.ui.pointer_down(x, y, button, mods, false),
            },
            Event::PointerUp { x, y, button, mods } => self.ui.pointer_up(x, y, button, mods, false),
            Event::PointerLeft => self.ui.pointer_left(),
            Event::Scroll { x, y, dx, dy } => self.ui.scroll(x, y, dx, dy),
            Event::Touch(t) => self.ui.touch(t),
            Event::FocusChanged(_) => {}
            Event::Insets(i) => self.ui.set_insets(i.top, i.right, i.bottom, i.left),
            Event::Lifecycle(l) => {
                if l == Lifecycle::Paused {
                    self.save_now(SaveMoment::Paused);
                }
                if let Some(hook) = &mut self.on_lifecycle {
                    hook(l);
                }
            }
            Event::Accessibility(request) => {
                self.ui.accessibility_action(&request);
            }
        }
        // A press or a release changes who holds the pointer: a grab turns into grabbing and back.
        if press_or_release {
            let cursor = ui_cursor(self.ui.cursor());
            self.show_cursor(&mut *cx.window, cursor);
        }
        self.carry_out_window_requests(&mut *cx.window);
        self.sync_chrome(&*cx.window);
        let writes = self.ui.cx.clipboard_writes();
        if writes != self.clipboard_writes {
            self.clipboard_writes = writes;
            if let Err(e) = cx.platform.clipboard().set_text(self.ui.cx.clipboard()) {
                log::warn!("clipboard: {e}");
            }
        }
        if self.ui.needs_frame() {
            cx.window.request_redraw();
        }
    }

    fn frame(&mut self, cx: &mut Context<'_>) {
        self.ui.set_time(cx.now);
        self.sync_chrome(&*cx.window);
        if let Some(hook) = &mut self.services {
            hook(&mut self.ui.cx, &mut *cx.platform);
        }
        let (w, h) = cx.window.size();
        let scale = cx.window.scale();
        self.ui.set_viewport(w as f32 / scale, h as f32 / scale, scale);
        let view = &mut self.view;
        self.ui.frame(cx.now, &mut |c| view(c));
    }

    fn scene(&self) -> (&Scene, Color) {
        (self.ui.scene(), self.ui.clear_color())
    }

    fn needs_frame(&self, now: f64) -> bool {
        // `set_time` needs `&mut`, and the answer depends on the clock, so compare it here.
        self.ui.needs_frame() || self.ui.next_frame_at().is_some_and(|t| t <= now)
    }

    fn next_frame_at(&self) -> Option<f64> {
        self.ui.next_frame_at()
    }

    fn text_input_area(&self) -> Option<Rect> {
        if !self.ui.wants_text_input() {
            return None;
        }
        Some(self.ui.text_cursor_rect().unwrap_or(Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 }))
    }

    fn accessibility(&self) -> accesskit::TreeUpdate {
        self.ui.accessibility_update()
    }

    fn ime(&mut self) -> &mut dyn ImeClient {
        self
    }
}

impl ImeClient for UiShell {
    fn ime_target(&mut self) -> ImeTarget {
        if self.focused_editor().is_some() {
            ImeTarget::Editor
        } else if self.ui.wants_text_input() {
            ImeTarget::Field
        } else {
            ImeTarget::None
        }
    }

    fn ime_window(&mut self) -> Option<ImeWindow> {
        let editor = self.focused_editor()?;
        Some(self.ui.cx.read(&editor, |e| e.ime_window()))
    }

    fn ime_apply(&mut self, window: &ImeWindow, read: &ImeState) {
        if let Some(editor) = self.focused_editor() {
            self.ui.cx.update(&editor, |e, _| {
                e.ime_apply(window, read);
            });
        }
    }

    fn text_input(&mut self, input: TextInput) {
        self.ui.text_input(&input);
    }
}

/// Ctrl+V, Cmd+V (any with Shift, which the terminal uses) and Shift+Insert.
fn is_paste(k: &taco_ui::Keystroke) -> bool {
    (k.key == "v" && (k.mods.ctrl || k.mods.meta)) || (k.key == "insert" && k.mods.shift)
}

/// The cursor an element of the UI asks for, as the window knows it.
fn ui_cursor(cursor: taco_ui::Cursor) -> CursorIcon {
    match cursor {
        taco_ui::Cursor::Default => CursorIcon::Default,
        taco_ui::Cursor::Grab => CursorIcon::Grab,
        taco_ui::Cursor::Grabbing => CursorIcon::Grabbing,
        taco_ui::Cursor::ResizeHorizontal => CursorIcon::ResizeHorizontal,
        taco_ui::Cursor::ResizeVertical => CursorIcon::ResizeVertical,
    }
}
