//! Keys in the notation of the keymap ("ctrl-shift-p", "enter", "-") as the events a browser gets
//! from a US keyboard: `key`, `code`, the Windows virtual key code and the text a press types.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Modifier {
    Alt,
    Control,
    Meta,
    Shift,
}

impl Modifier {
    /// The bit CDP puts in `modifiers`.
    pub fn bit(self) -> u32 {
        match self {
            Modifier::Alt => 1,
            Modifier::Control => 2,
            Modifier::Meta => 4,
            Modifier::Shift => 8,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Modifier::Alt => "Alt",
            Modifier::Control => "Control",
            Modifier::Meta => "Meta",
            Modifier::Shift => "Shift",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Modifier::Alt => "AltLeft",
            Modifier::Control => "ControlLeft",
            Modifier::Meta => "MetaLeft",
            Modifier::Shift => "ShiftLeft",
        }
    }

    pub fn vk(self) -> u32 {
        match self {
            Modifier::Alt => 18,
            Modifier::Control => 17,
            Modifier::Meta => 91,
            Modifier::Shift => 16,
        }
    }

    /// The code point WebDriver uses for the key.
    pub fn webdriver(self) -> &'static str {
        match self {
            Modifier::Alt => "\u{e00a}",
            Modifier::Control => "\u{e009}",
            Modifier::Meta => "\u{e03d}",
            Modifier::Shift => "\u{e008}",
        }
    }
}

/// What one key press is: a name in `KeyboardEvent.key`, its physical `code` and so on.
#[derive(Clone, Debug)]
pub struct Key {
    pub key: String,
    pub code: &'static str,
    pub vk: u32,
    /// What the press types, when it types anything.
    pub text: Option<String>,
    /// The WebDriver value of the key.
    pub webdriver: String,
}

pub struct Chord {
    pub mods: Vec<Modifier>,
    pub key: Key,
}

/// name, key, code, virtual key code, text, WebDriver value
type Named = (&'static str, &'static str, &'static str, u32, Option<&'static str>, &'static str);

const NAMED: &[Named] = &[
    ("enter", "Enter", "Enter", 13, Some("\r"), "\u{e007}"),
    ("escape", "Escape", "Escape", 27, None, "\u{e00c}"),
    ("esc", "Escape", "Escape", 27, None, "\u{e00c}"),
    ("tab", "Tab", "Tab", 9, None, "\u{e004}"),
    ("backspace", "Backspace", "Backspace", 8, None, "\u{e003}"),
    ("delete", "Delete", "Delete", 46, None, "\u{e017}"),
    ("space", " ", "Space", 32, Some(" "), " "),
    (" ", " ", "Space", 32, Some(" "), " "),
    ("arrowup", "ArrowUp", "ArrowUp", 38, None, "\u{e013}"),
    ("up", "ArrowUp", "ArrowUp", 38, None, "\u{e013}"),
    ("arrowdown", "ArrowDown", "ArrowDown", 40, None, "\u{e015}"),
    ("down", "ArrowDown", "ArrowDown", 40, None, "\u{e015}"),
    ("arrowleft", "ArrowLeft", "ArrowLeft", 37, None, "\u{e012}"),
    ("left", "ArrowLeft", "ArrowLeft", 37, None, "\u{e012}"),
    ("arrowright", "ArrowRight", "ArrowRight", 39, None, "\u{e014}"),
    ("right", "ArrowRight", "ArrowRight", 39, None, "\u{e014}"),
    ("home", "Home", "Home", 36, None, "\u{e011}"),
    ("end", "End", "End", 35, None, "\u{e010}"),
    ("pageup", "PageUp", "PageUp", 33, None, "\u{e00e}"),
    ("pagedown", "PageDown", "PageDown", 34, None, "\u{e00f}"),
    ("insert", "Insert", "Insert", 45, None, "\u{e016}"),
];

/// base, shifted, code, virtual key code
const PUNCT: &[(char, char, &str, u32)] = &[
    ('-', '_', "Minus", 189),
    ('=', '+', "Equal", 187),
    ('[', '{', "BracketLeft", 219),
    (']', '}', "BracketRight", 221),
    ('\\', '|', "Backslash", 220),
    (';', ':', "Semicolon", 186),
    ('\'', '"', "Quote", 222),
    (',', '<', "Comma", 188),
    ('.', '>', "Period", 190),
    ('/', '?', "Slash", 191),
    ('`', '~', "Backquote", 192),
];
const DIGIT_SHIFTED: [char; 10] = [')', '!', '@', '#', '$', '%', '^', '&', '*', '('];
const DIGIT_CODES: [&str; 10] =
    ["Digit0", "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9"];
const LETTER_CODES: [&str; 26] = [
    "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK", "KeyL", "KeyM", "KeyN",
    "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT", "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ",
];
const FUNCTION_CODES: [&str; 12] = ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12"];

/// The key a character is on a US keyboard, `None` for a character that has no key there.
pub fn for_char(c: char, shift_held: bool) -> Option<Key> {
    let make = |shown: char, code: &'static str, vk: u32| Key {
        key: shown.to_string(),
        code,
        vk,
        text: Some(shown.to_string()),
        webdriver: shown.to_string(),
    };
    if c.is_ascii_alphabetic() {
        let i = (c.to_ascii_lowercase() as u8 - b'a') as usize;
        let shown = if shift_held { c.to_ascii_uppercase() } else { c };
        return Some(make(shown, LETTER_CODES[i], 65 + i as u32));
    }
    if let Some(d) = c.to_digit(10) {
        let d = d as usize;
        let shown = if shift_held { DIGIT_SHIFTED[d] } else { c };
        return Some(make(shown, DIGIT_CODES[d], 48 + d as u32));
    }
    if let Some(d) = DIGIT_SHIFTED.iter().position(|&s| s == c) {
        return Some(make(c, DIGIT_CODES[d], 48 + d as u32));
    }
    for &(base, shifted, code, vk) in PUNCT {
        if c == base {
            return Some(make(if shift_held { shifted } else { base }, code, vk));
        }
        if c == shifted {
            return Some(make(shifted, code, vk));
        }
    }
    if c == ' ' {
        return Some(make(' ', "Space", 32));
    }
    None
}

