//! The state model: entities owned by a context.
//!
//! An [`Entity<T>`] is a typed handle to a value stored in [`Cx`]. Widgets keep their state
//! (scroll offset, selection, text) in entities, so a view function can be rebuilt every frame
//! from the same state. Reading and updating go through the context, which is passed
//! explicitly to everything; there is no global.
//!
//! Observers are versions, not callbacks (spec 13): every update bumps the entity's version and
//! the context's change counter, and whoever cares compares versions.

use std::any::Any;
use std::marker::PhantomData;

use std::collections::HashMap;

use taco_render::{Rect, TextSystem};

use crate::element::Id;
use crate::theme::{Settings, Theme};

/// What the app asks of its window; the platform shell carries it out after the event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowRequest {
    Minimize,
    ToggleMaximize,
    /// The pointer went down on a title bar area: the system moves the window.
    Drag,
    Close,
}

/// What the host says about the frame of its window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WindowChrome {
    /// The app draws the title bar and the window buttons itself.
    pub client_decorations: bool,
    pub maximized: bool,
    /// The radius in logical px of the rounded corners the system gives the window (Windows 11: 8 px,
    /// 4 px for a small preference), 0 when it has none. See [`WindowChrome::outer_radius`].
    pub corner_radius: f32,
}

impl WindowChrome {
    /// How far the corners of the content lie inside the corners of the window: the content has 4 px of
    /// padding, and the radius of its outermost corners is the window's less this.
    pub const CORNER_INSET: f32 = 2.0;

    /// The radius of the outermost corners of the content (the top bar, the rail, the card in the bottom
    /// right corner), 0 for a window that is maximized, has a system frame or is not rounded.
    pub fn outer_radius(&self) -> f32 {
        if self.client_decorations && !self.maximized && self.corner_radius > 0.0 {
            (self.corner_radius - Self::CORNER_INSET).max(0.0)
        } else {
            0.0
        }
    }
}

/// A handle to a value of type `T` in a [`Cx`]. Cloning copies the handle, not the value.
pub struct Entity<T> {
    index: usize,
    _marker: PhantomData<fn() -> T>,
}

impl<T> Clone for Entity<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Entity<T> {}

impl<T> std::fmt::Debug for Entity<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Entity#{}", self.index)
    }
}

impl<T> PartialEq for Entity<T> {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index
    }
}

struct Slot {
    /// `None` while the value is lent to an `update` closure, or after `remove`.
    value: Option<Box<dyn Any>>,
    version: u64,
    removed: bool,
}

/// Everything a view function or an event handler may touch: entities, the text system, the
/// theme and settings, the clock and requests to the UI (focus, a new frame).
pub struct Cx {
    slots: Vec<Slot>,
    changes: u64,
    pub text: TextSystem,
    pub theme: Theme,
    pub settings: Settings,
    /// Physical pixels per logical pixel of the window, for drawing lines one device pixel wide.
    pub scale: f32,
    now: f64,
    focus_request: Option<Id>,
    focus_in_request: Option<Id>,
    /// The ids of the elements from the root to the focused one, from the last frame.
    focus_chain: Vec<Id>,
    frame_at: Option<f64>,
    rects: HashMap<Id, Rect>,
    focused: Option<Id>,
    /// The app's copy of the text clipboard. The platform shell loads the system clipboard into
    /// it before a paste and writes it back after a copy (see `set_clipboard`).
    clipboard: String,
    clipboard_writes: u64,
    chrome: WindowChrome,
    window_requests: Vec<WindowRequest>,
}

impl Cx {
    pub fn new(theme: Theme) -> Cx {
        Cx {
            slots: Vec::new(),
            changes: 0,
            text: TextSystem::new(),
            theme,
            settings: Settings::default(),
            scale: 1.0,
            now: 0.0,
            focus_request: None,
            focus_in_request: None,
            focus_chain: Vec::new(),
            frame_at: None,
            rects: HashMap::new(),
            focused: None,
            clipboard: String::new(),
            clipboard_writes: 0,
            chrome: WindowChrome::default(),
            window_requests: Vec::new(),
        }
    }

