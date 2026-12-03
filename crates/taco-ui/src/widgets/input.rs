use std::rc::Rc;

use accesskit::Role;
use unicode_segmentation::UnicodeSegmentation;

use crate::a11y::Access;
use crate::context::{Cx, Entity};
use crate::element::{Element, Id, div, text};
use crate::input::{PointerPhase, TextInput};

/// The text of a single-line field, the caret and the selection (byte offsets at character
/// boundaries), the IME composition and the horizontal scroll.
#[derive(Clone, Debug, Default)]
pub struct InputState {
    pub text: String,
    pub caret: usize,
    /// The other end of the selection; equal to `caret` when nothing is selected.
    pub anchor: usize,
    /// Composition in progress, shown at the caret and not yet part of `text`.
    pub preedit: String,
    pub scroll_x: f32,
    /// Width of the text area of the field, from layout.
    view_width: f32,
    dragging: bool,
    /// When the caret last moved: the blink restarts there.
    pub blink_epoch: f64,
}

fn prev_boundary(text: &str, at: usize) -> usize {
    text[..at].grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
}

fn next_boundary(text: &str, at: usize) -> usize {
    text[at..].graphemes(true).next().map_or(at, |g| at + g.len())
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_left(text: &str, at: usize) -> usize {
    let head = &text[..at];
    let trimmed = head.trim_end_matches(|c: char| !is_word(c));
    let word = trimmed.trim_end_matches(is_word);
    word.len()
}

fn word_right(text: &str, at: usize) -> usize {
    let tail = &text[at..];
    let after_gap = tail.trim_start_matches(|c: char| !is_word(c));
    let after_word = after_gap.trim_start_matches(is_word);
    text.len() - after_word.len()
}

impl InputState {
    pub fn new(text: &str) -> InputState {
        InputState { text: text.into(), caret: text.len(), anchor: text.len(), ..InputState::default() }
    }

    pub fn selection(&self) -> (usize, usize) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }

    pub fn selected_text(&self) -> &str {
        let (a, b) = self.selection();
        &self.text[a..b]
    }

    fn moved(&mut self, now: f64) {
        self.blink_epoch = now;
    }

    fn move_to(&mut self, pos: usize, extend: bool, now: f64) {
        self.caret = pos.min(self.text.len());
        if !extend {
            self.anchor = self.caret;
        }
        self.moved(now);
    }

    pub fn move_left(&mut self, extend: bool, now: f64) {
        let (a, b) = self.selection();
        let pos = if !extend && a != b { a } else { prev_boundary(&self.text, self.caret) };
        self.move_to(pos, extend, now);
    }

    pub fn move_right(&mut self, extend: bool, now: f64) {
        let (a, b) = self.selection();
        let pos = if !extend && a != b { b } else { next_boundary(&self.text, self.caret) };
        self.move_to(pos, extend, now);
    }

    pub fn move_word_left(&mut self, extend: bool, now: f64) {
        self.move_to(word_left(&self.text, self.caret), extend, now);
    }

    pub fn move_word_right(&mut self, extend: bool, now: f64) {
        self.move_to(word_right(&self.text, self.caret), extend, now);
    }

    pub fn select_all(&mut self, now: f64) {
        self.anchor = 0;
        self.caret = self.text.len();
        self.moved(now);
    }

    /// Replaces the selection with `s` (newlines become spaces: the field has one line).
    pub fn insert(&mut self, s: &str, now: f64) {
        self.preedit.clear();
        let s = s.replace(['\n', '\r'], " ");
        let (a, b) = self.selection();
        self.text.replace_range(a..b, &s);
        self.caret = a + s.len();
        self.anchor = self.caret;
        self.moved(now);
    }

    fn delete_range(&mut self, from: usize, to: usize, now: f64) {
        self.text.replace_range(from..to, "");
        self.caret = from;
        self.anchor = from;
        self.moved(now);
    }

    pub fn backspace(&mut self, now: f64) {
        let (a, b) = self.selection();
        if a != b {
            self.delete_range(a, b, now);
        } else if a > 0 {
            self.delete_range(prev_boundary(&self.text, a), a, now);
        }
    }

    pub fn delete(&mut self, now: f64) {
        let (a, b) = self.selection();
        if a != b {
            self.delete_range(a, b, now);
        } else if a < self.text.len() {
            self.delete_range(a, next_boundary(&self.text, a), now);
        }
    }

    pub fn delete_word_left(&mut self, now: f64) {
        let (a, b) = self.selection();
        if a != b {
            self.delete_range(a, b, now);
        } else {
            self.delete_range(word_left(&self.text, a), a, now);
        }
    }

    pub fn delete_word_right(&mut self, now: f64) {
        let (a, b) = self.selection();
        if a != b {
            self.delete_range(a, b, now);
        } else {
            self.delete_range(a, word_right(&self.text, a), now);
        }
    }

    fn select_word_at(&mut self, at: usize, now: f64) {
        let start = word_left(&self.text, (at + 1).min(self.text.len()).max(at));
        let start = if self.text[start..].chars().next().is_some_and(is_word) { start } else { at };
        let end = start + self.text[start..].chars().take_while(|c| is_word(*c)).map(char::len_utf8).sum::<usize>();
        self.anchor = start;
        self.caret = end.max(at.min(self.text.len()));
        self.moved(now);
    }
}

