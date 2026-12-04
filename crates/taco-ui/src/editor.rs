//! The Rustaco text area as one element of the UI.
//!
//! Rustaco does the editing (`rustaco-core`), the layout of rows and the painting order
//! (`rustaco-view`) and the input logic (`rustaco-input`). This module supplies the two things
//! Rustaco leaves to its host: a [`Painter`] that draws into a [`Scene`] with fonts from the
//! text system, and the conversion of the UI's events into Rustaco's [`InputEvent`]s.
//! Nothing of Rustaco is copied here.

use std::ops::Range;
use std::time::Duration;

use rustaco_core::{DecorationId, Document, Platform, Stickiness, line_len};
use rustaco_input::access::{self, AccessDiagnostic, AccessOptions, AccessSnapshot, Severity};
use rustaco_input::ime::{DEFAULT_CONTEXT, ImeState, ImeWindow};
use rustaco_input::{
    Button as RButton, ImeEvent, InputController, InputEvent, KeyEvent, Modifiers as RModifiers, PointerEvent,
    PointerKind, Response, TouchEvent, TouchPhase, WheelEvent,
};
use rustaco_view::paint::{
    Align, GlyphRun, Layer, Painter, Palette, Rgba, Scene as FrameScene, TextStyle as SyntaxStyle, paint_frame_with,
};
use rustaco_view::{Metrics, Plain, Rect as ViewRect, Styler, View};
use taco_render::{Color, Rect, Scene, TextStyle, TextSystem};

use crate::a11y::{TextLine, TextLines};
use crate::input::{Button, Keystroke, Modifiers, TextInput};
use crate::theme::{ReaderProfile, Theme};

/// Font size of the text area, in logical pixels, and the height of a row.
const FONT_SIZE: f32 = 13.0;
const ROW_HEIGHT: f32 = 20.0;

/// The keys that leave the text alone: movement, selection and copy. A read-only editor ignores
/// every other key, including the ones that type.
fn key_keeps_text(key: &Keystroke) -> bool {
    let name = key.key.as_str();
    let motion = matches!(name, "left" | "right" | "up" | "down" | "home" | "end" | "pageup" | "pagedown" | "escape");
    let command = key.mods.ctrl && matches!(name, "a" | "c" | "insert");
    motion || command
}

/// The owner of the decorations Taco puts on a model (an id the host picks, above 2^20).
const DECORATION_OWNER: u32 = 0x7AC0_0000;

/// How serious a diagnostic underlined in the text is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Hint,
}

impl DiagnosticSeverity {
    fn kind(self) -> u32 {
        DECORATION_OWNER + 1 + self as u32
    }
}

/// What one view of a document owns: where the carets are, how far it is scrolled and how big it
/// was drawn. Two views of the same document (the same file in two editor panels) share the text,
/// the undo history and the marks, and each has its own [`ViewState`]; the editor holds the state
/// of one of them at a time and the application swaps the others in (see `ViewSlot`).
#[derive(Clone, Debug)]
pub struct ViewState {
    pub selections: rustaco_core::Selections,
    pub scroll_top: f64,
    pub scroll_left: f32,
    pub width: f32,
    pub height: f32,
}

pub struct RustacoEditor {
    pub doc: Document,
    pub view: View,
    input: InputController,
    palette: Palette,
    /// Colours of the style ids a [`Styler`] hands out; kept across theme switches.
    syntax_styles: Vec<SyntaxStyle>,
    /// Syntax colouring (or any other per-line styling) supplied by the application.
    styler: Option<Box<dyn Styler>>,
    style: TextStyle,
    /// Name shown to assistive technology.
    pub label: String,
    /// When the caret last moved, in UI clock seconds: the blink restarts from it.
    caret_epoch: f64,
    /// A gesture or inertia is running: the host keeps asking for frames.
    pub animating: bool,
    /// Underline colours for errors, warnings and hints.
    diagnostic_colors: [Rgba; 3],
    /// The messages of the diagnostics, for the accessibility data at the caret.
    diagnostic_messages: Vec<(DecorationId, DiagnosticSeverity, String)>,
    /// A long press fired since the host last looked (it is detected while time passes).
    pub long_pressed: bool,
    /// The text cannot be changed: moving, selecting and copying still work. A device that lost
    /// its session lease is read-only until it forks (spec 6.2).
    pub read_only: bool,
}

