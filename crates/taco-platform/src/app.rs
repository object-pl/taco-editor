use taco_render::{Color, Rect, Scene};
use taco_ui::{ImeState, ImeWindow, TextInput};

use crate::{Event, Platform};

/// What an app sees during a callback: the platform services and the window.
pub struct Context<'a> {
    pub platform: &'a mut dyn Platform,
    pub window: &'a mut dyn Window,
    /// The UI clock in seconds since the host started.
    pub now: f64,
}

/// One window of the host.
pub trait Window {
    /// The inner size in physical pixels.
    fn size(&self) -> (u32, u32);
    /// Physical pixels per logical pixel.
    fn scale(&self) -> f32;
    fn set_title(&mut self, title: &str);
    fn request_redraw(&mut self);
    /// Asks the system for text input: `Some(area)` shows the soft keyboard and places the IME
    /// candidate window at `area` (logical pixels), `None` hides the keyboard.
    fn set_text_input(&mut self, area: Option<Rect>);
    /// Ends the event loop.
    fn exit(&mut self);
    /// Gives the accessibility adapter a new tree. `build` runs only when an assistive
    /// technology is connected, so a host without one never pays for the tree.
    fn update_accessibility(&mut self, build: &mut dyn FnMut() -> accesskit::TreeUpdate);
}

/// What the soft keyboard types into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImeTarget {
    /// Nothing takes text: no keyboard.
    None,
    /// A single-line field, which has no text window: changes arrive as deletions and inserts.
    Field,
    /// The text area, which keeps a window of its text in step with the keyboard.
    Editor,
}

/// The side of the app a platform keyboard talks to (spec 17.3: the keyboard's copy of the text
/// is read and the difference applied; writing happens only after the document moved).
pub trait ImeClient {
    fn ime_target(&mut self) -> ImeTarget;
    /// The window of the focused text area, `None` unless the target is `Editor`.
    fn ime_window(&mut self) -> Option<ImeWindow>;
    /// Applies what the keyboard changed against `window`.
    fn ime_apply(&mut self, window: &ImeWindow, read: &ImeState);
    fn text_input(&mut self, input: TextInput);
}

/// What the host drives. One implementation feeds a `taco_ui::Ui` ([`crate::UiShell`]).
pub trait App {
    fn event(&mut self, cx: &mut Context<'_>, event: Event);
    /// Builds, lays out and paints a frame.
    fn frame(&mut self, cx: &mut Context<'_>);
    /// What the last frame painted and the colour behind it.
    fn scene(&self) -> (&Scene, Color);
    fn needs_frame(&self, now: f64) -> bool;
    /// When a frame is due even if nothing changes (a blinking caret), in UI clock seconds.
    fn next_frame_at(&self) -> Option<f64>;
    /// `Some(area)` while the focused element takes text (logical pixels).
    fn text_input_area(&self) -> Option<Rect>;
    /// The accessibility tree of the last frame.
    fn accessibility(&self) -> accesskit::TreeUpdate;
    fn ime(&mut self) -> &mut dyn ImeClient;
}
