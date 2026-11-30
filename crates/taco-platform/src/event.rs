use taco_ui::{Button, Keystroke, Modifiers, TextInput, Touch};

/// Space the system takes over the window, logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Insets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

/// Where the app is in the life of its process. A snapshot of the session is taken on
/// `Paused` (spec 6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    /// The window can draw.
    Resumed,
    /// The app is going to the background or lost the focus: Android's `onPause` and the loss of
    /// window focus, a minimized desktop window.
    Paused,
    /// The window surface is gone (Android's `onStop` or surface destruction).
    Suspended,
    /// The system asks to give memory back.
    LowMemory,
}

/// Input and system events in the one form the UI takes, whatever the host sent.
#[derive(Clone, Debug)]
pub enum Event {
    /// The window size changed (physical pixels).
    Resized {
        width: u32,
        height: u32,
        scale: f32,
    },
    CloseRequested,
    /// A key went down. `text` is what it types, if anything.
    Key {
        keystroke: Keystroke,
        text: Option<String>,
    },
    /// Text that did not come from a key the keymap knows: soft keyboard, IME.
    Text(TextInput),
    PointerMove {
        x: f32,
        y: f32,
        mods: Modifiers,
    },
    PointerDown {
        x: f32,
        y: f32,
        button: Button,
        mods: Modifiers,
    },
    PointerUp {
        x: f32,
        y: f32,
        button: Button,
        mods: Modifiers,
    },
    PointerLeft,
    Scroll {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    Touch(Touch),
    FocusChanged(bool),
    Insets(Insets),
    Lifecycle(Lifecycle),
    /// A request from an assistive technology (TalkBack, UI Automation).
    Accessibility(accesskit::ActionRequest),
}