impl RustacoEditor {
    /// A text area for `text`. `fonts` measures the monospace cell.
    pub fn new(text: &str, label: &str, fonts: &mut TextSystem, theme: &Theme) -> RustacoEditor {
        let style = TextStyle::mono(FONT_SIZE).line_height(ROW_HEIGHT);
        let char_width = fonts.shape("MMMMMMMMMMMMMMMMMMMM", &style, None).width / 20.0;
        let mut editor = RustacoEditor {
            doc: Document::new(text),
            view: View::new(Metrics::new(char_width, ROW_HEIGHT), 400.0, 300.0),
            input: InputController::new(platform()),
            palette: Palette::default(),
            syntax_styles: Vec::new(),
            styler: None,
            style,
            label: label.to_owned(),
            caret_epoch: 0.0,
            animating: false,
            diagnostic_colors: [0; 3],
            diagnostic_messages: Vec::new(),
            long_pressed: false,
            read_only: false,
        };
        editor.set_theme(theme);
        editor
    }

    pub fn set_theme(&mut self, theme: &Theme) {
        let paper = theme.paper;
        let rgba = |c: Color| u32::from_be_bytes([c.r, c.g, c.b, c.a]);
        let muted = theme.text_muted.over(paper);
        let mut p = Palette::default();
        p.background = rgba(paper);
        p.gutter = rgba(paper);
        p.foreground = rgba(theme.text);
        p.selection = rgba(theme.selection.over(paper));
        // Half of the hover step: the full step is the colour of the tab strip, and line 1 right
        // under the strip would run into it.
        p.current_line = rgba(paper.mix(theme.hover.over(paper), 0.5));
        p.caret = rgba(theme.text);
        p.line_number = rgba(muted);
        p.line_number_active = rgba(theme.text);
        p.scrollbar = rgba(theme.scroll_thumb);
        p.indent_guide = rgba(theme.line);
        p.styles = self.syntax_styles.clone();
        self.palette = p;
        self.diagnostic_colors = [rgba(theme.note), rgba(theme.accent), rgba(theme.text_muted.over(paper))];
    }

    /// Underlines `ranges` (char offsets) as diagnostics, replacing the ones set before. The
    /// ranges move with edits. Returns an id per range, in order, for [`Self::diagnostic_range`].
    pub fn set_diagnostics(&mut self, items: &[(Range<usize>, DiagnosticSeverity)]) -> Vec<DecorationId> {
        let len = self.doc.len_chars();
        let each = items.iter().map(|(r, s)| {
            let end = r.end.min(len);
            // An empty range still shows: it underlines the char after it, or the one before.
            let (start, end) = if r.start >= end {
                if end < len { (end, end + 1) } else { (end.saturating_sub(1), end) }
            } else {
                (r.start, end)
            };
            (start..end, s.kind())
        });
        self.doc.decorations_mut().set_each(DECORATION_OWNER, Stickiness::NeverGrows, each)
    }

    /// Attaches the message of each diagnostic (`ids` as `set_diagnostics` returned them) so that
    /// the accessibility data can say what is wrong at the caret.
    pub fn set_diagnostic_messages(&mut self, ids: &[DecorationId], items: &[(DiagnosticSeverity, String)]) {
        self.diagnostic_messages =
            ids.iter().zip(items).map(|(id, (severity, message))| (*id, *severity, message.clone())).collect();
    }

    /// Where a diagnostic is now, after the edits since it was set.
    pub fn diagnostic_range(&mut self, id: DecorationId) -> Option<Range<usize>> {
        self.doc.model().decorations.get(id).map(|d| d.range.clone())
    }

    /// The colours for the style ids of the styler, index 0 being plain text.
    pub fn set_syntax_styles(&mut self, styles: Vec<SyntaxStyle>) {
        self.palette.styles = styles.clone();
        self.syntax_styles = styles;
    }

    /// Per-line styling for the next frames (syntax highlighting); `None` draws plain text.
    pub fn set_styler(&mut self, styler: Option<Box<dyn Styler>>) {
        self.styler = styler;
    }

    /// The state of the view that is in the editor now.
    pub fn view_state(&self) -> ViewState {
        ViewState {
            selections: self.doc.selections().clone(),
            scroll_top: self.view.scroll_top(),
            scroll_left: self.view.scroll_left(),
            width: self.view.width,
            height: self.view.height,
        }
    }

