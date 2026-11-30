//! A Rustaco text area: the document, its view and the input handling around them. It draws
//! through [`crate::gpu::Renderer`] from the view's `Frame`.
//!
//! This is the part Rustaco does not yet offer as a library: `rustaco-desktop` has the same
//! logic, but it is not published and it draws in software. See the README for what Rustaco
//! needs to expose so Taco does not have to carry a copy.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use rustaco_core::{Document, KeyPress, Keymap, Platform, Resolved, Selection, Selections, default_keymap, word_at};
use rustaco_view::{Metrics, Plain, Rect, View};
use winit::keyboard::{Key, ModifiersState, NamedKey};

use crate::font::Font;
use crate::gpu::Renderer;

/// Theme colours as 0xRRGGBBAA (a dark theme, fixed for the spike).
struct Colors {
    background: u32,
    foreground: u32,
    current_line: u32,
    selection: u32,
    caret: u32,
    gutter: u32,
    line_number: u32,
    line_number_active: u32,
    scrollbar: u32,
}

const DARK: Colors = Colors {
    background: 0x1e1e1eff,
    foreground: 0xd4d4d4ff,
    current_line: 0xffffff0f,
    selection: 0x264f78ff,
    caret: 0xaeafadff,
    gutter: 0x1e1e1eff,
    line_number: 0x858585ff,
    line_number_active: 0xc6c6c6ff,
    scrollbar: 0x79797966,
};

pub struct TextArea {
    pub doc: Document,
    pub view: View,
    keymap: Keymap,
    platform: Platform,
    font: Font,
    /// Physical pixels per logical pixel.
    scale: f32,
    drag: Option<usize>,
    last_click: Option<(Instant, usize, u32)>,
    /// Chars of the IME preedit text in the document.
    preedit: usize,
    /// Set when something changed that needs a new frame.
    pub dirty: bool,
}

impl TextArea {
    /// A text area for `text` in a `width` by `height` logical pixel area, with `font` sized in
    /// physical pixels for `scale` physical pixels per logical pixel.
    pub fn new(text: &str, font: Font, width: f32, height: f32, scale: f32) -> Self {
        let metrics = Metrics::new(font.advance / scale, font.line_height / scale);
        let platform = if cfg!(target_os = "macos") {
            Platform::Mac
        } else if cfg!(target_os = "linux") || cfg!(target_os = "android") {
            Platform::Linux
        } else {
            Platform::Windows
        };
        Self {
            doc: Document::new(text),
            view: View::new(metrics, width, height),
            keymap: default_keymap(platform),
            platform,
            font,
            scale,
            drag: None,
            last_click: None,
            preedit: 0,
            dirty: true,
        }
    }

    pub fn resize(&mut self, width: f32, height: f32, scale: f32, renderer: &mut Renderer) {
        if (scale - self.scale).abs() > f32::EPSILON {
            self.font = self.font.scaled(scale / self.scale);
            self.scale = scale;
            self.view.metrics = Metrics::new(self.font.advance / scale, self.font.line_height / scale);
            renderer.reset_glyphs();
        }
        self.view.resize(width, height);
        self.dirty = true;
    }

    // ---- input ----

    /// A key went down. `text` is what it types, if anything (none with Ctrl held). Returns
    /// whether the text area used it.
    pub fn key_down(&mut self, press: KeyPress, text: Option<&str>) -> bool {
        let context = HashMap::from([
            ("editorHasSelection".to_owned(), self.doc.selections().iter().any(|s| !s.is_empty())),
            ("editorHasMultipleSelections".to_owned(), self.doc.selections().len() > 1),
            ("editorTextFocus".to_owned(), true),
            ("inSnippetMode".to_owned(), self.doc.editor().snippet().is_some()),
        ]);
        match self.keymap.resolve(&press, &context) {
            Resolved::Command(command) => {
                self.run_command(&command);
                true
            }
            Resolved::Pending => true,
            Resolved::Unbound => match text {
                Some(t) if !t.is_empty() && !t.chars().any(char::is_control) => {
                    self.insert_text(t);
                    true
                }
                _ => false,
            },
        }
    }