/// Optional behaviour hooks of a field.
#[derive(Clone, Default)]
pub struct InputHooks {
    /// Enter was pressed.
    pub on_submit: Option<Rc<dyn Fn(&mut Cx, &str)>>,
    /// The text or the caret changed through the keyboard or the pointer.
    pub on_change: Option<Rc<dyn Fn(&mut Cx)>>,
    pub on_up: Option<Rc<dyn Fn(&mut Cx)>>,
    pub on_down: Option<Rc<dyn Fn(&mut Cx)>>,
    pub on_escape: Option<Rc<dyn Fn(&mut Cx)>>,
}

const PAD: f32 = 8.0;
const CARET_WIDTH: f32 = 1.5;

/// A single-line text field. Left, Right, Home, End, Backspace, Delete, word moves with Ctrl,
/// selection with Shift, select all, cut, copy and paste (through `Cx::clipboard` until the
/// platform has one), typed text, soft keyboard edits and IME composition. A click places the
/// caret, a double click selects a word, a triple click everything, a drag selects.
pub fn input(
    cx: &mut Cx,
    id: Id,
    label: &str,
    placeholder: &str,
    state: &Entity<InputState>,
    hooks: InputHooks,
) -> Element {
    input_with(cx, id, label, placeholder, state, hooks, InputLook::default())
}

/// How a field looks beyond the default: an icon before the text, a mono placeholder (for a hint
/// with a shortcut) and a strength below 1 for a field that rests dimmed.
pub struct InputLook {
    /// A 16 px icon at the left, inside the frame.
    pub icon: Option<Element>,
    /// The placeholder in mono 11 px instead of the text face.
    pub mono_placeholder: bool,
    /// Opacity of the frame, the text and the icon, 0 to 1.
    pub strength: f32,
}

impl Default for InputLook {
    fn default() -> InputLook {
        InputLook { icon: None, mono_placeholder: false, strength: 1.0 }
    }
}