    /// Puts `state` in the editor and returns the state that was there. Carets beyond the end of
    /// the text (it changed since the state was taken) are put at the end.
    pub fn swap_view_state(&mut self, state: ViewState) -> ViewState {
        let before = self.view_state();
        let len = self.doc.len_chars();
        let mut selections = state.selections;
        if selections.iter().any(|s| s.anchor > len || s.head > len) {
            selections = rustaco_core::Selections::single(rustaco_core::Selection::cursor(len));
        }
        self.doc.set_selections(selections);
        self.view.resize(state.width, state.height);
        self.view.scroll_to(self.doc.rope(), state.scroll_top, state.scroll_left);
        before
    }

    pub fn set_viewport(&mut self, width: f32, height: f32) {
        if self.view.width != width || self.view.height != height {
            self.view.resize(width, height);
        }
    }

    fn duration(now: f64) -> Duration {
        Duration::from_secs_f64(now.max(0.0))
    }

    // ---- input ----

    /// A key no UI binding took. `text` is what the key types (none with Ctrl held). Clipboard
    /// requests in the response are for the caller to carry out.
    pub fn key(&mut self, key: &Keystroke, text: Option<&str>) -> Response {
        if self.read_only && !key_keeps_text(key) {
            return Response::default();
        }
        let mut event = KeyEvent::new(key.key.clone(), rmods(key.mods));
        if let Some(t) = text {
            event = event.with_text(t);
        }
        self.input.handle(&mut self.doc, &mut self.view, InputEvent::Key(event))
    }

    /// Text from a soft keyboard or an IME.
    pub fn text(&mut self, input: &TextInput) -> Response {
        if self.read_only {
            return Response::default();
        }
        let event = match input {
            TextInput::Insert(s) => InputEvent::Ime(ImeEvent::Commit(s.clone())),
            TextInput::Preedit(s) => InputEvent::Ime(ImeEvent::Preedit { text: s.clone(), cursor: None }),
            TextInput::DeleteLeft(n) => {
                let mut last = Response::default();
                for _ in 0..*n {
                    last = self.input.handle(
                        &mut self.doc,
                        &mut self.view,
                        InputEvent::Key(KeyEvent::new("backspace", RModifiers::NONE)),
                    );
                }
                return last;
            }
        };
        self.input.handle(&mut self.doc, &mut self.view, event)
    }

    /// A mouse event at (`x`, `y`) relative to the text area.
    pub fn pointer(&mut self, kind: PointerPhaseKind, x: f32, y: f32, mods: Modifiers, now: f64) -> Response {
        let kind = match kind {
            PointerPhaseKind::Down(b) => PointerKind::Down(rbutton(b)),
            PointerPhaseKind::Move => PointerKind::Move,
            PointerPhaseKind::Up(b) => PointerKind::Up(rbutton(b)),
        };
        let mut e = PointerEvent::new(kind, x, y, Self::duration(now));
        e.modifiers = rmods(mods);
        self.input.handle(&mut self.doc, &mut self.view, InputEvent::Pointer(e))
    }

    /// A finger: gestures (tap, drag with inertia, long press, handles) are Rustaco's.
    pub fn touch(&mut self, id: u64, phase: TouchPhase, x: f32, y: f32, now: f64) -> Response {
        let e = TouchEvent { id, phase, x, y, time: Self::duration(now) };
        let r = self.input.handle(&mut self.doc, &mut self.view, InputEvent::Touch(e));
        self.animating = r.animating;
        r
    }

    pub fn wheel(&mut self, dx: f32, dy: f32) -> Response {
        self.input.handle(&mut self.doc, &mut self.view, InputEvent::Wheel(WheelEvent { dx, dy }))
    }

    /// Advances gestures and inertia; true while they continue.
    pub fn tick(&mut self, now: f64) -> bool {
        let r = self.input.tick(&mut self.doc, &mut self.view, Self::duration(now));
        self.animating = r.animating;
        self.long_pressed |= r.long_press;
        r.redraw || r.animating
    }

    /// Pastes `text` (after a response with `paste` set).
    pub fn paste(&mut self, text: &str) {
        if self.read_only {
            return;
        }
        self.input.paste(&mut self.doc, &mut self.view, text);
    }

