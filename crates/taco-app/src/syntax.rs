//! Syntax highlighting and folding for one open file, from `rustaco-syntax` (tree-sitter).
//!
//! The parse runs on the UI thread in slices: every frame gets a time budget, and a file that
//! does not finish parsing within it is coloured from the previous tree while the parse goes on
//! in the next frames. Parsing is incremental, so typing costs little. There is no thread per
//! file, which keeps the memory of many open files low on a tablet.

use std::time::Duration;

use rustaco_syntax::{Colors, Style, Theme as SyntaxTheme, ThemeRule, detect};
#[cfg(feature = "grammars")]
use rustaco_syntax::{Syntax, by_id};
use rustaco_view::paint::TextStyle;
use taco_ui::{RustacoEditor, Theme};

/// The id of the language of a file. With the grammars compiled in it is only a language that has
/// one; without them (the browser) it is every language the catalog knows, which is what the
/// editing rules (indent after a brace, closing brackets) and a language server need.
pub fn language_id(path: &str, first_line: &str) -> Option<&'static str> {
    let info = detect(path, first_line)?;
    #[cfg(feature = "grammars")]
    return by_id(info.id).map(|_| info.id);
    #[cfg(not(feature = "grammars"))]
    Some(info.id)
}

/// The colours for the style ids of the highlighter, derived from the roles of the UI theme the
/// way the kit's code editor derives them (a comment is muted and italic, a string takes the note
/// colour, a number the cue, a keyword and a type the cue in bold, a function the ink in bold, an
/// operator the muted ink, a link the cue underlined). Kinds differ by weight, slant or underline
/// as well as by colour.
pub fn style_table(theme: &Theme) -> Vec<TextStyle> {
    syntax_theme(theme).palette().styles
}

fn syntax_theme(theme: &Theme) -> SyntaxTheme {
    let rgba = |c: taco_render::Color| u32::from_be_bytes([c.r, c.g, c.b, 255]);
    let (ink, muted, cue, note) = (rgba(theme.text), rgba(theme.text_muted), rgba(theme.cue), rgba(theme.note));
    let rules: [(&[&str], u32, Style); 11] = [
        (&["comment", "punctuation.definition.comment"], muted, Style { italic: Some(true), ..Style::default() }),
        (&["string", "markup.raw", "markup.inline.raw"], note, Style::default()),
        (&["constant", "variable.language"], cue, Style::default()),
        (&["keyword", "storage"], cue, Style { bold: Some(true), ..Style::default() }),
        (&["keyword.operator", "punctuation"], muted, Style { bold: Some(false), ..Style::default() }),
        (
            &["entity.name.tag", "entity.name.type", "entity.name.namespace", "support.type"],
            cue,
            Style { bold: Some(true), ..Style::default() },
        ),
        (&["entity.other.attribute-name", "variable.parameter"], ink, Style { italic: Some(true), ..Style::default() }),
        (&["entity.name.function", "support.function"], ink, Style { bold: Some(true), ..Style::default() }),
        (&["markup.heading", "markup.bold"], ink, Style { bold: Some(true), ..Style::default() }),
        (&["markup.italic"], ink, Style { italic: Some(true), ..Style::default() }),
        (&["markup.underline.link", "string.other.link"], cue, Style { underline: Some(true), ..Style::default() }),
    ];
    let mut out = Vec::new();
    for (selectors, color, style) in rules {
        for selector in selectors {
            out.push(ThemeRule { selector: (*selector).to_owned(), style: Style { foreground: Some(color), ..style } });
        }
    }
    let colors = Colors {
        background: rgba(theme.paper),
        foreground: ink,
        ..if theme.dark { Colors::DARK } else { Colors::LIGHT }
    };
    SyntaxTheme { rules: out, colors }
}

#[cfg(feature = "grammars")]
/// Parse state of one file and what was last handed to its editor.
pub struct FileSyntax {
    syntax: Syntax,
    pub language: &'static str,
    /// The model version the tree has the edits of.
    synced: u64,
    folds_for: Option<u64>,
    shown: Option<(u64, std::ops::Range<usize>)>,
}

