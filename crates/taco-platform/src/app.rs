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
    /// Whether the app draws the title bar and the window buttons (the system frame is off).
    fn client_decorations(&self) -> bool;
    fn is_maximized(&self) -> bool;
    /// The radius in logical pixels of the rounded corners the system gives the window, 0 when it has
    /// none (the browser, Android, Windows 10, a maximized window). The UI draws the outer corners of its
    /// content to match.
    fn corner_radius(&self) -> f32 {
        0.0
    }
    /// Starts moving the window with the pointer, the way a system title bar does. Call it
    /// while the primary button is down.
    fn drag_window(&mut self);
    /// Starts resizing the window from `edge`, with the primary button down.
    fn drag_resize(&mut self, edge: ResizeEdge);
    fn minimize(&mut self);
    /// Maximizes the window, or restores it when it is maximized.
    fn toggle_maximize(&mut self);
    fn set_cursor(&mut self, cursor: CursorIcon);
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

/// A side or a corner of the window that can be dragged to resize it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeEdge {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

impl ResizeEdge {
    /// The edge a point at (`x`, `y`) in a window of `width` by `height` falls on, within `band`
    /// pixels of the border; `None` inside. All in the same unit.
    pub fn at(x: f32, y: f32, width: f32, height: f32, band: f32) -> Option<ResizeEdge> {
        let (west, east) = (x < band, x >= width - band);
        let (north, south) = (y < band, y >= height - band);
        match (west, east, north, south) {
            (true, _, true, _) => Some(ResizeEdge::NorthWest),
            (_, true, true, _) => Some(ResizeEdge::NorthEast),
            (true, _, _, true) => Some(ResizeEdge::SouthWest),
            (_, true, _, true) => Some(ResizeEdge::SouthEast),
            (true, ..) => Some(ResizeEdge::West),
            (_, true, ..) => Some(ResizeEdge::East),
            (_, _, true, _) => Some(ResizeEdge::North),
            (_, _, _, true) => Some(ResizeEdge::South),
            _ => None,
        }
    }

    pub fn cursor(self) -> CursorIcon {
        match self {
            ResizeEdge::North | ResizeEdge::South => CursorIcon::ResizeVertical,
            ResizeEdge::East | ResizeEdge::West => CursorIcon::ResizeHorizontal,
            ResizeEdge::NorthWest | ResizeEdge::SouthEast => CursorIcon::ResizeNwSe,
            ResizeEdge::NorthEast | ResizeEdge::SouthWest => CursorIcon::ResizeNeSw,
        }
    }
}

/// The mouse cursors the app asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorIcon {
    #[default]
    Default,
    ResizeHorizontal,
    ResizeVertical,
    ResizeNwSe,
    ResizeNeSw,
    Grab,
    Grabbing,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_border_band_names_edges_and_corners() {
        let at = |x, y| ResizeEdge::at(x, y, 100.0, 80.0, 5.0);
        assert_eq!(at(50.0, 40.0), None);
        assert_eq!(at(2.0, 40.0), Some(ResizeEdge::West));
        assert_eq!(at(98.0, 40.0), Some(ResizeEdge::East));
        assert_eq!(at(50.0, 1.0), Some(ResizeEdge::North));
        assert_eq!(at(50.0, 79.0), Some(ResizeEdge::South));
        assert_eq!(at(1.0, 1.0), Some(ResizeEdge::NorthWest));
        assert_eq!(at(99.0, 1.0), Some(ResizeEdge::NorthEast));
        assert_eq!(at(1.0, 79.0), Some(ResizeEdge::SouthWest));
        assert_eq!(at(99.0, 79.0), Some(ResizeEdge::SouthEast));
        assert_eq!(ResizeEdge::NorthWest.cursor(), CursorIcon::ResizeNwSe);
    }
}
