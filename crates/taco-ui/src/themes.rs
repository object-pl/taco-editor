//! The eight themes of Taco, in the order of the menu: Light, Dark, Ember, Tidewater, Contrast Night,
//! Dune, Parchment, Contrast Day.
//!
//! Light and Dark are not written here. They are the Phenome roles of `@object/themes` (navy cue, saffron
//! action, the neutral paper of the kit) from `object_kit_apps::tokens`, on the page of the Object product
//! (teal 950), which Taco has always used under them. The other six are the table of Phenome Volumetric
//! and have no counterpart in `@object/themes`; their values are Taco's own, kept here as roles of the
//! kit's `Theme` and run through the kit's `audit` in the tests below.
//!
//! The owner reads red and green alike. No role is a green or a red: the cue is blue, yellow or violet, the
//! note is orange, brown or saffron, and a note always comes with an icon or a word.

use object_kit_apps::Theme;
use object_kit_apps::tokens::{self, Mode, Product, Roles};

/// The id of the theme of the default settings.
pub const DEFAULT_THEME: &str = "dark";

/// A theme of Taco whose values are not tokens of `@object/themes`.
struct Own {
    id: &'static str,
    name: &'static str,
    dark: bool,
    high_contrast: bool,
    roles: Roles,
}

const OWN: [Own; 6] = [
    // A warm dark: brown-black paper, cream ink, amber action.
    Own {
        id: "ember",
        name: "Ember",
        dark: true,
        high_contrast: false,
        roles: Roles {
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
    },
    // A cool blue-grey dark: slate paper, pale ink, light blue action.
    Own {
        id: "tidewater",
        name: "Tidewater",
        dark: true,
        high_contrast: false,
        roles: Roles {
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
    },
    // A high-contrast dark: black paper, white ink, yellow action.
    Own {
        id: "contrast-night",
        name: "Contrast Night",
        dark: true,
        high_contrast: true,
        roles: Roles {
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
    },
    // A low-glare light: pale sand paper, deep teal ink, light blue action.
    Own {
        id: "dune",
        name: "Dune",
        dark: false,
        high_contrast: false,
        roles: Roles {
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
    },
    // A sepia light: cream paper, brown ink, muted gold action.
    Own {
        id: "parchment",
        name: "Parchment",
        dark: false,
        high_contrast: false,
        roles: Roles {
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
    },
    // A high-contrast light: white paper, black ink, light blue action under a black label.
    Own {
        id: "contrast-day",
        name: "Contrast Day",
        dark: false,
        high_contrast: true,
        roles: Roles {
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
    },
];

/// Light or Dark: the Phenome roles of the tokens on the page of the Object product.
fn neutral(id: &'static str, name: &'static str, mode: Mode) -> Theme {
    let mut roles = *tokens::roles(Product::Phenome, mode);
    roles.page = tokens::roles(Product::Object, mode).page;
    Theme::from_roles(id, name, mode == Mode::Dark, false, &roles)
}

/// The themes of Taco, as associated functions of the kit's [`Theme`]: `Theme::all()`,
/// `Theme::by_id("ember")`, `Theme::dark()`.
pub trait ThemeExt: Sized {
    /// The ids of the themes in the order of the menu: `light`, `dark`, `ember`, `tidewater`,
    /// `contrast-night`, `dune`, `parchment`, `contrast-day`.
    fn ids() -> Vec<&'static str>;
    /// Every theme, in the order of [`ThemeExt::ids`].
    fn all() -> Vec<Self>;
    /// The theme with this id. The names of the two themes Taco had before still work: `dark`, and
    /// `high-contrast` for Contrast Night.
    fn by_id(id: &str) -> Option<Self>;
    /// The default theme, Dark.
    fn dark() -> Self;
    /// Contrast Night: the high contrast theme of a dark base.
    fn high_contrast() -> Self;
    /// The high contrast theme that matches this one: Contrast Night for a dark base, Contrast Day for a
    /// light one.
    fn contrast_twin(&self) -> Self;
    /// The theme a person returns to from a contrast theme when nothing else is remembered: Dark or
    /// Light, by the base.
    fn plain_twin(&self) -> Self;
}

impl ThemeExt for Theme {
    fn ids() -> Vec<&'static str> {
        let mut ids = vec!["light", "dark"];
        ids.extend(OWN.iter().map(|o| o.id));
        ids
    }

    fn all() -> Vec<Theme> {
        let mut all = vec![neutral("light", "Light", Mode::Light), neutral("dark", "Dark", Mode::Dark)];
        all.extend(OWN.iter().map(|o| Theme::from_roles(o.id, o.name, o.dark, o.high_contrast, &o.roles)));
        all
    }

    fn by_id(id: &str) -> Option<Theme> {
        let id = if id == "high-contrast" { "contrast-night" } else { id };
        match id {
            "light" => Some(neutral("light", "Light", Mode::Light)),
            "dark" => Some(neutral("dark", "Dark", Mode::Dark)),
            _ => OWN
                .iter()
                .find(|o| o.id == id)
                .map(|o| Theme::from_roles(o.id, o.name, o.dark, o.high_contrast, &o.roles)),
        }
    }

    fn dark() -> Theme {
        Theme::by_id("dark").expect("the table has dark")
    }

    fn high_contrast() -> Theme {
        Theme::by_id("contrast-night").expect("the table has contrast-night")
    }

    fn contrast_twin(&self) -> Theme {
        Theme::by_id(if self.dark { "contrast-night" } else { "contrast-day" }).expect("the table has both")
    }

    fn plain_twin(&self) -> Theme {
        Theme::by_id(if self.dark { "dark" } else { "light" }).expect("the table has both")
    }
}

#[cfg(test)]
mod tests {
    //! The contrast checks of Phenome Volumetric (`tests/themeContrast.test.ts`), for every theme: body
    //! text 4.5:1, a frame or a cue 3:1, fills told apart, no green and no red. The checks every theme of
    //! the kit passes are the kit's `audit`; the three below are the rules of Taco's own table.

    use super::*;
    use object_kit_apps::audit;
    use object_kit_apps::render::Color;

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
        let order = Theme::ids();
        assert_eq!(order[..2], ["light", "dark"]);
        assert_eq!(all.iter().map(|t| t.id).collect::<Vec<_>>(), order);
        assert_eq!(Theme::by_id(DEFAULT_THEME).unwrap().id, "dark");
    }

    #[test]
    fn the_neutral_paper_of_light_and_dark_is_unchanged() {
        let (light, dark) = (Theme::by_id("light").unwrap(), Theme::by_id("dark").unwrap());
        assert_eq!((light.paper, light.text), (Color::hex(0xf0f0f0), Color::hex(0x1e1e1e)));
        assert_eq!((dark.paper, dark.text), (Color::hex(0x1e1e1e), Color::hex(0xf0f0f0)));
    }

    #[test]
    fn light_and_dark_are_the_phenome_roles_of_the_tokens_on_the_object_page() {
        for (id, mode) in [("light", Mode::Light), ("dark", Mode::Dark)] {
            let t = Theme::by_id(id).unwrap();
            let phenome = Theme::new(Product::Phenome, mode);
            let object = Theme::new(Product::Object, mode);
            assert_eq!(t.canvas, object.canvas, "{id}: the page is the Object page (teal 950)");
            assert_eq!(t.canvas, Color::hex(0x0f2d28));
            assert_eq!((t.cue, t.note, t.accent), (phenome.cue, phenome.note, phenome.accent), "{id}");
            assert_eq!((t.paper, t.raised, t.selection), (phenome.paper, phenome.raised, phenome.selection), "{id}");
        }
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
    fn every_theme_passes_the_audit_of_the_kit() {
        for t in Theme::all() {
            let failed = audit(&t);
            assert!(failed.is_empty(), "{failed:#?}");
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
}