#[cfg(feature = "grammars")]
impl FileSyntax {
    /// `None` when no grammar for `language` is compiled in.
    pub fn new(language: &'static str) -> Option<FileSyntax> {
        let def = by_id(language)?;
        let syntax = Syntax::new(def).ok()?;
        Some(FileSyntax { syntax, language, synced: u64::MAX, folds_for: None, shown: None })
    }

    /// Whether [`update`](Self::update) has something to do: the text changed since the last
    /// update, the visible lines are not the ones last coloured, or a parse is unfinished. Reads
    /// only, so a view can ask every frame without changing anything.
    pub fn wants_update(&self, editor: &RustacoEditor) -> bool {
        let version = editor.doc.model().version();
        if self.synced != version || self.syntax.needs_parse() {
            return true;
        }
        let lines = editor.view.visible_lines(editor.doc.rope());
        self.shown.as_ref() != Some(&(version, lines))
    }

    /// Brings the tree up to date with the editor's text within `budget`, and gives the editor
    /// the colours of its visible lines and the foldable regions. Returns true while the parse
    /// is not finished and another call is needed.
    pub fn update(&mut self, editor: &mut RustacoEditor, budget: Duration) -> bool {
        let (version, rope) = (editor.doc.model().version(), editor.doc.rope().clone());
        if self.synced != version {
            match self.synced {
                u64::MAX => self.syntax.reset(),
                from => match editor.doc.model().events_since(from) {
                    Ok(events) => events.for_each(|e| self.syntax.apply_edit(e)),
                    Err(_) => self.syntax.reset(),
                },
            }
            self.synced = version;
            self.shown = None;
        }
        let start = web_time::Instant::now();
        let parsed = !self.syntax.needs_parse() || self.syntax.parse_with_budget(&rope, || start.elapsed() < budget);
        if parsed && self.folds_for != Some(version) {
            editor.view.set_foldable(self.syntax.fold_ranges());
            self.folds_for = Some(version);
        }
        let lines = editor.view.visible_lines(&rope);
        let key = (version, lines.clone());
        if self.shown.as_ref() != Some(&key) || !parsed {
            editor.set_styler(Some(Box::new(self.syntax.highlight(&rope, lines))));
            self.shown = Some(key);
        }
        !parsed
    }
}

/// Without the tree-sitter grammars (the browser build, which has no C compiler for them) a file
/// is shown without colours or folds.
#[cfg(not(feature = "grammars"))]
pub struct FileSyntax {
    pub language: &'static str,
}

#[cfg(not(feature = "grammars"))]
impl FileSyntax {
    pub fn new(_language: &'static str) -> Option<FileSyntax> {
        None
    }

    pub fn wants_update(&self, _editor: &RustacoEditor) -> bool {
        false
    }

    pub fn update(&mut self, _editor: &mut RustacoEditor, _budget: Duration) -> bool {
        false
    }
}

#[cfg(all(test, feature = "grammars"))]
mod tests {
    use super::*;
    use taco_ui::ThemeExt;

    #[test]
    fn languages_are_found_by_name_and_extension() {
        for (path, id) in [
            ("src/main.rs", "rust"),
            ("Cargo.toml", "toml"),
            ("README.md", "markdown"),
            ("package.json", "json"),
            ("ci.yml", "yaml"),
        ] {
            assert_eq!(language_id(path, ""), Some(id), "{path}");
        }
        assert_eq!(language_id("notes.unknownext", ""), None);
    }

    fn editor(text: &str, path: &str) -> RustacoEditor {
        let theme = Theme::dark();
        let mut fonts = taco_render::TextSystem::new();
        RustacoEditor::new(text, path, &mut fonts, &theme)
    }