/// [`input`] with a [`InputLook`].
pub fn input_with(
    cx: &mut Cx,
    id: Id,
    label: &str,
    placeholder: &str,
    state: &Entity<InputState>,
    hooks: InputHooks,
    look: InputLook,
) -> Element {
    let t = cx.theme.clone();
    let strength = look.strength;
    let style = t.ui_text().line_height(16.0);
    let focused = cx.is_focused(id);
    let now = cx.now();
    let (text_value, caret, anchor, preedit, scroll_x, view_width, epoch) = cx.read(state, |s| {
        (s.text.clone(), s.caret, s.anchor, s.preedit.clone(), s.scroll_x, s.view_width, s.blink_epoch)
    });
    let mut display = text_value.clone();
    display.insert_str(caret, &preedit);
    let caret_display = caret + preedit.len();
    let shaped = cx.text.shape(&display, &style, None);
    let caret_rect = shaped.caret_rect(caret_display);
    // Keep the caret in view: the scroll is a pure function of caret and width, written back
    // only when it changes.
    let room = (view_width - 2.0 * PAD).max(20.0);
    let mut want_scroll = scroll_x;
    if caret_rect.x - want_scroll > room {
        want_scroll = caret_rect.x - room;
    }
    if caret_rect.x - want_scroll < 0.0 {
        want_scroll = caret_rect.x;
    }
    want_scroll = want_scroll.clamp(0.0, (shaped.width - room + CARET_WIDTH).max(0.0));
    if (want_scroll - scroll_x).abs() > 0.5 {
        cx.update(state, |s, _| s.scroll_x = want_scroll);
    }
    let scroll_x = want_scroll;

    let h = t.control_height();
    let top = ((h - 2.0 - shaped.height) / 2.0).max(0.0);
    let (sel_a, sel_b) = (caret.min(anchor), caret.max(anchor));
    let mut inner = div().id(id.with("text")).h_full().grow(1.0).clip();
    if sel_a != sel_b && preedit.is_empty() {
        let (x0, x1) = (shaped.caret_rect(sel_a).x, shaped.caret_rect(sel_b).x);
        inner = inner.child(
            div().absolute(PAD - scroll_x + x0, top).w(x1 - x0).h(shaped.height).bg(t.selection.faded(strength)),
        );
    }
    if display.is_empty() {
        let hint = if look.mono_placeholder { t.small_mono() } else { style.clone() };
        let hint_top = ((h - 2.0 - 16.0) / 2.0).max(0.0);
        inner = inner.child(text(placeholder, hint, t.text_muted.faded(strength)).absolute(PAD, hint_top));
    } else {
        inner = inner.child(text(&display, style.clone(), t.text.faded(strength)).absolute(PAD - scroll_x, top));
    }
    let blink_on = if !focused {
        false
    } else if cx.settings.reduced_motion {
        true
    } else {
        let phase = ((now - epoch).max(0.0) / 0.53) as u64;
        cx.request_frame_at(epoch + (phase + 1) as f64 * 0.53);
        phase.is_multiple_of(2)
    };
    let mut caret_el = div()
        .id(id.with("caret"))
        .absolute(PAD - scroll_x + caret_rect.x, top)
        .w(CARET_WIDTH)
        .h(shaped.height)
        .hit_transparent();
    if blink_on {
        caret_el = caret_el.bg(t.text.faded(strength));
    }
    inner = inner.child(caret_el).on_layout({
        let st = *state;
        move |cx, rect| {
            if (cx.read(&st, |s| s.view_width) - rect.w).abs() > 0.5 {
                cx.update(&st, |s, _| s.view_width = rect.w);
            }
        }
    });

    // Handlers.
    let act = |f: fn(&mut InputState, f64)| {
        let st = *state;
        let hooks = hooks.clone();
        move |cx: &mut Cx| {
            let now = cx.now();
            cx.update(&st, |s, _| f(s, now));
            if let Some(c) = &hooks.on_change {
                c(cx);
            }
        }
    };
    let (st_text, hooks_text) = (*state, hooks.clone());
    let (st_ptr, hooks_ptr) = (*state, hooks.clone());
    let (st_copy, st_cut, st_paste) = (*state, *state, *state);
    let (hooks_cut, hooks_paste) = (hooks.clone(), hooks.clone());
    let st_submit = *state;
    let (h_submit, h_up, h_down, h_esc) =
        (hooks.on_submit.clone(), hooks.on_up.clone(), hooks.on_down.clone(), hooks.on_escape.clone());
    let selectable_style = style;

    div()
        .id(id)
        .focusable()
        .key_context("Input")
        .row()
        .items_center()
        .h(h)
        .w_full()
        .bg(t.paper)
        .border(t.line_strong.faded(strength))
        .focus_ring(t.focus)
        .children(look.icon.map(|icon| div().row().items_center().pl(8.0).no_shrink().child(icon)))
        .child(inner)
        .on_text(move |cx, input| {
            let now = cx.now();
            cx.update(&st_text, |s, _| match input {
                TextInput::Insert(x) => s.insert(x, now),
                TextInput::DeleteLeft(n) => {
                    for _ in 0..*n {
                        s.backspace(now);
                    }
                }
                TextInput::Preedit(p) => {
                    s.preedit = p.replace(['\n', '\r'], " ");
                    s.moved(now);
                }
            });
            if let Some(c) = &hooks_text.on_change {
                c(cx);
            }
        })
        .on_pointer(move |cx, p| {
            let now = cx.now();
            let style = selectable_style.clone();
            let (display, caret_at) = cx.read(&st_ptr, |s| {
                let mut d = s.text.clone();
                d.insert_str(s.caret, &s.preedit);
                (d, s.caret)
            });
            let _ = caret_at;
            let shaped = cx.text.shape(&display, &style, None);
            cx.update(&st_ptr, |s, _| {
                let at = shaped.index_at(p.local_x - PAD + s.scroll_x, 4.0).min(s.text.len());
                // The composition is shown inline: a point inside it maps to the caret.
                let at = if at > s.caret + s.preedit.len() { at - s.preedit.len() } else { at.min(s.caret) };
                match p.phase {
                    PointerPhase::Down => {
                        s.dragging = true;
                        match p.clicks {
                            2 => s.select_word_at(at, now),
                            3 => s.select_all(now),
                            _ => s.move_to(at, p.mods.shift, now),
                        }
                    }
                    PointerPhase::Move => {
                        if s.dragging {
                            s.move_to(at, true, now);
                        }
                    }
                    PointerPhase::Up => s.dragging = false,
                }
            });
            if let Some(c) = &hooks_ptr.on_change {
                c(cx);
            }
        })
        .on_action("input::left", act(|s, n| s.move_left(false, n)))
        .on_action("input::right", act(|s, n| s.move_right(false, n)))
        .on_action("input::select_left", act(|s, n| s.move_left(true, n)))
        .on_action("input::select_right", act(|s, n| s.move_right(true, n)))
        .on_action("input::word_left", act(|s, n| s.move_word_left(false, n)))
        .on_action("input::word_right", act(|s, n| s.move_word_right(false, n)))
        .on_action("input::select_word_left", act(|s, n| s.move_word_left(true, n)))
        .on_action("input::select_word_right", act(|s, n| s.move_word_right(true, n)))
        .on_action("input::home", act(|s, n| s.move_to(0, false, n)))
        .on_action("input::end", act(|s, n| s.move_to(s.text.len(), false, n)))
        .on_action("input::select_home", act(|s, n| s.move_to(0, true, n)))
        .on_action("input::select_end", act(|s, n| s.move_to(s.text.len(), true, n)))
        .on_action("input::backspace", act(|s, n| s.backspace(n)))
        .on_action("input::delete", act(|s, n| s.delete(n)))
        .on_action("input::delete_word_left", act(|s, n| s.delete_word_left(n)))
        .on_action("input::delete_word_right", act(|s, n| s.delete_word_right(n)))
        .on_action("input::select_all", act(|s, n| s.select_all(n)))
        .on_action("input::copy", move |cx| {
            let sel = cx.read(&st_copy, |s| s.selected_text().to_owned());
            if !sel.is_empty() {
                cx.set_clipboard(sel);
            }
        })
        .on_action("input::cut", move |cx| {
            let now = cx.now();
            let sel = cx.read(&st_cut, |s| s.selected_text().to_owned());
            if !sel.is_empty() {
                cx.set_clipboard(sel);
                cx.update(&st_cut, |s, _| s.insert("", now));
                if let Some(c) = &hooks_cut.on_change {
                    c(cx);
                }
            }
        })
        .on_action("input::paste", move |cx| {
            let now = cx.now();
            let clip = cx.clipboard().to_owned();
            cx.update(&st_paste, |s, _| s.insert(&clip, now));
            if let Some(c) = &hooks_paste.on_change {
                c(cx);
            }
        })
        .on_action("input::submit", move |cx| {
            if let Some(f) = &h_submit {
                let value = cx.read(&st_submit, |s| s.text.clone());
                f(cx, &value);
            }
        })
        .on_action("input::up", move |cx| {
            if let Some(f) = &h_up {
                f(cx);
            }
        })
        .on_action("input::down", move |cx| {
            if let Some(f) = &h_down {
                f(cx);
            }
        })
        .on_action("input::escape", move |cx| {
            if let Some(f) = &h_esc {
                f(cx);
            }
        })
        .on_set_selection({
            let st = *state;
            move |cx, anchor, focus| {
                let now = cx.now();
                cx.update(&st, |s, _| {
                    let byte = |chars: usize| s.text.char_indices().nth(chars).map_or(s.text.len(), |(i, _)| i);
                    (s.anchor, s.caret) = (byte(anchor), byte(focus));
                    s.moved(now);
                });
            }
        })
        .access({
            let chars_anchor = text_value[..anchor].chars().count();
            let chars_caret = text_value[..caret].chars().count();
            Access::new(Role::TextInput).label(label).placeholder(placeholder).value(text_value.clone()).text_run(
                text_value,
                chars_anchor,
                chars_caret,
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_replaces_the_selection_and_moves_the_caret() {
        let mut s = InputState::new("hello world");
        s.anchor = 0;
        s.caret = 5;
        s.insert("bye", 0.0);
        assert_eq!(s.text, "bye world");
        assert_eq!((s.caret, s.anchor), (3, 3));
    }

    #[test]
    fn backspace_removes_a_whole_grapheme() {
        let mut s = InputState::new("a\u{1F44D}\u{1F3FD}");
        s.backspace(0.0);
        assert_eq!(s.text, "a");
        let mut s = InputState::new("e\u{301}");
        s.backspace(0.0);
        assert_eq!(s.text, "");
    }

    #[test]
    fn word_moves_skip_punctuation() {
        let s = "let foo_bar = 1;";
        assert_eq!(word_left(s, s.len()), 14);
        assert_eq!(word_left(s, 11), 4);
        assert_eq!(word_right(s, 0), 3);
        assert_eq!(word_right(s, 3), 11);
    }

    #[test]
    fn left_with_a_selection_goes_to_its_start() {
        let mut s = InputState::new("abcdef");
        s.anchor = 4;
        s.caret = 2;
        s.move_right(false, 0.0);
        assert_eq!((s.caret, s.anchor), (4, 4));
    }

    #[test]
    fn newlines_pasted_into_the_field_become_spaces() {
        let mut s = InputState::new("");
        s.insert("a\nb", 0.0);
        assert_eq!(s.text, "a b");
    }

    #[test]
    fn selection_survives_multibyte_text() {
        let mut s = InputState::new("zażółć");
        s.select_all(0.0);
        assert_eq!(s.selected_text(), "zażółć");
        s.delete(0.0);
        assert_eq!(s.text, "");
    }
}