    /// Restarts the caret blink at `now`.
    pub fn touch_caret(&mut self, now: f64) {
        self.caret_epoch = now;
    }

    // ---- IME surrounding text ----

    /// The window of text to give the platform's input method now.
    pub fn ime_window(&self) -> ImeWindow {
        self.input.ime_window(&self.doc, DEFAULT_CONTEXT)
    }

    /// The input method changed its copy of the text: make the same change here.
    pub fn ime_apply(&mut self, window: &ImeWindow, new: &ImeState) -> Response {
        if self.read_only {
            return Response::default();
        }
        self.input.ime_apply(&mut self.doc, &mut self.view, window, new)
    }

    /// Where the primary caret is in the text area, logical pixels.
    pub fn caret_rect(&self) -> Option<Rect> {
        let r = self.view.position_rect(self.doc.rope(), self.doc.selections().primary().head)?;
        Some(Rect::new(r.x, r.y, r.width, r.height))
    }

    /// The char under a point of the text area (relative to its top left), none beyond the end
    /// of a line or in the gutter.
    pub fn char_at(&self, x: f32, y: f32) -> Option<usize> {
        let rope = self.doc.rope();
        let at = self.view.hit_test(rope, x, y);
        let rect = self.view.position_rect(rope, at)?;
        let cw = self.view.metrics.char_width;
        if y < rect.y || y >= rect.y + rect.height || x < self.view.gutter_width(rope) {
            return None;
        }
        // The caret position is between two chars: the pointer is on the one it is nearer.
        let on = if x < rect.x && at > 0 { at - 1 } else { at };
        let on_rect = self.view.position_rect(rope, on)?;
        let past_end = on >= rope.len_chars() || matches!(rope.char(on), '\n' | '\r');
        (!past_end && x >= on_rect.x - cw * 0.01 && x < on_rect.x + cw * 1.01).then_some(on)
    }

    // ---- accessibility ----

    /// The caret line, the selection, the word at the caret and the diagnostic under it, as plain
    /// data.
    pub fn accessibility(&self) -> AccessSnapshot {
        access::snapshot(&self.doc, &self.access_diagnostics(), &AccessOptions::default())
    }

    /// The diagnostics with their current ranges (they move with edits).
    fn access_diagnostics(&self) -> Vec<AccessDiagnostic> {
        let decorations = &self.doc.model().decorations;
        self.diagnostic_messages
            .iter()
            .filter_map(|(id, severity, message)| {
                let range = decorations.get(*id)?.range.clone();
                let severity = match severity {
                    DiagnosticSeverity::Error => Severity::Error,
                    DiagnosticSeverity::Warning => Severity::Warning,
                    DiagnosticSeverity::Hint => Severity::Hint,
                };
                Some(AccessDiagnostic::new(range, severity, message.clone()))
            })
            .collect()
    }

    /// The lines a screen reader can move through: the visible ones and a margin round them and
    /// the caret, up to a limit, with the selection as offsets of the document. A profile with a
    /// caret window exposes only that many lines on each side of the caret.
    pub fn access_lines(&self, profile: &ReaderProfile) -> TextLines {
        const MARGIN: usize = 8;
        const MOST_LINES: usize = 300;
        // A longer line is cut: a run per minified line would cost more than it helps.
        const MOST_CHARS: usize = 4000;
        let rope = self.doc.rope();
        let total = rope.len_lines();
        let selection = self.doc.selections().primary();
        let focus_line = rope.char_to_line(selection.head);
        let visible = self.view.visible_lines(rope);
        let (mut first, mut last) = match profile.caret_window {
            Some(n) => (focus_line.saturating_sub(n), (focus_line + 1 + n).min(total)),
            None => (
                visible.start.min(focus_line).saturating_sub(MARGIN),
                (visible.end.max(focus_line + 1) + MARGIN).min(total),
            ),
        };
        if last - first > MOST_LINES {
            first = focus_line.saturating_sub(MOST_LINES / 2);
            last = (first + MOST_LINES).min(total);
        }
        let scroll = self.view.scroll_top();
        let lines = (first..last)
            .map(|line| {
                let start = rope.line_to_char(line);
                let len = line_len(rope, line);
                let next = if line + 1 < total { rope.line_to_char(line + 1) } else { rope.len_chars() };
                TextLine {
                    number: line,
                    start,
                    text: rope.slice(start..start + len.min(MOST_CHARS)).to_string(),
                    breaks: rope.slice(start + len..next).to_string(),
                    top: (self.view.line_top(line) - scroll) as f32,
                    height: self.view.line_height(line),
                }
            })
            .collect();
        TextLines {
            lines,
            filler: profile.line_end_filler,
            anchor: selection.anchor,
            focus: selection.head,
            left: self.view.gutter_width(rope),
            cell: self.view.metrics.char_width,
        }
    }

