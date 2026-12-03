//! Colours and measures. The eight themes of Phenome Volumetric (Light, Dark, Ember, Tidewater,
//! Contrast Night, Dune, Parchment, Contrast Day) with the roles the Object design system gives
//! them: a page behind the cards, the paper of the cards, a section step, hover and selected
//! fills, a line and a stronger line, ink and muted ink, the cue of the selected tool, the note
//! colour for warnings and problems, and the action colour with its label.
//!
//! Zero border radius and no shadows on cards are rules of the design system, so there is
//! nothing in this struct to configure them.
//!
//! The owner reads red and green alike. No role is a green or a red: the cue is blue, yellow or
//! violet, the note is orange, brown or saffron, and a note always comes with an icon or a word.
//! A state is never told by colour alone: the focus is an outline in the ink, the open tab has
//! the ink where the others have the muted ink, a keyword is bold, a comment is italic.

use taco_render::{Color, TextStyle};

#[derive(Clone, Debug)]
pub struct Theme {
    /// The id used in settings: `dark`, `contrast-night`, ...
    pub id: &'static str,
    /// The name shown to people: "Contrast Night".
    pub name: &'static str,
    /// A dark base (Light, Dune, Parchment and Contrast Day are not).
    pub dark: bool,
    /// Contrast Night and Contrast Day: every text pair is at least 7:1.
    pub high_contrast: bool,
    /// The page behind the cards.
    pub canvas: Color,
    /// A line or a label drawn straight on the page (the splitter line).
    pub on_canvas: Color,
    /// Cards: the rail, the top bar, the panels, the editor. The sheet.
    pub paper: Color,
    /// A framed section or an input inside a card: a step off the paper.
    pub raised: Color,
    /// A section header on hover.
    pub raised_hover: Color,
    /// Hover fill of a row or a control, and the fill of the current line in the editor.
    pub hover: Color,
    /// Selected row, selected tool, selected text.
    pub selection: Color,
    /// Frames of cards and separators between rows.
    pub line: Color,
    /// Frame of an input, a menu and a button group; the major lines.
    pub line_strong: Color,
    /// Text.
    pub text: Color,
    pub text_muted: Color,
    pub disabled: Color,
    /// The line and the icon of the selected tool; numbers and keywords in code.
    pub cue: Color,
    /// Warnings and problems: orange, brown or saffron. Always with an icon or a word.
    pub note: Color,
    /// The tab strip, a step off the sheet.
    pub tabs: Color,
    /// The open tab: the sheet colour, so the tab joins the editor under it.
    pub tab_active: Color,
    /// Fill of the primary button.
    pub accent: Color,
    pub accent_hover: Color,
    pub accent_active: Color,
    pub on_accent: Color,
    /// The outline of the focused element: the ink.
    pub focus: Color,
    pub scroll_thumb: Color,
    /// Larger rows and controls for fingers.
    pub touch: bool,
}

/// The values of one theme, as the tokens of `@object/themes` give them.
struct Spec {
    id: &'static str,
    name: &'static str,
    dark: bool,
    high_contrast: bool,
    page: u32,
    on_page: u32,
    paper: u32,
    section: u32,
    section_hover: u32,
    hover: u32,
    selected: u32,
    line: u32,
    line_focus: u32,
    ink: u32,
    muted: u32,
    disabled: u32,
    cue: u32,
    note: u32,
    tabs: u32,
    tab_active: u32,
    accent: u32,
    accent_hover: u32,
    accent_active: u32,
    on_accent: u32,
}

/// The page of the Object product (teal 950), which Light and Dark leave to the product sheet.
const OBJECT_PAGE: u32 = 0x0f2d28;

