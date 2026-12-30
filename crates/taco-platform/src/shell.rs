use std::cell::RefCell;
use std::rc::Rc;

use taco_render::{Color, Rect, Scene};
use taco_ui::widgets::{MenuItem, MenuState, menu};
use taco_ui::{
    Button, Cx, Element, Entity, Id, ImeState, ImeWindow, Keystroke, RustacoEditor, Side, TextInput, Touch, TouchPhase,
    Ui, WindowChrome, WindowRequest,
};

use crate::{App, Context, CursorIcon, Event, ImeClient, ImeTarget, Lifecycle, Platform, ResizeEdge, Window};

/// How far from the border of a window without a system frame a press resizes it, in logical
/// pixels.
const RESIZE_BAND: f32 = 5.0;

/// How long a finger stays where it is before it counts as a long press, in seconds.
const LONG_PRESS: f64 = 0.5;
/// How far a finger may move and still be holding, in logical pixels.
const HOLD_SLOP: f32 = 10.0;
/// How far under the finger the edit menu opens, so the lifted finger does not land on an item.
const MENU_DROP: f32 = 28.0;

/// A finger that went down and has not moved or lifted yet.
struct Hold {
    id: u64,
    x: f32,
    y: f32,
    at: f64,
}

/// What the edit menu does: the keyboard shortcut of the same name, for a hand without a keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditAction {
    Paste,
    SelectAll,
    Copy,
    Cut,
}

impl EditAction {
    fn keys(self) -> &'static str {
        match self {
            EditAction::Paste => "ctrl-v",
            EditAction::SelectAll => "ctrl-a",
            EditAction::Copy => "ctrl-c",
            EditAction::Cut => "ctrl-x",
        }
    }
}

/// What the menu's buttons tell the shell; the shell has the platform and acts on the next frame.
enum Chosen {
    Dismissed,
    Do(EditAction),
}

/// The menu a long press on a text field or the text area opens (Paste, Select all, Copy, Cut).
/// A touch screen has no key for these, and the soft keyboard may have no clipboard of its own.
struct EditMenu {
    x: f32,
    y: f32,
    state: Entity<MenuState>,
    /// The element that had the focus before the menu took it: the action goes there.
    target: Option<Id>,
}

type View = Box<dyn FnMut(&mut Cx) -> Element>;
type EditorFinder = Box<dyn FnMut(&mut Cx) -> Option<Entity<RustacoEditor>>>;
type LifecycleHook = Box<dyn FnMut(Lifecycle)>;
type ServicesHook = Box<dyn FnMut(&mut Cx, &mut dyn Platform)>;
type PostFrameHook = Box<dyn FnMut(&mut Cx, &mut dyn Platform, f32, bool)>;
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
    post_frame: Option<PostFrameHook>,
    on_save: Option<SaveHook>,
    /// How many copies the UI had made when the system clipboard was last written.
    clipboard_writes: u64,
    /// The cursor the window shows now, so it is set only when it changes.
    cursor: CursorIcon,
    /// The finger that may become a long press.
    hold: Option<Hold>,
    /// A finger whose long press opened the menu: the UI is not told how it ends.
    spent: Option<u64>,
    edit_menu: Option<EditMenu>,
    chosen: Rc<RefCell<Vec<Chosen>>>,
}