    /// Selects from `anchor` to `focus` (chars) and brings the focus into view: what an assistive
    /// technology asks for when it moves its cursor.
    pub fn select(&mut self, anchor: usize, focus: usize) {
        let len = self.doc.len_chars();
        let (anchor, focus) = (anchor.min(len), focus.min(len));
        self.doc.set_selections(rustaco_core::Selections::single(rustaco_core::Selection::new(anchor, focus)));
        self.view.reveal(self.doc.rope(), focus);
    }

    // ---- painting ----

    /// Paints the text area into `scene` inside `rect`. `focused` and `now` drive the caret
    /// blink; `reduced_motion` keeps the caret steady. Returns when the caret toggles next.
    pub fn paint(
        &mut self,
        scene: &mut Scene,
        fonts: &mut TextSystem,
        rect: Rect,
        focused: bool,
        now: f64,
        reduced_motion: bool,
    ) -> Option<f64> {
        self.set_viewport(rect.w, rect.h);
        let selections = self.doc.selections().clone();
        let frame = match &self.styler {
            Some(styler) => self.view.layout(self.doc.model(), &selections, styler.as_ref()),
            None => self.view.layout(self.doc.model(), &selections, &Plain),
        };
        let rope = self.doc.rope();
        let content = self.view.content_height(rope) as f32;
        let h = self.view.height;
        let thumb = (content > h).then(|| {
            let thumb = (h * h / content).max(20.0);
            (self.view.scroll_top() as f32 / (content - h) * (h - thumb), thumb)
        });
        let (caret_visible, next) = if !focused {
            (false, None)
        } else if reduced_motion {
            (true, None)
        } else {
            let phase = ((now - self.caret_epoch).max(0.0) / 0.53) as u64;
            (phase.is_multiple_of(2), Some(self.caret_epoch + (phase + 1) as f64 * 0.53))
        };
        let decorations = self.view.decoration_rects(self.doc.model());
        let diagnostic_colors = self.diagnostic_colors;
        let mut s = FrameScene::new(&frame, &self.palette, self.view.metrics, self.view.width, h);
        s.primary_line = rope.char_to_line(selections.primary().head);
        s.caret_visible = caret_visible;
        s.vertical_thumb = thumb;
        let mut painter = ScenePainter {
            scene,
            fonts,
            origin: (rect.x, rect.y),
            style: self.style.clone(),
            char_width: self.view.metrics.char_width,
        };
        paint_frame_with(&mut painter, &s, &mut |layer, p| {
            if layer != Layer::OverText {
                return;
            }
            for (r, kind) in &decorations {
                if let Some(i) = kind.checked_sub(DECORATION_OWNER + 1).filter(|i| *i < 3) {
                    p.underline(r, 2, diagnostic_colors[i as usize]);
                }
            }
        });
        next
    }
}

/// Mouse phases with the button, for [`RustacoEditor::pointer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerPhaseKind {
    Down(Button),
    Move,
    Up(Button),
}

fn platform() -> Platform {
    if cfg!(target_os = "macos") {
        Platform::Mac
    } else if cfg!(any(target_os = "linux", target_os = "android")) {
        Platform::Linux
    } else {
        Platform::Windows
    }
}

fn rmods(m: Modifiers) -> RModifiers {
    RModifiers { ctrl: m.ctrl, shift: m.shift, alt: m.alt, meta: m.meta }
}

fn rbutton(b: Button) -> RButton {
    match b {
        Button::Primary => RButton::Left,
        Button::Secondary => RButton::Right,
        Button::Middle => RButton::Middle,
    }
}