const SPECS: [Spec; 8] = [
    // Light and Dark: the neutral paper of the kit with the Phenome binding (navy cue, saffron action).
    Spec {
        id: "light",
        name: "Light",
        dark: false,
        high_contrast: false,
        page: OBJECT_PAGE,
        on_page: 0xffffff,
        paper: 0xf0f0f0,
        section: 0xe5e5e5,
        section_hover: 0xd2d2d2,
        hover: 0xe5e5e5,
        selected: 0xd2d2d2,
        line: 0xbfbfbf,
        line_focus: 0x818181,
        ink: 0x1e1e1e,
        muted: 0x505050,
        disabled: 0x6a6a6a,
        cue: 0x324d89,
        note: 0x5f4f01,
        tabs: 0xe5e5e5,
        tab_active: 0xf0f0f0,
        accent: 0xe7c952,
        accent_hover: 0xebd790,
        accent_active: 0xd0ae03,
        on_accent: 0x1e1e1e,
    },
    Spec {
        id: "dark",
        name: "Dark",
        dark: true,
        high_contrast: false,
        page: OBJECT_PAGE,
        on_page: 0xffffff,
        paper: 0x1e1e1e,
        section: 0x282828,
        section_hover: 0x383838,
        hover: 0x282828,
        selected: 0x383838,
        line: 0x505050,
        line_focus: 0x818181,
        ink: 0xf0f0f0,
        muted: 0xadadad,
        disabled: 0xadadad,
        cue: 0xa7c4ff,
        note: 0xe7c952,
        tabs: 0x282828,
        tab_active: 0x1e1e1e,
        accent: 0xe7c952,
        accent_hover: 0xebd790,
        accent_active: 0xd0ae03,
        on_accent: 0x1e1e1e,
    },
    // A warm dark: brown-black paper, cream ink, amber action.
    Spec {
        id: "ember",
        name: "Ember",
        dark: true,
        high_contrast: false,
        page: 0x14100d,
        on_page: 0xf3e8dc,
        paper: 0x231d19,
        section: 0x2f2722,
        section_hover: 0x40352d,
        hover: 0x2f2722,
        selected: 0x4f4034,
        line: 0x4a3f37,
        line_focus: 0x9a8878,
        ink: 0xf3e8dc,
        muted: 0xc6b6a5,
        disabled: 0xa89887,
        cue: 0xf2bf7a,
        note: 0xf4a95e,
        tabs: 0x2d2520,
        tab_active: 0x231d19,
        accent: 0xe8a34a,
        accent_hover: 0xf2bf7a,
        accent_active: 0xcf8a32,
        on_accent: 0x1e1e1e,
    },
    // A cool blue-grey dark: slate paper, pale ink, light blue action.
    Spec {
        id: "tidewater",
        name: "Tidewater",
        dark: true,
        high_contrast: false,
        page: 0x10161e,
        on_page: 0xe8eff6,
        paper: 0x1b2430,
        section: 0x243142,
        section_hover: 0x2f4057,
        hover: 0x243142,
        selected: 0x35506f,
        line: 0x3a4b61,
        line_focus: 0x8199b4,
        ink: 0xe8eff6,
        muted: 0xb4c3d3,
        disabled: 0x9aabbd,
        cue: 0x8ec2f5,
        note: 0xf2b27a,
        tabs: 0x243142,
        tab_active: 0x1b2430,
        accent: 0x7fb4f0,
        accent_hover: 0xa4cbf6,
        accent_active: 0x5f9ee2,
        on_accent: 0x1e1e1e,
    },
    // A high-contrast dark: black paper, white ink, yellow action.
    Spec {
        id: "contrast-night",
        name: "Contrast Night",
        dark: true,
        high_contrast: true,
        page: 0x1a1a1a,
        on_page: 0xffffff,
        paper: 0x000000,
        section: 0x101010,
        section_hover: 0x262626,
        hover: 0x1c1c1c,
        selected: 0x1f3d73,
        line: 0x8c8c8c,
        line_focus: 0xffffff,
        ink: 0xffffff,
        muted: 0xe0e0e0,
        disabled: 0xb0b0b0,
        cue: 0xffd60a,
        note: 0xffb454,
        tabs: 0x141414,
        tab_active: 0x000000,
        accent: 0xffd60a,
        accent_hover: 0xffe65c,
        accent_active: 0xe0bb00,
        on_accent: 0x000000,
    },
    // A low-glare light: pale sand paper, deep teal ink, light blue action.
    Spec {
        id: "dune",
        name: "Dune",
        dark: false,
        high_contrast: false,
        page: 0x1f3a40,
        on_page: 0xffffff,
        paper: 0xf2efdc,
        section: 0xe8e4cc,
        section_hover: 0xdad5b6,
        hover: 0xe8e4cc,
        selected: 0xc5dbe0,
        line: 0xcbc6a6,
        line_focus: 0x7b775f,
        ink: 0x1c3438,
        muted: 0x4d5e62,
        disabled: 0x6b6f63,
        cue: 0x176a85,
        note: 0x8a4a07,
        tabs: 0xe8e4cc,
        tab_active: 0xf2efdc,
        accent: 0x5fb0cf,
        accent_hover: 0x8cc8de,
        accent_active: 0x4296b6,
        on_accent: 0x1e1e1e,
    },
    // A sepia light: cream paper, brown ink, muted gold action.
    Spec {
        id: "parchment",
        name: "Parchment",
        dark: false,
        high_contrast: false,
        page: 0x3a291b,
        on_page: 0xf3e7cf,
        paper: 0xf3e7cf,
        section: 0xeadcc0,
        section_hover: 0xdccaa4,
        hover: 0xeadcc0,
        selected: 0xd4c8e0,
        line: 0xd0bf9c,
        line_focus: 0x85745a,
        ink: 0x3a291b,
        muted: 0x5c4a38,
        disabled: 0x74644f,
        cue: 0x5b3f8c,
        note: 0x8a4300,
        tabs: 0xe9dabd,
        tab_active: 0xf3e7cf,
        accent: 0xd9a441,
        accent_hover: 0xe6bf72,
        accent_active: 0xbf8a28,
        on_accent: 0x1e1e1e,
    },
    // A high-contrast light: white paper, black ink, light blue action under a black label.
    Spec {
        id: "contrast-day",
        name: "Contrast Day",
        dark: false,
        high_contrast: true,
        page: 0x000000,
        on_page: 0xffffff,
        paper: 0xffffff,
        section: 0xf2f2f2,
        section_hover: 0xdedede,
        hover: 0xececec,
        selected: 0xbcd8ff,
        line: 0x6e6e6e,
        line_focus: 0x000000,
        ink: 0x000000,
        muted: 0x2e2e2e,
        disabled: 0x5c5c5c,
        cue: 0x0a3fa8,
        note: 0x7a3a00,
        tabs: 0xefefef,
        tab_active: 0xffffff,
        accent: 0x8fc1ff,
        accent_hover: 0xb3d5ff,
        accent_active: 0x6aa8f5,
        on_accent: 0x000000,
    },
];