    /// Runs a command by id. Page and vertical moves go through the view so they step over
    /// folds and wrapped rows.
    pub fn run_command(&mut self, command: &str) -> bool {
        self.view.sync(self.doc.model());
        let page = self.view.page_rows() as isize;
        let vertical = match command {
            "cursorUp" => Some((-1, false)),
            "cursorUpSelect" => Some((-1, true)),
            "cursorDown" => Some((1, false)),
            "cursorDownSelect" => Some((1, true)),
            "cursorPageUp" => Some((-page, false)),
            "cursorPageUpSelect" => Some((-page, true)),
            "cursorPageDown" => Some((page, false)),
            "cursorPageDownSelect" => Some((page, true)),
            _ => None,
        };
        let handled = match vertical {
            Some((lines, extend)) => {
                let rope = self.doc.rope().clone();
                let targets: Vec<(usize, Option<usize>)> = self
                    .doc
                    .selections()
                    .iter()
                    .map(|s| self.view.vertical_target(&rope, s.head, s.goal_column, lines))
                    .collect();
                let mut it = targets.into_iter();
                self.doc.editor().move_heads(extend, |_, s| it.next().unwrap_or((s.head, s.goal_column)));
                true
            }
            None => self.doc.editor().run(command),
        };
        self.after_edit();
        handled
    }

    /// Deletes `n` chars (grapheme clusters) left of every cursor, as Backspace does.
    #[cfg_attr(not(target_os = "android"), allow(dead_code, reason = "used by the Android soft keyboard only"))]
    pub fn delete_left(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        for _ in 0..n {
            self.doc.editor().run("deleteLeft");
        }
        self.after_edit();
    }

    /// Types `text` at every cursor (one char goes through auto-closing pairs).
    pub fn insert_text(&mut self, text: &str) {
        let mut chars = text.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => self.doc.editor().type_char(c),
            (Some(_), Some(_)) => self.doc.insert(text),
            _ => return,
        }
        self.after_edit();
    }

    /// IME composition text so far (empty when it was cancelled).
    pub fn ime_preedit(&mut self, text: &str) {
        let before = self.preedit;
        self.doc.editor().compose(before, text);
        self.preedit = text.chars().count();
        self.after_edit();
    }

    /// IME committed `text`, replacing the composition.
    pub fn ime_commit(&mut self, text: &str) {
        let before = self.preedit;
        self.doc.editor().compose(before, text);
        self.preedit = 0;
        self.after_edit();
    }

    fn after_edit(&mut self) {
        let head = self.doc.selections().primary().head;
        self.view.sync(self.doc.model());
        self.view.reveal(self.doc.rope(), head);
        self.dirty = true;
    }

    /// Pointer down at a point in logical pixels. A second click on the same place selects a
    /// word, a third the line; Shift extends.
    pub fn pointer_down(&mut self, x: f32, y: f32, shift: bool) {
        self.view.sync(self.doc.model());
        let pos = self.view.hit_test(self.doc.rope(), x, y);
        let now = Instant::now();
        let clicks = match self.last_click {
            Some((t, p, n)) if now.duration_since(t) < Duration::from_millis(400) && p == pos => n % 3 + 1,
            _ => 1,
        };
        self.last_click = Some((now, pos, clicks));
        let rope = self.doc.rope().clone();
        let selection = match clicks {
            2 => {
                let (a, b) = word_at(&rope, pos);
                Selection::new(a, b)
            }
            3 => {
                let line = rope.char_to_line(pos);
                Selection::new(rope.line_to_char(line), rope.line_to_char((line + 1).min(rope.len_lines())))
            }
            _ if shift => Selection::new(self.doc.selections().primary().anchor, pos),
            _ => Selection::cursor(pos),
        };
        self.doc.set_selections(Selections::single(selection));
        self.drag = Some(self.doc.selections().primary().anchor);
        self.dirty = true;
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) {
        let Some(anchor) = self.drag else { return };
        let pos = self.view.hit_test(self.doc.rope(), x, y);
        self.doc.set_selections(Selections::single(Selection::new(anchor, pos)));
        self.dirty = true;
    }

    pub fn pointer_up(&mut self) {
        self.drag = None;
    }

    /// Places the caret at a point without starting a selection drag (a tap).
    pub fn tap(&mut self, x: f32, y: f32) {
        self.view.sync(self.doc.model());
        let pos = self.view.hit_test(self.doc.rope(), x, y);
        self.doc.set_selections(Selections::single(Selection::cursor(pos)));
        self.dirty = true;
    }

    /// Scrolls by logical pixels.
    pub fn scroll(&mut self, dx: f32, dy: f32) {
        self.view.sync(self.doc.model());
        let rope = self.doc.rope().clone();
        self.view.scroll_by(&rope, dx, dy as f64);
        self.dirty = true;
    }

    /// Where the primary caret is, in logical pixels: for placing the IME candidate window.
    pub fn caret_rect(&self) -> Option<Rect> {
        self.view.position_rect(self.doc.rope(), self.doc.selections().primary().head)
    }

    // ---- drawing ----

    /// Queues the frame on `gpu` and presents it.
    pub fn draw(&mut self, gpu: &mut Renderer, width: u32, height: u32) {
        self.dirty = false;
        let selections = self.doc.selections().clone();
        let frame = self.view.layout(self.doc.model(), &selections, &Plain);
        let c = &DARK;
        let s = self.scale;
        let rect =
            |gpu: &mut Renderer, r: &Rect, color: u32| gpu.rect(r.x * s, r.y * s, r.width * s, r.height * s, color);
        if let Some(band) = frame.current_line {
            rect(gpu, &band, c.current_line);
        }
        for r in &frame.selections {
            rect(gpu, r, c.selection);
        }
        let ascent = self.font.ascent;
        let baseline_of = |font: &Font, y: f32, h: f32| (y * s + (h * s - font.line_height) / 2.0 + ascent).round();
        for line in &frame.lines {
            let baseline = baseline_of(&self.font, line.y, line.height);
            for run in &line.runs {
                let mut x = run.x * s;
                for ch in run.text.chars() {
                    gpu.glyph(&self.font, ch, x, baseline, c.foreground);
                    x += self.font.advance * cells(ch) as f32;
                }
            }
        }
        for r in &frame.carets {
            rect(gpu, r, c.caret);
        }
        // Gutter: line numbers over a panel that hides text scrolled under it.
        let gutter = frame.gutter_width;
        gpu.rect(0.0, 0.0, gutter * s, height as f32, c.gutter);
        let primary_line = self.doc.rope().char_to_line(selections.primary().head);
        for line in frame.lines.iter().filter(|l| l.row == 0) {
            let number = (line.line + 1).to_string();
            let color = if line.line == primary_line { c.line_number_active } else { c.line_number };
            let baseline = baseline_of(&self.font, line.y, line.height);
            let right = (gutter - 3.5 * self.view.metrics.char_width) * s;
            let mut x = right - number.len() as f32 * self.font.advance;
            for ch in number.chars() {
                gpu.glyph(&self.font, ch, x, baseline, color);
                x += self.font.advance;
            }
        }
        let content = self.view.content_height(self.doc.rope()) as f32;
        let h = self.view.height;
        if content > h {
            let thumb = (h * h / content).max(20.0);
            let top = self.view.scroll_top() as f32 / (content - h) * (h - thumb);
            gpu.rect((self.view.width - 10.0) * s, top * s, 10.0 * s, thumb * s, c.scrollbar);
        }
        gpu.present(c.background);
        let _ = (width, self.platform);
    }
}

