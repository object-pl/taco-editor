//! DOM keyboard events into the keystrokes of the keymap. No DOM here: the fields of a
//! `KeyboardEvent` go in as plain values, so the rules are tested natively.

use taco_platform::Event;
use taco_ui::{Keystroke, Modifiers};

/// The fields of a `keydown` that decide what it means.
#[derive(Clone, Debug, Default)]
pub struct KeyFields<'a> {
    /// `KeyboardEvent.key`, the key with the modifiers and the layout applied.
    pub key: &'a str,
    /// `KeyboardEvent.code`, the physical key (`KeyA`, `Digit1`).
    pub code: &'a str,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
    /// AltGr on a layout that types characters with it (Windows reports it as Ctrl and Alt).
    pub alt_graph: bool,
}

/// What the page does with a key.
#[derive(Debug, PartialEq)]
pub enum KeyAction {
    /// Not for the app: a modifier alone, a key the keymap has no name for, or text that arrives
    /// through the input element (IME and soft keyboards report `Process` or `Unidentified`).
    Ignore,
    /// A paste: the text comes with the `paste` event, so the keystroke is sent after it.
    Paste(Keystroke),
    /// The keystroke and the text it types, if any.
    Send { keystroke: Keystroke, text: Option<String>, prevent_default: bool },
}

/// The keymap's name of a named key, or of a character.
pub fn key_name(key: &str) -> Option<String> {
    let named = match key {
        "ArrowUp" => "arrowup",
        "ArrowDown" => "arrowdown",
        "ArrowLeft" => "arrowleft",
        "ArrowRight" => "arrowright",
        "Enter" => "enter",
        "Tab" => "tab",
        " " | "Spacebar" => " ",
        "Backspace" => "backspace",
        "Delete" => "delete",
        "Escape" => "escape",
        "Home" => "home",
        "End" => "end",
        "PageUp" => "pageup",
        "PageDown" => "pagedown",
        "Insert" => "insert",
        "F2" => "f2",
        "F10" => "f10",
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.to_owned());
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_control() => Some(c.to_lowercase().to_string()),
        _ => None,
    }
}

/// The unmodified character of a letter or digit key, for shortcuts: `Ctrl+Shift+P` reports
/// `key` as `P` and Ctrl+1 on some layouts as a symbol.
fn character_of_code(code: &str) -> Option<String> {
    if let Some(letter) = code.strip_prefix("Key")
        && letter.len() == 1
    {
        return Some(letter.to_lowercase());
    }
    code.strip_prefix("Digit").filter(|d| d.len() == 1).map(str::to_owned)
}

fn is_clipboard(name: &str, mods: Modifiers) -> bool {
    (mods.ctrl || mods.meta) && !mods.alt && matches!(name, "c" | "x" | "v")
}

/// Browser keys the page leaves alone so the browser's own tools keep working.
fn is_browser_key(key: &str) -> bool {
    matches!(key, "F5" | "F11" | "F12")
}

pub fn classify(k: &KeyFields<'_>) -> KeyAction {
    if matches!(k.key, "Process" | "Unidentified" | "Dead" | "Control" | "Shift" | "Alt" | "Meta" | "AltGraph") {
        return KeyAction::Ignore;
    }
    // Ctrl and Alt together are AltGr on Windows: the key types its character and no shortcut.
    let altgr = k.alt_graph || (k.ctrl && k.alt && k.key.chars().count() == 1);
    let mods = if altgr {
        Modifiers { ctrl: false, shift: k.shift, alt: false, meta: false }
    } else {
        Modifiers { ctrl: k.ctrl, shift: k.shift, alt: k.alt, meta: k.meta }
    };
    let shortcut = mods.ctrl || mods.meta;
    let name = match (shortcut, character_of_code(k.code)) {
        (true, Some(c)) => Some(c),
        _ => key_name(k.key),
    };
    let Some(name) = name else { return KeyAction::Ignore };
    let keystroke = Keystroke::new(&name, mods);
    if name == "v" && shortcut && !mods.alt {
        return KeyAction::Paste(keystroke);
    }
    if name == "insert" && mods.shift && !shortcut {
        return KeyAction::Paste(keystroke);
    }
    let types = !shortcut && k.key.chars().count() == 1 && !k.key.chars().all(char::is_control);
    let text = types.then(|| k.key.to_owned());
    // Copy and cut also need the browser's own event to fill the system clipboard.
    let prevent_default = !is_clipboard(&name, mods) && !is_browser_key(k.key);
    KeyAction::Send { keystroke, text, prevent_default }
}