/// The id of the theme of the default settings.
pub const DEFAULT_THEME: &str = "dark";

impl Theme {
    fn from_spec(s: &Spec) -> Theme {
        let c = Color::hex;
        Theme {
            id: s.id,
            name: s.name,
            dark: s.dark,
            high_contrast: s.high_contrast,
            canvas: c(s.page),
            on_canvas: c(s.on_page),
            paper: c(s.paper),
            raised: c(s.section),
            raised_hover: c(s.section_hover),
            hover: c(s.hover),
            selection: c(s.selected),
            line: c(s.line),
            line_strong: c(s.line_focus),
            text: c(s.ink),
            text_muted: c(s.muted),
            disabled: c(s.disabled),
            cue: c(s.cue),
            note: c(s.note),
            tabs: c(s.tabs),
            tab_active: c(s.tab_active),
            accent: c(s.accent),
            accent_hover: c(s.accent_hover),
            accent_active: c(s.accent_active),
            on_accent: c(s.on_accent),
            focus: c(s.ink),
            scroll_thumb: if s.high_contrast { c(s.muted) } else { c(s.muted).faded(0.45) },
            touch: false,
        }
    }

    /// The ids of the themes in the order of the menu: `light`, `dark`, `ember`, `tidewater`,
    /// `contrast-night`, `dune`, `parchment`, `contrast-day`.
    pub fn ids() -> impl Iterator<Item = &'static str> {
        SPECS.iter().map(|s| s.id)
    }

    /// Every theme, in the order of [`Theme::ids`].
    pub fn all() -> Vec<Theme> {
        SPECS.iter().map(Theme::from_spec).collect()
    }

    /// The theme with this id. The names of the two themes Taco had before still work: `dark`,
    /// and `high-contrast` for Contrast Night.
    pub fn by_id(id: &str) -> Option<Theme> {
        let id = if id == "high-contrast" { "contrast-night" } else { id };
        SPECS.iter().find(|s| s.id == id).map(Theme::from_spec)
    }

    /// The default theme, Dark.
    pub fn dark() -> Theme {
        Theme::by_id("dark").expect("the table has dark")
    }

    /// Contrast Night: the high contrast theme of a dark base.
    pub fn high_contrast() -> Theme {
        Theme::by_id("contrast-night").expect("the table has contrast-night")
    }

    /// The high contrast theme that matches this one: Contrast Night for a dark base, Contrast
    /// Day for a light one.
    pub fn contrast_twin(&self) -> Theme {
        Theme::by_id(if self.dark { "contrast-night" } else { "contrast-day" }).expect("the table has both")
    }

    /// The theme a person returns to from a contrast theme when nothing else is remembered:
    /// Dark or Light, by the base.
    pub fn plain_twin(&self) -> Theme {
        Theme::by_id(if self.dark { "dark" } else { "light" }).expect("the table has both")
    }

    pub fn with_touch(mut self, touch: bool) -> Theme {
        self.touch = touch;
        self
    }

    /// Height of a tree or list row: 24 px as in the kit, taller for fingers.
    pub fn row_height(&self) -> f32 {
        if self.touch { 36.0 } else { 24.0 }
    }

    /// How far a highlighted row stops from the frame of its panel: 12 px.
    pub fn row_inset(&self) -> f32 {
        12.0
    }

    /// Height of buttons and fields: 24 px as in the kit.
    pub fn control_height(&self) -> f32 {
        if self.touch { 40.0 } else { 24.0 }
    }

    /// Height of panel headers: 32 px.
    pub fn bar_height(&self) -> f32 {
        if self.touch { 40.0 } else { 32.0 }
    }

    /// Body text of the interface.
    pub fn ui_text(&self) -> TextStyle {
        TextStyle::sans(12.0).line_height(16.0)
    }

    /// Panel titles and small labels: mono 11 px semibold, uppercase by the caller.
    pub fn label_text(&self) -> TextStyle {
        TextStyle::mono(11.0).weight(600).line_height(16.0)
    }

    /// Counters, status text and key hints: mono 11 px.
    pub fn small_mono(&self) -> TextStyle {
        TextStyle::mono(11.0).line_height(16.0)
    }

    /// Code and values.
    pub fn code_text(&self) -> TextStyle {
        TextStyle::mono(12.0).line_height(20.0)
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
    //! The contrast checks of Phenome Volumetric (`tests/themeContrast.test.ts`), for every
    //! theme: body text 4.5:1, a frame or a cue 3:1, fills told apart, no green and no red.

    use super::*;

    const TEXT: f32 = 4.5;
    const GRAPHIC: f32 = 3.0;

    fn hue_saturation(c: Color) -> (f32, f32) {
        let (r, g, b) = (c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0);
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let d = max - min;
        if d == 0.0 {
            return (0.0, 0.0);
        }
        let l = (max + min) / 2.0;
        let saturation = d / (1.0 - (2.0 * l - 1.0).abs());
        let h = if max == r {
            ((g - b) / d).rem_euclid(6.0)
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        ((h * 60.0).rem_euclid(360.0), saturation)
    }

    #[test]
    fn there_are_eight_themes_with_unique_ids_and_names() {
        let all = Theme::all();
        assert_eq!(all.len(), 8);
        let mut ids: Vec<_> = all.iter().map(|t| t.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 8);
        let mut names: Vec<_> = all.iter().map(|t| t.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 8);
        let order: Vec<_> = Theme::ids().collect();
        assert_eq!(order[..2], ["light", "dark"]);
        assert_eq!(Theme::by_id(DEFAULT_THEME).unwrap().id, "dark");
    }

    #[test]
    fn the_neutral_paper_of_light_and_dark_is_unchanged() {
        let (light, dark) = (Theme::by_id("light").unwrap(), Theme::by_id("dark").unwrap());
        assert_eq!((light.paper, light.text), (Color::hex(0xf0f0f0), Color::hex(0x1e1e1e)));
        assert_eq!((dark.paper, dark.text), (Color::hex(0x1e1e1e), Color::hex(0xf0f0f0)));
    }

    #[test]
    fn the_names_of_the_old_themes_still_work() {
        assert_eq!(Theme::by_id("dark").unwrap().id, "dark");
        assert_eq!(Theme::by_id("high-contrast").unwrap().id, "contrast-night");
        assert!(Theme::by_id("neon").is_none());
    }

    #[test]
    fn the_contrast_twin_follows_the_base() {
        for t in Theme::all() {
            let twin = t.contrast_twin();
            assert!(twin.high_contrast, "{}", t.id);
            assert_eq!(twin.dark, t.dark, "{}", t.id);
            assert_eq!(twin.plain_twin().dark, t.dark);
        }
        assert_eq!(Theme::by_id("ember").unwrap().contrast_twin().id, "contrast-night");
        assert_eq!(Theme::by_id("parchment").unwrap().contrast_twin().id, "contrast-day");
    }

    #[test]
    fn text_pairs_are_at_least_4_5_to_1() {
        for t in Theme::all() {
            let fills = [
                ("paper", t.paper),
                ("section", t.raised),
                ("section header", t.raised_hover),
                ("selected", t.selection),
                ("hover", t.hover),
            ];
            for (what, bg) in fills {
                for (role, fg) in [("ink", t.text), ("muted", t.text_muted)] {
                    let r = fg.contrast(bg);
                    assert!(r >= TEXT, "{}: {role} on {what} is {r:.2}", t.id);
                }
            }
            for (what, bg) in [("paper", t.paper), ("section", t.raised)] {
                let r = t.note.contrast(bg);
                assert!(r >= TEXT, "{}: note on {what} is {r:.2}", t.id);
            }
            for (what, bg) in [("fill", t.accent), ("hover fill", t.accent_hover), ("pressed fill", t.accent_active)] {
                let r = t.on_accent.contrast(bg);
                assert!(r >= TEXT, "{}: button label on its {what} is {r:.2}", t.id);
            }
            let r = t.on_canvas.contrast(t.canvas);
            assert!(r >= TEXT, "{}: text on the page is {r:.2}", t.id);
            let r = t.text.contrast(t.tab_active).min(t.text_muted.contrast(t.tabs));
            assert!(r >= TEXT, "{}: tab labels are {r:.2}", t.id);
        }
    }

    #[test]
    fn frames_cues_and_disabled_text_are_at_least_3_to_1() {
        for t in Theme::all() {
            for (what, fg, bg) in [
                ("frame on paper", t.line_strong, t.paper),
                ("frame on a section", t.line_strong, t.raised),
                ("cue on paper", t.cue, t.paper),
                ("disabled text", t.disabled, t.paper),
                ("focus outline", t.focus, t.paper),
            ] {
                let r = fg.contrast(bg);
                assert!(r >= GRAPHIC, "{}: {what} is {r:.2}", t.id);
            }
        }
    }

    #[test]
    fn high_contrast_text_is_at_least_7_to_1() {
        for t in Theme::all().into_iter().filter(|t| t.high_contrast) {
            // The note colour on the selected fill is the one pair of Volumetric's table under 7:1
            // (Contrast Night, 6.0:1); it keeps the 4.5:1 of every theme.
            for bg in [t.paper, t.raised, t.hover, t.tabs] {
                for fg in [t.text, t.text_muted, t.note] {
                    let r = fg.contrast(bg);
                    assert!(r >= 7.0, "{}: {r:.2}", t.id);
                }
            }
            for fg in [t.text, t.text_muted] {
                let r = fg.contrast(t.selection);
                assert!(r >= 7.0, "{}: {r:.2}", t.id);
            }
            assert!(t.on_accent.contrast(t.accent) >= 7.0, "{}", t.id);
        }
    }

    #[test]
    fn fills_are_told_apart_from_the_paper_and_from_each_other() {
        for t in Theme::all() {
            assert!(t.raised.contrast(t.paper) >= 1.08, "{}: section on paper", t.id);
            assert!(t.raised_hover.contrast(t.raised) >= 1.08, "{}: section header on section", t.id);
            assert!(t.selection.contrast(t.raised) >= 1.08, "{}: selected on section", t.id);
            assert!(t.tabs.contrast(t.tab_active) >= 1.04, "{}: the tab strip and the open tab", t.id);
        }
    }

    #[test]
    fn no_role_is_green_and_the_note_is_orange_or_brown() {
        for t in Theme::all() {
            let roles = [
                ("accent", t.accent),
                ("accent hover", t.accent_hover),
                ("accent pressed", t.accent_active),
                ("cue", t.cue),
                ("selected", t.selection),
            ];
            for (name, c) in roles {
                let (hue, saturation) = hue_saturation(c);
                assert!(!(saturation > 0.2 && (75.0..=170.0).contains(&hue)), "{}: {name} is a green", t.id);
            }
            let (hue, _) = hue_saturation(t.note);
            assert!((15.0..=60.0).contains(&hue), "{}: the note colour has hue {hue:.0}", t.id);
        }
    }

    #[test]
    fn the_action_colour_differs_from_the_paper_in_lightness() {
        for t in Theme::all() {
            assert!((t.accent.luminance() - t.paper.luminance()).abs() >= 0.05, "{}", t.id);
        }
    }

    #[test]
    fn the_open_tab_is_the_sheet_and_the_strip_is_not() {
        for t in Theme::all() {
            assert_eq!(t.tab_active, t.paper, "{}", t.id);
            assert_ne!(t.tabs, t.paper, "{}", t.id);
        }
    }
}