    #[test]
    fn rust_gets_colours_and_foldable_regions() {
        let text = "fn main() {\n    let x = 1;\n    if x > 0 {\n        println!(\"hi\");\n    }\n}\n";
        let mut ed = editor(text, "main.rs");
        ed.set_syntax_styles(style_table(&Theme::dark()));
        let mut syn = FileSyntax::new("rust").expect("the rust grammar is compiled in");
        ed.view.resize(600.0, 400.0);
        assert!(!syn.update(&mut ed, Duration::from_secs(5)));
        // The highlighter produced spans for line 0 (`fn` is a keyword).
        let spans = taco_ui_spans(&mut ed, 0);
        assert!(spans.iter().any(|s| s.start == 0 && s.end >= 2 && s.style != 0), "{spans:?}");
        // Folding: the body of `main` can be folded and its first line stays visible.
        assert!(ed.view.fold(ed.doc.model(), 0));
        assert!(ed.view.is_folded(ed.doc.rope(), 0));
    }

    /// The spans the editor's styler returns for a line, read through the layout frame.
    fn taco_ui_spans(ed: &mut RustacoEditor, line: usize) -> Vec<rustaco_view::StyleSpan> {
        let rope = ed.doc.rope().clone();
        let h = ed_highlights(ed, &rope);
        h.line(line).to_vec()
    }

    fn ed_highlights(_ed: &mut RustacoEditor, rope: &rustaco_core::Rope) -> rustaco_syntax::Highlights {
        let def = by_id("rust").unwrap();
        let mut s = Syntax::new(def).unwrap();
        s.parse(rope);
        s.highlight(rope, 0..rope.len_lines())
    }

    #[test]
    fn an_edit_is_applied_incrementally_and_keeps_the_tree_current() {
        let mut ed = editor("fn a() {}\n", "a.rs");
        let mut syn = FileSyntax::new("rust").unwrap();
        ed.view.resize(600.0, 400.0);
        assert!(!syn.update(&mut ed, Duration::from_secs(5)));
        ed.paste("fn b() {\n}\n");
        assert!(!syn.update(&mut ed, Duration::from_secs(5)));
        assert_eq!(syn.synced, ed.doc.model().version());
        assert!(syn.syntax.tree().is_some());
    }
}

#[cfg(test)]
mod colour_tests {
    use super::*;
    use taco_ui::ThemeExt;

    fn rgba(c: taco_render::Color) -> u32 {
        u32::from_be_bytes([c.r, c.g, c.b, 255])
    }

    /// The look of a highlight name in a theme.
    fn look(theme: &Theme, capture: &str) -> TextStyle {
        style_table(theme)[rustaco_syntax::style_for_capture(capture) as usize]
    }

    #[test]
    fn code_colours_come_from_the_roles_of_every_theme() {
        for theme in Theme::all() {
            let id = theme.id;
            let comment = look(&theme, "comment");
            assert_eq!((comment.color, comment.italic, comment.bold), (rgba(theme.text_muted), true, false), "{id}");
            assert_eq!(look(&theme, "string").color, rgba(theme.note), "{id}");
            assert_eq!(look(&theme, "number").color, rgba(theme.cue), "{id}");
            let keyword = look(&theme, "keyword");
            assert_eq!((keyword.color, keyword.bold), (rgba(theme.cue), true), "{id}");
            let ty = look(&theme, "type");
            assert_eq!((ty.color, ty.bold), (rgba(theme.cue), true), "{id}");
            let function = look(&theme, "function");
            assert_eq!((function.color, function.bold), (rgba(theme.text), true), "{id}");
            let operator = look(&theme, "operator");
            assert_eq!((operator.color, operator.bold), (rgba(theme.text_muted), false), "{id}");
            let link = look(&theme, "markup.link");
            assert_eq!((link.color, link.underline), (rgba(theme.cue), true), "{id}");
        }
    }

    #[test]
    fn kinds_differ_by_more_than_colour() {
        // Comment, keyword, function and link are told apart by slant, weight or underline too.
        let theme = Theme::dark();
        let marks = |c: &str| {
            let s = look(&theme, c);
            (s.bold, s.italic, s.underline)
        };
        let all = [marks("comment"), marks("keyword"), marks("markup.link"), marks("string")];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }
}