/// Cells a char takes, as the view counts them.
fn cells(c: char) -> usize {
    unicode_width::UnicodeWidthChar::width(c).unwrap_or(1).max(1)
}

/// The keymap's view of a key press: the DOM's `key` values, lowercased, without Shift applied.
/// None for modifier keys alone.
pub fn key_press(key_without_modifiers: &Key, modifiers: ModifiersState) -> Option<KeyPress> {
    let name = match key_without_modifiers {
        Key::Character(s) => s.to_lowercase(),
        Key::Named(named) => named_key(*named)?.to_owned(),
        _ => return None,
    };
    Some(KeyPress {
        ctrl: modifiers.control_key(),
        shift: modifiers.shift_key(),
        alt: modifiers.alt_key(),
        meta: modifiers.super_key(),
        key: name,
    })
}

fn named_key(key: NamedKey) -> Option<&'static str> {
    Some(match key {
        NamedKey::ArrowUp => "arrowup",
        NamedKey::ArrowDown => "arrowdown",
        NamedKey::ArrowLeft => "arrowleft",
        NamedKey::ArrowRight => "arrowright",
        NamedKey::Enter => "enter",
        NamedKey::Tab => "tab",
        NamedKey::Space => " ",
        NamedKey::Backspace => "backspace",
        NamedKey::Delete => "delete",
        NamedKey::Escape => "escape",
        NamedKey::Home => "home",
        NamedKey::End => "end",
        NamedKey::PageUp => "pageup",
        NamedKey::PageDown => "pagedown",
        NamedKey::Insert => "insert",
        _ => return None,
    })
}