/// The event for a keystroke the page decided to send.
pub fn to_event(keystroke: Keystroke, text: Option<String>) -> Event {
    Event::Key { keystroke, text }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields<'a>(key: &'a str, code: &'a str) -> KeyFields<'a> {
        KeyFields { key, code, ..KeyFields::default() }
    }

    #[test]
    fn letters_type_and_name_themselves_in_lower_case() {
        match classify(&fields("a", "KeyA")) {
            KeyAction::Send { keystroke, text, prevent_default } => {
                assert_eq!(keystroke.key, "a");
                assert_eq!(text.as_deref(), Some("a"));
                assert!(prevent_default);
            }
            other => panic!("{other:?}"),
        }
        match classify(&KeyFields { shift: true, ..fields("A", "KeyA") }) {
            KeyAction::Send { keystroke, text, .. } => {
                assert_eq!(keystroke.key, "a");
                assert!(keystroke.mods.shift);
                assert_eq!(text.as_deref(), Some("A"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn shortcuts_use_the_physical_key_and_type_nothing() {
        match classify(&KeyFields { ctrl: true, shift: true, ..fields("P", "KeyP") }) {
            KeyAction::Send { keystroke, text, .. } => {
                assert_eq!((keystroke.key.as_str(), keystroke.mods.ctrl, keystroke.mods.shift), ("p", true, true));
                assert_eq!(text, None);
            }
            other => panic!("{other:?}"),
        }
        match classify(&KeyFields { ctrl: true, ..fields("!", "Digit1") }) {
            KeyAction::Send { keystroke, .. } => assert_eq!(keystroke.key, "1"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn named_keys_are_named_and_unknown_ones_are_left_alone() {
        for (key, name) in
            [("ArrowLeft", "arrowleft"), ("Enter", "enter"), ("Backspace", "backspace"), (" ", " "), ("F2", "f2")]
        {
            match classify(&fields(key, "")) {
                KeyAction::Send { keystroke, .. } => assert_eq!(keystroke.key, name),
                other => panic!("{key}: {other:?}"),
            }
        }
        assert_eq!(classify(&fields("F7", "F7")), KeyAction::Ignore);
        assert_eq!(classify(&fields("Shift", "ShiftLeft")), KeyAction::Ignore);
        assert_eq!(classify(&fields("Process", "")), KeyAction::Ignore);
        assert_eq!(classify(&fields("Unidentified", "")), KeyAction::Ignore);
    }

    #[test]
    fn enter_and_arrows_do_not_type_text() {
        match classify(&fields("Enter", "Enter")) {
            KeyAction::Send { text, .. } => assert_eq!(text, None),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn paste_waits_for_the_paste_event_and_copy_keeps_the_browser_default() {
        assert!(matches!(classify(&KeyFields { ctrl: true, ..fields("v", "KeyV") }), KeyAction::Paste(_)));
        assert!(matches!(classify(&KeyFields { shift: true, ..fields("Insert", "Insert") }), KeyAction::Paste(_)));
        match classify(&KeyFields { ctrl: true, ..fields("c", "KeyC") }) {
            KeyAction::Send { prevent_default, .. } => assert!(!prevent_default),
            other => panic!("{other:?}"),
        }
        match classify(&KeyFields { ctrl: true, ..fields("s", "KeyS") }) {
            KeyAction::Send { prevent_default, .. } => assert!(prevent_default),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn altgr_types_its_character() {
        match classify(&KeyFields { ctrl: true, alt: true, ..fields("ą", "KeyA") }) {
            KeyAction::Send { keystroke, text, .. } => {
                assert!(!keystroke.mods.ctrl && !keystroke.mods.alt);
                assert_eq!(text.as_deref(), Some("ą"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_browsers_own_keys_are_not_swallowed() {
        match classify(&fields("F12", "F12")) {
            KeyAction::Ignore => {}
            KeyAction::Send { prevent_default, .. } => assert!(!prevent_default),
            other => panic!("{other:?}"),
        }
    }
}