    /// The frame of the window as the host reported it last.
    pub fn chrome(&self) -> WindowChrome {
        self.chrome
    }

    pub fn set_chrome(&mut self, chrome: WindowChrome) {
        if self.chrome != chrome {
            self.chrome = chrome;
            self.changes += 1;
        }
    }

    /// Asks the host to do something with the window (minimize, drag...).
    pub fn request_window(&mut self, request: WindowRequest) {
        self.window_requests.push(request);
    }

    pub fn take_window_requests(&mut self) -> Vec<WindowRequest> {
        std::mem::take(&mut self.window_requests)
    }

    /// The text a paste inserts.
    pub fn clipboard(&self) -> &str {
        &self.clipboard
    }

    /// A copy or cut by the user: the text goes to the clipboard, and the counter moves so the
    /// shell knows the system clipboard has to follow, even when the text is the same as before.
    pub fn set_clipboard(&mut self, text: String) {
        self.clipboard = text;
        self.clipboard_writes += 1;
    }

    /// How many times the user copied; the shell writes the system clipboard when it changes.
    pub fn clipboard_writes(&self) -> u64 {
        self.clipboard_writes
    }

    /// Fills the clipboard from the system's, without counting as a copy.
    pub fn load_clipboard(&mut self, text: String) {
        self.clipboard = text;
    }

