//! The eight themes of Taco, in the order of the menu: Light, Dark, Ember, Tidewater, Contrast Night,
//! Dune, Parchment, Contrast Day.
//!
//! None of the values is written here. They are the named app themes of `@object/themes`
//! (`app-palettes.json`), which the kit `object-kit-apps` generates as `tokens::PALETTES` and
//! `tokens::PALETTE_IDS` and which Phenome Volumetric uses as well. Light and Dark are the Phenome roles
//! of the tokens (navy cue, saffron action, the neutral paper of the kit) on the page of the Object
//! product (teal 950), which Taco has always used under them. The other six are the kit's palettes,
//! run through the kit's `audit` in the tests below.
//!
//! A theme a person writes is a JSON file of the same format (`@object/themes`,
//! `app-palettes.schema.json`); [`ThemeExt::from_json`] reads one, with Light or Dark of Taco as what
//! the file leaves out.
//!
//! The owner reads red and green alike. No role is a green or a red: the cue is blue, yellow or violet, the
//! note is orange, brown or saffron, and a note always comes with an icon or a word.

use object_kit_apps::tokens::{self, Mode, Product, Roles};
use object_kit_apps::{PaletteError, PaletteTheme, Theme};

/// The id of the theme of the default settings.
pub const DEFAULT_THEME: &str = "dark";

/// The roles of Light or Dark: the Phenome roles of the tokens on the page of the Object product.
fn neutral_roles(mode: Mode) -> Roles {
    let mut roles = *tokens::roles(Product::Phenome, mode);
    roles.page = tokens::roles(Product::Object, mode).page;
    roles
}

/// Light or Dark.
fn neutral(id: &'static str, name: &'static str, mode: Mode) -> Theme {
    Theme::from_roles(id, name, mode == Mode::Dark, false, &neutral_roles(mode))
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
    /// A theme from the text of a theme file: the JSON of a palette of `@object/themes`. A role the file
    /// leaves out is the one of Light or Dark, by the file's `base`. Contrast problems come back as
    /// warnings next to the theme; a file that cannot be read is an error.
    fn from_json(json: &str) -> Result<PaletteTheme, PaletteError>;
}

impl ThemeExt for Theme {
    fn ids() -> Vec<&'static str> {
        tokens::PALETTE_IDS.to_vec()
    }

    fn all() -> Vec<Theme> {
        tokens::PALETTE_IDS.iter().filter_map(|id| Theme::by_id(id)).collect()
    }

    fn by_id(id: &str) -> Option<Theme> {
        let id = if id == "high-contrast" { "contrast-night" } else { id };
        match id {
            "light" => Some(neutral("light", "Light", Mode::Light)),
            "dark" => Some(neutral("dark", "Dark", Mode::Dark)),
            _ => tokens::palette(id).map(Theme::from),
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

    fn from_json(json: &str) -> Result<PaletteTheme, PaletteError> {
        Theme::from_palette_json(json, &neutral_roles(Mode::Light), &neutral_roles(Mode::Dark))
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

    #[test]
    fn every_id_of_the_menu_resolves_and_is_listed_once() {
        for id in Theme::ids() {
            assert_eq!(Theme::by_id(id).unwrap().id, id);
        }
        assert_eq!(Theme::ids().len(), 8);
    }

    #[test]
    fn the_six_named_themes_are_the_palettes_of_the_kit() {
        for p in &tokens::PALETTES {
            let t = Theme::by_id(p.id).unwrap();
            assert_eq!((t.name, t.dark, t.high_contrast), (p.name, p.dark, p.high_contrast));
            assert_eq!(t.paper, Color::hex(p.roles.paper), "{}", p.id);
            assert_eq!(t.canvas, Color::hex(p.roles.page), "{}", p.id);
        }
    }

    #[test]
    fn a_theme_file_falls_back_to_light_or_dark_of_taco() {
        let dark =
            Theme::from_json(r##"{ "id": "mine", "base": "dark", "tokens": { "color-accent": "#7fb4f0" } }"##).unwrap();
        assert!(dark.warnings.is_empty(), "{:?}", dark.warnings);
        let (taco, user) = (Theme::dark(), dark.theme);
        assert_eq!((user.id, user.dark), ("mine", true));
        assert_eq!(user.accent, Color::hex(0x7fb4f0));
        assert_eq!(
            (user.paper, user.canvas, user.text),
            (taco.paper, taco.canvas, taco.text),
            "the rest is Dark, on the Object page"
        );
        let light = Theme::from_json(r##"{ "id": "day", "base": "light" }"##).unwrap().theme;
        assert_eq!(
            (light.paper, light.canvas),
            (Theme::by_id("light").unwrap().paper, Theme::by_id("light").unwrap().canvas)
        );
    }

    #[test]
    fn a_theme_file_with_low_contrast_is_shown_with_warnings_and_a_broken_one_is_an_error() {
        let dim =
            Theme::from_json(r##"{ "id": "dim", "base": "dark", "tokens": { "text-dark": "#2a2a2a" } }"##).unwrap();
        assert!(!dim.warnings.is_empty());
        assert!(Theme::from_json("{ \"id\": ").is_err());
        assert!(Theme::from_json(r#"{ "id": "x", "base": "blue" }"#).is_err());
    }
}