fn color(rgba: Rgba) -> Color {
    let [r, g, b, a] = rgba.to_be_bytes();
    Color::rgba(r, g, b, a)
}

/// Cells a char takes, as the view counts them.
fn cells(c: char) -> usize {
    unicode_width::UnicodeWidthChar::width(c).unwrap_or(1).max(1)
}

/// Rustaco's [`Painter`] over a [`Scene`]: rectangles are quads, glyph runs are shaped with
/// the monospace style, clips are scene clips.
struct ScenePainter<'a> {
    scene: &'a mut Scene,
    fonts: &'a mut TextSystem,
    origin: (f32, f32),
    style: TextStyle,
    char_width: f32,
}

impl Painter for ScenePainter<'_> {
    fn rect(&mut self, r: &ViewRect, c: Rgba) {
        self.scene.quad(Rect::new(self.origin.0 + r.x, self.origin.1 + r.y, r.width, r.height), color(c));
    }

    fn glyph_run(&mut self, run: &GlyphRun<'_>) {
        let mut style = self.style.clone();
        if run.bold {
            style.weight = 700;
        }
        style.italic = run.italic;
        let cells_total: usize = run.text.chars().map(cells).sum();
        let width = cells_total as f32 * self.char_width;
        let x0 = self.origin.0
            + run.x
            + match run.align {
                Align::Left => 0.0,
                Align::Center => -width / 2.0,
                Align::Right => -width,
            };
        let top = self.origin.1 + run.y - ROW_HEIGHT / 2.0;
        let c = color(run.color);
        if run.text.is_ascii() && !run.text.contains('\t') {
            let shaped = self.fonts.shape(run.text, &style, None);
            self.scene.text(&shaped, (x0, top), c);
        } else {
            // One glyph per char on the cell grid, so wide chars and fallback fonts do not
            // push the rest of the row off its columns.
            let mut x = x0;
            let mut buf = [0u8; 4];
            for ch in run.text.chars() {
                if !ch.is_whitespace() {
                    let shaped = self.fonts.shape(ch.encode_utf8(&mut buf), &style, None);
                    self.scene.text(&shaped, (x, top), c);
                }
                x += cells(ch) as f32 * self.char_width;
            }
        }
        if run.underline {
            self.scene.quad(Rect::new(x0, top + ROW_HEIGHT - 4.0, width, 1.0), c);
        }
    }

    /// A stepped wave of 2 px quads for style 2 (diagnostics), a line otherwise: a quad per
    /// pixel, as the default does, is too many for a long underlined range.
    fn underline(&mut self, r: &ViewRect, style: u8, c: Rgba) {
        let y = r.y + r.height - 3.0;
        if style != 2 {
            self.rect(&ViewRect { x: r.x, y: y + 1.0, width: r.width, height: 1.0 }, c);
            return;
        }
        let mut x = 0.0;
        let mut up = false;
        while x < r.width {
            let width = (r.width - x).min(2.0);
            self.rect(&ViewRect { x: r.x + x, y: if up { y } else { y + 1.0 }, width, height: 1.0 }, c);
            x += 2.0;
            up = !up;
        }
    }

    fn clip(&mut self, r: &ViewRect) {
        self.scene.push_clip(Rect::new(self.origin.0 + r.x, self.origin.1 + r.y, r.width, r.height));
    }

    fn unclip(&mut self) {
        self.scene.pop_clip();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Modifiers;

    #[test]
    fn a_read_only_editor_moves_and_selects_but_never_changes_its_text() {
        let mut fonts = TextSystem::new();
        let theme = Theme::dark();
        let mut e = RustacoEditor::new("one\ntwo\n", "t", &mut fonts, &theme);
        e.read_only = true;
        e.text(&TextInput::Insert("x".into()));
        e.key(&Keystroke::new("backspace", Modifiers::NONE), None);
        e.key(&Keystroke::new("a", Modifiers::NONE), Some("a"));
        e.key(&Keystroke::new("enter", Modifiers::NONE), None);
        e.paste("pasted");
        assert_eq!(e.doc.text(), "one\ntwo\n");
        e.key(&Keystroke::new("end", Modifiers::NONE), None);
        assert_eq!(e.doc.selections().primary().head, 3);
        e.read_only = false;
        e.text(&TextInput::Insert("x".into()));
        assert!(e.doc.text().contains('x'));
    }
}