    /// Stores `value` and returns its handle.
    pub fn new_entity<T: 'static>(&mut self, value: T) -> Entity<T> {
        self.slots.push(Slot { value: Some(Box::new(value)), version: 0, removed: false });
        self.changes += 1;
        Entity { index: self.slots.len() - 1, _marker: PhantomData }
    }

    /// Drops the value. The handle must not be used afterwards.
    pub fn remove<T: 'static>(&mut self, entity: Entity<T>) {
        let slot = &mut self.slots[entity.index];
        slot.value = None;
        slot.removed = true;
        self.changes += 1;
    }

    /// Reads an entity. Panics when called for an entity that an `update` further up the call
    /// stack has borrowed.
    pub fn read<T: 'static, R>(&self, entity: &Entity<T>, f: impl FnOnce(&T) -> R) -> R {
        let slot = &self.slots[entity.index];
        let value = slot.value.as_ref().expect("entity is being updated or was removed");
        f(value.downcast_ref::<T>().expect("entity type"))
    }

    /// Changes an entity. The closure also gets the context, so it may read other entities, ask
    /// for focus and so on. The entity's version and the change counter go up.
    pub fn update<T: 'static, R>(&mut self, entity: &Entity<T>, f: impl FnOnce(&mut T, &mut Cx) -> R) -> R {
        let mut value = self.slots[entity.index].value.take().expect("entity is already being updated or was removed");
        let result = f(value.downcast_mut::<T>().expect("entity type"), self);
        let slot = &mut self.slots[entity.index];
        slot.value = Some(value);
        slot.version += 1;
        self.changes += 1;
        result
    }

    /// How many times the entity was updated.
    pub fn version<T: 'static>(&self, entity: &Entity<T>) -> u64 {
        self.slots[entity.index].version
    }

    /// How many entities hold a value (not removed); the memory rule is checked with it.
    pub fn live_entities(&self) -> usize {
        self.slots.iter().filter(|s| !s.removed).count()
    }

    /// Total number of changes to any entity; the UI draws a new frame when this moved.
    pub fn change_count(&self) -> u64 {
        self.changes
    }

    /// Marks something outside the entities as changed (a theme switch, a setting).
    pub fn notify(&mut self) {
        self.changes += 1;
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.changes += 1;
    }

    pub fn set_reduced_motion(&mut self, on: bool) {
        self.settings.reduced_motion = on;
        self.changes += 1;
    }

    /// What the screen readers of this platform need from the text area; the host sets it.
    pub fn set_reader_profile(&mut self, reader: crate::theme::ReaderProfile) {
        self.settings.reader = reader;
        self.changes += 1;
    }

    /// Seconds on the UI clock; set by the UI at the start of every frame.
    pub fn now(&self) -> f64 {
        self.now
    }

    pub(crate) fn set_now(&mut self, now: f64) {
        self.now = now;
    }

    /// Whether the element with this id has keyboard focus.
    pub fn is_focused(&self, id: Id) -> bool {
        self.focused == Some(id)
    }

    /// The id of the element that has keyboard focus, if any.
    pub fn focused_id(&self) -> Option<Id> {
        self.focused
    }

    pub(crate) fn set_focused(&mut self, id: Option<Id>) {
        self.focused = id;
    }

    /// Asks for the element with this id to get keyboard focus after the current event.
    pub fn request_focus(&mut self, id: Id) {
        self.focus_request = Some(id);
        self.changes += 1;
    }

    /// Whether keyboard focus is on the element with this id or inside it (as of the last frame).
    pub fn focus_within(&self, id: Id) -> bool {
        self.focus_chain.contains(&id)
    }

    pub(crate) fn set_focus_chain(&mut self, chain: Vec<Id>) {
        self.focus_chain = chain;
    }

    /// Asks for keyboard focus on the first element that can take it inside the element with this
    /// id, once the next frame has laid it out (a panel that has just been opened).
    pub fn request_focus_in(&mut self, id: Id) {
        self.focus_in_request = Some(id);
        self.changes += 1;
    }

    pub(crate) fn take_focus_in_request(&mut self) -> Option<Id> {
        self.focus_in_request.take()
    }

    pub(crate) fn take_focus_request(&mut self) -> Option<Id> {
        self.focus_request.take()
    }

    /// Asks for a frame at `time` (UI clock seconds) even if nothing changes before then: for a
    /// blinking caret or a running animation. Does nothing under reduced motion for callers that
    /// check [`Settings::reduced_motion`] first.
    pub fn request_frame_at(&mut self, time: f64) {
        self.frame_at = Some(self.frame_at.map_or(time, |t| t.min(time)));
    }

    pub(crate) fn take_frame_request(&mut self) -> Option<f64> {
        self.frame_at.take()
    }

    /// Where the element with this id was laid out in the last frame, in window pixels. A view
    /// function uses it to anchor a popup to an element it built earlier.
    pub fn rect_of(&self, id: Id) -> Option<Rect> {
        self.rects.get(&id).copied()
    }

    /// Replaces the id-to-rectangle map; true when any rectangle differs from the previous one.
    pub(crate) fn set_rects(&mut self, rects: HashMap<Id, Rect>) -> bool {
        let changed = rects != self.rects;
        self.rects = rects;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Counter(u32);

    #[test]
    fn update_changes_the_value_and_bumps_versions() {
        let mut cx = Cx::new(Theme::dark());
        let e = cx.new_entity(Counter(1));
        let before = cx.change_count();
        cx.update(&e, |c, _| c.0 += 4);
        assert_eq!(cx.read(&e, |c| c.0), 5);
        assert_eq!(cx.version(&e), 1);
        assert!(cx.change_count() > before);
    }

    #[test]
    fn an_update_may_read_another_entity() {
        let mut cx = Cx::new(Theme::dark());
        let a = cx.new_entity(Counter(2));
        let b = cx.new_entity(Counter(0));
        cx.update(&b, |bv, cx| bv.0 = cx.read(&a, |av| av.0) * 10);
        assert_eq!(cx.read(&b, |c| c.0), 20);
    }

    #[test]
    #[should_panic(expected = "already being updated")]
    fn updating_an_entity_inside_its_own_update_panics() {
        let mut cx = Cx::new(Theme::dark());
        let a = cx.new_entity(Counter(0));
        cx.update(&a, |_, cx| cx.update(&a, |c, _| c.0 = 1));
    }
}
