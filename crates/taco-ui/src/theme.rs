//! Colours and measures: the Object Design System dark theme and a high contrast theme
//! (7:1 between text and its background, the level spec 5.1 asks for).
//!
//! Zero border radius and no shadows are rules of the design system, so there is nothing in
//! this struct to configure them.

use taco_render::{Color, TextStyle};

#[derive(Clone, Debug)]
pub struct Theme {
    pub name: &'static str,
    /// Behind everything: the window background the panels sit on.
    pub canvas: Color,
    /// Cards: explorer, bottom panel, bars.
    pub panel: Color,
    /// Neutral paper under editors and other content.
    pub paper: Color,
    /// A step off the panel colour, for inputs and menus.
    pub raised: Color,
    pub line: Color,
    pub line_strong: Color,
    pub text: Color,
    pub text_muted: Color,
    /// Orange: only primary actions use it.
    pub accent: Color,
    pub on_accent: Color,
    /// Focus ring and current-row marker.
    pub focus: Color,
    pub selection: Color,
    pub hover: Color,
    pub error: Color,
    pub scroll_thumb: Color,
    pub high_contrast: bool,
    /// Larger rows and controls for fingers.
    pub touch: bool,
}

impl Theme {
    /// Object Design System, dark.
    pub fn dark() -> Theme {
        let text = Color::hex(0xf1f9f7);
        Theme {
            name: "dark",
            canvas: Color::hex(0x0f2d28),
            panel: Color::hex(0x0c211d),
            paper: Color::hex(0x1e1e1e),
            raised: Color::hex(0x153a34),
            line: Color::rgba(241, 249, 247, 51),
            line_strong: Color::rgba(241, 249, 247, 122),
            text,
            text_muted: Color::rgba(241, 249, 247, 184),
            accent: Color::hex(0xfc9a22),
            on_accent: Color::hex(0x0c211d),
            focus: Color::hex(0x4ab3a2),
            selection: Color::rgba(74, 179, 162, 70),
            hover: Color::rgba(241, 249, 247, 23),
            error: Color::hex(0xff8a7a),
            scroll_thumb: Color::rgba(241, 249, 247, 92),
            high_contrast: false,
            touch: false,
        }
    }

    /// Black and white with strong lines and a yellow focus ring; every text and background pair
    /// is at least 7:1.
    pub fn high_contrast() -> Theme {
        let white = Color::hex(0xffffff);
        Theme {
            name: "high contrast",
            canvas: Color::hex(0x000000),
            panel: Color::hex(0x000000),
            paper: Color::hex(0x000000),
            raised: Color::hex(0x000000),
            line: white,
            line_strong: white,
            text: white,
            text_muted: Color::hex(0xe0e0e0),
            accent: Color::hex(0xffd23f),
            on_accent: Color::hex(0x000000),
            focus: Color::hex(0xffd23f),
            selection: Color::rgba(255, 210, 63, 90),
            hover: Color::rgba(255, 255, 255, 40),
            error: Color::hex(0xffb0a8),
            scroll_thumb: white,
            high_contrast: true,
            touch: false,
        }
    }

    pub fn with_touch(mut self, touch: bool) -> Theme {
        self.touch = touch;
        self
    }

    /// Height of a list, tree or menu row.
    pub fn row_height(&self) -> f32 {
        if self.touch { 36.0 } else { 22.0 }
    }

    /// Height of buttons and fields.
    pub fn control_height(&self) -> f32 {
        if self.touch { 40.0 } else { 28.0 }
    }

    /// Height of panel headers and the tab strip.
    pub fn bar_height(&self) -> f32 {
        if self.touch { 40.0 } else { 32.0 }
    }

    /// Body text of the interface.
    pub fn ui_text(&self) -> TextStyle {
        TextStyle::sans(12.0).line_height(16.0)
    }

    /// Panel titles and small labels: mono, uppercase by the caller.
    pub fn label_text(&self) -> TextStyle {
        TextStyle::mono(11.0).weight(600).line_height(16.0)
    }

    /// Code and values.
    pub fn code_text(&self) -> TextStyle {
        TextStyle::mono(12.5).line_height(20.0)
    }
}

/// What the screen readers of a platform need from the tree of a text area. The default is the
/// plain tree: every line break is a char of its line, and the window is the visible lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReaderProfile {
    /// An invisible char before the line break of each line that has text. Without it the char
    /// after the caret at the end of a line is the break, and NVDA names it ("line feed").
    pub line_end_filler: Option<char>,
    /// How many lines on each side of the caret the text area exposes, instead of the visible
    /// lines and a margin. TalkBack reads the whole text of a text area when the focus lands on
    /// it, so the window is what is read.
    pub caret_window: Option<usize>,
}

impl ReaderProfile {
    /// Windows: NVDA reads the char at the caret, so the filler stands at the end of a line.
    pub const WINDOWS: ReaderProfile = ReaderProfile { line_end_filler: Some('\u{200B}'), caret_window: None };
    /// Android: a short window, three lines on each side of the caret.
    pub const ANDROID: ReaderProfile = ReaderProfile { line_end_filler: None, caret_window: Some(3) };

    /// The profile of the platform this is built for.
    pub fn native() -> ReaderProfile {
        if cfg!(windows) {
            ReaderProfile::WINDOWS
        } else if cfg!(target_os = "android") {
            ReaderProfile::ANDROID
        } else {
            ReaderProfile::default()
        }
    }
}

/// User settings that change behaviour rather than looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// No blinking caret, no fades and slides: state changes appear at once.
    pub reduced_motion: bool,
    /// What the screen readers of this platform need from the text area.
    pub reader: ReaderProfile,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(t: &Theme) -> Vec<(&'static str, Color, Color)> {
        let bgs = [("canvas", t.canvas), ("panel", t.panel), ("paper", t.paper), ("raised", t.raised)];
        let mut v = Vec::new();
        for (_, bg) in bgs {
            v.push(("text", t.text.over(bg), bg));
            v.push(("muted", t.text_muted.over(bg), bg));
        }
        v.push(("on_accent", t.on_accent, t.accent));
        v.push(("focus ring on panel", t.focus, t.panel));
        v
    }

    #[test]
    fn dark_theme_text_is_at_least_4_5_to_1() {
        let t = Theme::dark();
        for (name, fg, bg) in pairs(&t) {
            let r = fg.contrast(bg);
            assert!(r >= 4.5, "{name}: {r:.2}");
        }
    }

    #[test]
    fn high_contrast_text_is_at_least_7_to_1() {
        let t = Theme::high_contrast();
        for (name, fg, bg) in pairs(&t) {
            let r = fg.contrast(bg);
            assert!(r >= 7.0, "{name}: {r:.2}");
        }
        assert!(t.error.contrast(t.panel) >= 7.0);
    }
}