impl UiShell {
    pub fn new(ui: Ui, view: impl FnMut(&mut Cx) -> Element + 'static) -> UiShell {
        UiShell {
            ui,
            view: Box::new(view),
            editor: None,
            on_lifecycle: None,
            services: None,
            post_frame: None,
            on_save: None,
            clipboard_writes: 0,
            cursor: CursorIcon::Default,
            hold: None,
            spent: None,
            edit_menu: None,
            chosen: Rc::new(RefCell::new(Vec::new())),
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

    /// Called right after each frame's layout with the platform, display scale, and whether the
    /// shell's own touch edit menu overlay is open (so native child views like webviews can sync
    /// their bounds and hide immediately under overlays).
    pub fn with_post_frame(mut self, hook: impl FnMut(&mut Cx, &mut dyn Platform, f32, bool) + 'static) -> UiShell {
        self.post_frame = Some(Box::new(hook));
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

    /// Writes what the UI copied to the system clipboard.
    fn push_clipboard(&mut self, platform: &mut dyn Platform) {
        let writes = self.ui.cx.clipboard_writes();
        if writes != self.clipboard_writes {
            self.clipboard_writes = writes;
            if let Err(e) = platform.clipboard().set_text(self.ui.cx.clipboard()) {
                log::warn!("clipboard: {e}");
            }
        }
    }

    /// Follows a finger for the long press: it starts when one finger goes down and ends when
    /// that finger moves away, lifts or the system takes it back.
    fn watch_hold(&mut self, t: &Touch, now: f64) {
        match t.phase {
            TouchPhase::Start => {
                if self.hold.is_none() {
                    self.hold = Some(Hold { id: t.id, x: t.x, y: t.y, at: now });
                }
            }
            TouchPhase::Move => {
                if self.hold.as_ref().is_some_and(|h| h.id == t.id && (t.x - h.x).hypot(t.y - h.y) > HOLD_SLOP) {
                    self.hold = None;
                }
            }
            TouchPhase::End | TouchPhase::Cancel => {
                if self.hold.as_ref().is_some_and(|h| h.id == t.id) {
                    self.hold = None;
                }
            }
        }
    }

    /// Every frame, with the platform: opens the edit menu for a long press on text, and carries
    /// out what was chosen in it.
    fn edit_menu_service(&mut self, cx: &mut Context<'_>) {
        if let Some(h) = &self.hold
            && cx.now - h.at >= LONG_PRESS
        {
            let (id, x, y) = (h.id, h.x, h.y);
            self.hold = None;
            if self.edit_menu.is_none() && self.ui.wants_text_input() {
                // The finger is still down: the UI is told the gesture is over, and nothing after.
                self.ui.touch(Touch { id, phase: TouchPhase::Cancel, x, y });
                self.spent = Some(id);
                let state = self.ui.cx.new_entity(MenuState::opened(cx.now));
                self.edit_menu = Some(EditMenu { x, y, state, target: self.ui.focused() });
                self.ui.cx.request_focus(edit_menu_id());
            }
        }
        let chosen: Vec<Chosen> = self.chosen.borrow_mut().drain(..).collect();
        if chosen.is_empty() {
            return;
        }
        // A chosen item closes the menu and then runs: both arrive together.
        if let Some(menu) = self.edit_menu.take() {
            self.ui.cx.remove(menu.state);
            self.ui.set_focus(menu.target);
        }
        for c in chosen {
            let Chosen::Do(action) = c else { continue };
            if action == EditAction::Paste {
                match cx.platform.clipboard().get_text() {
                    Ok(text) => self.ui.cx.load_clipboard(text),
                    Err(e) => log::warn!("clipboard: {e}"),
                }
            }
            if let Ok(keys) = Keystroke::parse(action.keys()) {
                self.ui.key_down(&keys, None);
            }
            self.push_clipboard(&mut *cx.platform);
        }
        cx.window.request_redraw();
    }

    /// The menu as an element, for the frame being built.
    fn edit_menu_element(cx: &mut Cx, menu_state: &EditMenu, chosen: &Rc<RefCell<Vec<Chosen>>>) -> Element {
        let item = |label: &str, action: EditAction| {
            let chosen = chosen.clone();
            MenuItem::new(label, None, move |_| chosen.borrow_mut().push(Chosen::Do(action)))
        };
        let items = vec![
            item("Paste", EditAction::Paste),
            item("Select all", EditAction::SelectAll),
            item("Copy", EditAction::Copy),
            item("Cut", EditAction::Cut),
        ];
        let dismiss: Rc<dyn Fn(&mut Cx)> = {
            let chosen = chosen.clone();
            Rc::new(move |_| chosen.borrow_mut().push(Chosen::Dismissed))
        };
        let anchor = Rect { x: menu_state.x, y: menu_state.y + MENU_DROP, w: 1.0, h: 1.0 };
        menu(cx, edit_menu_id(), "Edit", &menu_state.state, anchor, Side::Below, items, dismiss)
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
            Event::Touch(t) => {
                self.watch_hold(&t, cx.now);
                if self.spent == Some(t.id) {
                    if matches!(t.phase, TouchPhase::End | TouchPhase::Cancel) {
                        self.spent = None;
                    }
                } else {
                    self.ui.touch(t);
                }
            }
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
        self.push_clipboard(&mut *cx.platform);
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
        self.edit_menu_service(cx);
        let (w, h) = cx.window.size();
        let scale = cx.window.scale();
        self.ui.set_viewport(w as f32 / scale, h as f32 / scale, scale);
        let edit_menu_open = self.edit_menu.is_some();
        let (view, menu, chosen) = (&mut self.view, &self.edit_menu, &self.chosen);
        self.ui.frame(cx.now, &mut |c| {
            let root = view(c);
            match menu {
                Some(m) => root.child(Self::edit_menu_element(c, m, chosen)),
                None => root,
            }
        });
        self.push_clipboard(&mut *cx.platform);
        if let Some(hook) = &mut self.post_frame {
            hook(&mut self.ui.cx, &mut *cx.platform, scale, edit_menu_open);
        }
    }

    fn scene(&self) -> (&Scene, Color) {
        (self.ui.scene(), self.ui.clear_color())
    }

    fn needs_frame(&self, now: f64) -> bool {
        // `set_time` needs `&mut`, and the answer depends on the clock, so compare it here.
        self.ui.needs_frame() || self.next_frame_at().is_some_and(|t| t <= now)
    }

    fn next_frame_at(&self) -> Option<f64> {
        // A finger that may become a long press needs a frame when the time is up.
        let hold = self.hold.as_ref().map(|h| h.at + LONG_PRESS);
        match (self.ui.next_frame_at(), hold) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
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
fn edit_menu_id() -> Id {
    Id::new("edit-menu")
}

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