/// The key a name of the keymap ("enter", "a", "F5") is.
pub fn named(name: &str, shift_held: bool) -> Key {
    let lower = name.to_lowercase();
    if let Some(&(_, key, code, vk, text, wd)) = NAMED.iter().find(|n| n.0 == lower) {
        return Key { key: key.into(), code, vk, text: text.map(str::to_owned), webdriver: wd.into() };
    }
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next())
        && let Some(k) = for_char(c, shift_held)
    {
        return k;
    }
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=12).contains(n)) {
        let wd = char::from_u32(0xe030 + n - 1).map(String::from).unwrap_or_default();
        return Key {
            key: format!("F{n}"),
            code: FUNCTION_CODES[n as usize - 1],
            vk: 111 + n,
            text: None,
            webdriver: wd,
        };
    }
    Key { key: name.into(), code: "Unidentified", vk: 0, text: None, webdriver: name.into() }
}

fn modifier(name: &str) -> Option<Modifier> {
    match name.to_lowercase().as_str() {
        "ctrl" | "mod" | "control" => Some(Modifier::Control),
        "shift" => Some(Modifier::Shift),
        "alt" => Some(Modifier::Alt),
        "meta" => Some(Modifier::Meta),
        _ => None,
    }
}

/// "ctrl-shift-p" in the keymap's notation: the modifiers to hold and the key to press.
pub fn chord(keys: &str) -> Chord {
    let (head, key_name) = if keys == "-" {
        ("", "-")
    } else if keys.len() > 1 && keys.ends_with('-') {
        (&keys[..keys.len() - 1], "-")
    } else {
        match keys.rfind('-') {
            Some(i) if i > 0 => (&keys[..i], &keys[i + 1..]),
            _ => ("", keys),
        }
    };
    let mods: Vec<Modifier> = head.split('-').filter(|p| !p.is_empty()).filter_map(modifier).collect();
    let shift = mods.contains(&Modifier::Shift);
    Chord { mods, key: named(key_name, shift) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords() {
        let c = chord("ctrl-shift-p");
        assert_eq!(c.mods, [Modifier::Control, Modifier::Shift]);
        assert_eq!((c.key.key.as_str(), c.key.code), ("P", "KeyP"));
        assert_eq!(chord("-").key.code, "Minus");
        let c = chord("ctrl--");
        assert_eq!((c.mods, c.key.code), (vec![Modifier::Control], "Minus"));
        assert_eq!(chord("enter").key.text.as_deref(), Some("\r"));
        assert_eq!(chord("ctrl-s").key.vk, 83);
    }

    #[test]
    fn characters() {
        assert_eq!(for_char('(', false).unwrap().code, "Digit9");
        assert_eq!(for_char('"', false).unwrap().code, "Quote");
        assert!(for_char('ż', false).is_none());
    }
}
