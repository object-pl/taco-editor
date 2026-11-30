//! Input events in the form the UI takes them. The platform layer (winit today) converts its own
//! events into these, so `taco-ui` does not depend on a windowing crate.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Modifiers {
    pub const NONE: Modifiers = Modifiers { ctrl: false, shift: false, alt: false, meta: false };

    /// The modifier of shortcuts like copy and select all: Ctrl, or Command on macOS.
    pub fn primary(&self) -> bool {
        if cfg!(target_os = "macos") { self.meta } else { self.ctrl }
    }
}

/// A key with modifiers. `key` is lowercase and follows the DOM `key` names Rustaco uses:
/// `"a"`, `"1"`, `"arrowup"`, `"enter"`, `"escape"`, `"tab"`, `"backspace"`, `"delete"`,
/// `"home"`, `"end"`, `"pageup"`, `"pagedown"`, `" "` for space.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Keystroke {
    pub key: String,
    pub mods: Modifiers,
}

impl Keystroke {
    pub fn new(key: &str, mods: Modifiers) -> Keystroke {
        Keystroke { key: key.to_lowercase(), mods }
    }

    /// Parses `"ctrl-shift-p"`, `"mod-a"` (Ctrl, Command on macOS), `"alt-left"`, `"enter"`.
    /// Short names `up down left right space esc` are accepted for the arrow keys, space and
    /// escape.
    pub fn parse(spec: &str) -> Result<Keystroke, String> {
        let mut mods = Modifiers::NONE;
        let mut parts: Vec<&str> = spec.split('-').collect();
        // A trailing "-" names the minus key: "ctrl--".
        let mut key = parts.pop().unwrap_or("");
        if key.is_empty() && !parts.is_empty() {
            key = "-";
            parts.pop();
        }
        for p in parts {
            match p.to_lowercase().as_str() {
                "ctrl" | "control" => mods.ctrl = true,
                "shift" => mods.shift = true,
                "alt" | "option" => mods.alt = true,
                "meta" | "cmd" | "super" | "win" => mods.meta = true,
                "mod" => {
                    if cfg!(target_os = "macos") {
                        mods.meta = true
                    } else {
                        mods.ctrl = true
                    }
                }
                other => return Err(format!("unknown modifier {other:?} in {spec:?}")),
            }
        }
        let key = match key.to_lowercase().as_str() {
            "up" => "arrowup".to_owned(),
            "down" => "arrowdown".to_owned(),
            "left" => "arrowleft".to_owned(),
            "right" => "arrowright".to_owned(),
            "space" => " ".to_owned(),
            "esc" => "escape".to_owned(),
            "" => return Err(format!("no key in {spec:?}")),
            k => k.to_owned(),
        };
        Ok(Keystroke { key, mods })
    }
}

impl fmt::Display for Keystroke {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.mods.ctrl {
            f.write_str("ctrl-")?;
        }
        if self.mods.alt {
            f.write_str("alt-")?;
        }
        if self.mods.shift {
            f.write_str("shift-")?;
        }
        if self.mods.meta {
            f.write_str("meta-")?;
        }
        match self.key.as_str() {
            " " => f.write_str("space"),
            k => f.write_str(k),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Primary,
    Secondary,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerPhase {
    Down,
    Move,
    Up,
}

/// A pointer event: a mouse or a finger. Positions are logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pointer {
    /// In the window.
    pub x: f32,
    pub y: f32,
    /// Relative to the top left of the element that receives the event.
    pub local_x: f32,
    pub local_y: f32,
    pub phase: PointerPhase,
    pub button: Button,
    /// 1 for a single click, 2 for a double click, 3 for a triple click.
    pub clicks: u32,
    pub mods: Modifiers,
    pub touch: bool,
}

/// Text arriving for the focused element: typed characters, the soft keyboard's edits and IME
/// composition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextInput {
    /// Typed or committed text; it replaces the composition in progress.
    Insert(String),
    /// Backspaces (characters) left of the caret, as a soft keyboard reports a correction.
    DeleteLeft(usize),
    /// Composition text so far; empty when it was cancelled.
    Preedit(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPhase {
    Start,
    Move,
    End,
    Cancel,
}

/// One finger. Positions are logical pixels: in the window when given to [`crate::Ui::touch`],
/// relative to the element when given to an `on_touch` handler.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Touch {
    pub id: u64,
    pub phase: TouchPhase,
    pub x: f32,
    pub y: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modifiers_and_short_names() {
        let k = Keystroke::parse("ctrl-shift-Up").unwrap();
        assert_eq!(k.key, "arrowup");
        assert!(k.mods.ctrl && k.mods.shift && !k.mods.alt);
        assert_eq!(Keystroke::parse("space").unwrap().key, " ");
        assert_eq!(Keystroke::parse("ctrl--").unwrap().key, "-");
        assert!(Keystroke::parse("hyper-x").is_err());
    }

    #[test]
    fn display_round_trips() {
        let k = Keystroke::parse("alt-shift-arrowleft").unwrap();
        assert_eq!(Keystroke::parse(&k.to_string()).unwrap(), k);
    }
}
