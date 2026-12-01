//! The Rustaco text area as one element of the UI.
//!
//! Rustaco does the editing (`rustaco-core`), the layout of rows and the painting order
//! (`rustaco-view`) and the input logic (`rustaco-input`). This module supplies the two things
//! Rustaco leaves to its host: a [`Painter`] that draws into a [`Scene`] with fonts from the
//! text system, and the conversion of the UI's events into Rustaco's [`InputEvent`]s.
//! Nothing of Rustaco is copied here.

use std::time::Duration;

use rustaco_core::{Document, Platform};
use rustaco_input::access::{self, AccessOptions, AccessSnapshot};
use rustaco_input::ime::{DEFAULT_CONTEXT, ImeState, ImeWindow};
use rustaco_input::{
    Button as RButton, ImeEvent, InputController, InputEvent, KeyEvent, Modifiers as RModifiers, PointerEvent,
    PointerKind, Response, TouchEvent, TouchPhase, WheelEvent,
};
use rustaco_view::paint::{
    Align, GlyphRun, Painter, Palette, Rgba, Scene as FrameScene, TextStyle as SyntaxStyle, paint_frame,
};
use rustaco_view::{Metrics, Plain, Rect as ViewRect, Styler, View};
use taco_render::{Color, Rect, Scene, TextStyle, TextSystem};

use crate::input::{Button, Keystroke, Modifiers, TextInput};
use crate::theme::Theme;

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
        p.current_line = rgba(theme.hover.over(paper));
        p.caret = rgba(theme.text);
        p.line_number = rgba(muted);
        p.line_number_active = rgba(theme.text);
        p.scrollbar = rgba(theme.scroll_thumb);
        p.indent_guide = rgba(theme.line);
        p.styles = self.syntax_styles.clone();
        self.palette = p;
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

    // ---- accessibility ----

    /// The caret line, the selection and the word at the caret, as plain data.
    pub fn accessibility(&self) -> AccessSnapshot {
        access::snapshot(&self.doc, &[], &AccessOptions::default())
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
        paint_frame(&mut painter, &s);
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
        e.key(&Keystroke::new("down", Modifiers::NONE), None);
        assert_eq!(e.doc.rope().char_to_line(e.doc.selections().primary().head), 1);
        e.read_only = false;
        e.text(&TextInput::Insert("x".into()));
        assert!(e.doc.text().contains('x'));
    }
}
