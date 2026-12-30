//! Read-only selectable and copyable wrapped text for the agent chat transcript, plus fenced code
//! block parsing.
//!
//! Uses `object-kit-apps`'s own `TextSystem::shape` / `ShapedText::index_at` /
//! `ShapedText::caret_rect` and `canvas` primitives so every chat transcript block (user messages,
//! agent prose, code blocks, tool output, plans, errors) wraps naturally, supports mouse and touch
//! selection, keyboard navigation (`Shift` + arrows, `Home`, `End`, `Ctrl+A`, `Ctrl+C`), context
//! menus (`Copy`, `Copy message`, `Select all`), and read-only AccessKit `TextInput` exposure.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use taco_render::{Color, Rect, Scene, ShapedText, TextStyle, TextSystem};
use taco_ui::{Access, Button, Cx, Element, Entity, Id, PointerPhase, Role, Theme, TouchPhase, canvas, div};

/// Duration a finger stays still on selectable text before long-press selects the word and opens
/// the copy context menu.
const LONG_PRESS_SECS: f64 = 0.45;
const TOUCH_SLOP: f32 = 10.0;

/// One segment of an agent message: plain prose or a fenced code block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MessageSegment {
    Prose(String),
    Code { lang: Option<String>, code: String },
}

/// Splits a chat message into prose and fenced code blocks (```` ```lang ... ``` ````).
/// Preserves indentation inside code blocks and handles an unclosed trailing fence while streaming.
pub(crate) fn parse_message_segments(body: &str) -> Vec<MessageSegment> {
    let mut segments = Vec::new();
    let mut prose = String::new();
    let mut code = String::new();
    let mut in_code = false;
    let mut code_lang: Option<String> = None;

    for line in body.split('\n') {
        let trimmed = line.trim_start();
        if let Some(after) = trimmed.strip_prefix("```") {
            if !in_code {
                let text = prose.trim();
                if !text.is_empty() {
                    segments.push(MessageSegment::Prose(text.to_owned()));
                }
                prose.clear();
                let lang = after.trim();
                code_lang = (!lang.is_empty()).then(|| lang.to_owned());
                code.clear();
                in_code = true;
            } else {
                segments.push(MessageSegment::Code { lang: code_lang.take(), code: std::mem::take(&mut code) });
                in_code = false;
            }
        } else if in_code {
            if !code.is_empty() {
                code.push('\n');
            }
            code.push_str(line);
        } else {
            if !prose.is_empty() {
                prose.push('\n');
            }
            prose.push_str(line);
        }
    }

    if in_code {
        segments.push(MessageSegment::Code { lang: code_lang, code });
    } else {
        let text = prose.trim();
        if !text.is_empty() {
            segments.push(MessageSegment::Prose(text.to_owned()));
        }
    }

    if segments.is_empty() && !body.is_empty() {
        segments.push(MessageSegment::Prose(body.to_owned()));
    }
    segments
}

#[derive(Clone, Copy, Debug)]
struct TouchSelect {
    finger: u64,
    start: (f32, f32),
    last: (f32, f32),
    started_at: f64,
    moved: bool,
    selecting: bool,
}

/// Shared selection state for the currently active chat transcript. Only one text block holds a
/// selection at a time, avoiding per-message entity leaks as messages stream in.
#[derive(Clone, Debug, Default)]
pub(crate) struct ChatSelection {
    pub target: Option<Id>,
    pub anchor: usize,
    pub caret: usize,
    pub dragging: bool,
    pub widths: HashMap<Id, f32>,
    touch: Option<TouchSelect>,
    last_tap: Option<(Id, f64, (f32, f32), u32)>,
}

fn clamp_boundary(text: &str, idx: usize) -> usize {
    let mut i = idx.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn prev_char(text: &str, at: usize) -> usize {
    let at = clamp_boundary(text, at);
    text[..at].char_indices().next_back().map_or(0, |(i, _)| i)
}

fn next_char(text: &str, at: usize) -> usize {
    let at = clamp_boundary(text, at);
    text[at..].chars().next().map_or(at, |c| at + c.len_utf8())
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_left(text: &str, at: usize) -> usize {
    let at = clamp_boundary(text, at);
    let head = &text[..at];
    let trimmed = head.trim_end_matches(|c: char| !is_word_char(c));
    let word = trimmed.trim_end_matches(is_word_char);
    word.len()
}

fn word_right(text: &str, at: usize) -> usize {
    let at = clamp_boundary(text, at);
    let tail = &text[at..];
    let after_gap = tail.trim_start_matches(|c: char| !is_word_char(c));
    let after_word = after_gap.trim_start_matches(is_word_char);
    text.len() - after_word.len()
}

fn word_bounds_at(text: &str, at: usize) -> (usize, usize) {
    let at = clamp_boundary(text, at);
    if text.is_empty() {
        return (0, 0);
    }
    let probe = if at < text.len() { next_char(text, at) } else { at };
    let start = word_left(text, probe);
    let start = if text[start..].chars().next().is_some_and(is_word_char) { start } else { at };
    let end = start + text[start..].chars().take_while(|c| is_word_char(*c)).map(char::len_utf8).sum::<usize>();
    (start, end.max(at.min(text.len())))
}

impl ChatSelection {
    pub fn clear(&mut self) {
        self.target = None;
        self.anchor = 0;
        self.caret = 0;
        self.dragging = false;
        self.touch = None;
    }

    pub fn selection_in(&self, id: Id, text: &str) -> (usize, usize) {
        if self.target != Some(id) {
            return (0, 0);
        }
        let a = clamp_boundary(text, self.anchor);
        let b = clamp_boundary(text, self.caret);
        (a.min(b), a.max(b))
    }

    pub fn raw_offsets_in(&self, id: Id, text: &str) -> (usize, usize) {
        if self.target != Some(id) {
            return (0, 0);
        }
        (clamp_boundary(text, self.anchor), clamp_boundary(text, self.caret))
    }

    pub fn selected_text_in<'a>(&self, id: Id, text: &'a str) -> &'a str {
        let (a, b) = self.selection_in(id, text);
        &text[a..b]
    }

    pub fn select_all(&mut self, id: Id, text_len: usize) {
        self.target = Some(id);
        self.anchor = 0;
        self.caret = text_len;
        self.dragging = false;
    }

    pub fn move_to(&mut self, id: Id, pos: usize, extend: bool) {
        if self.target != Some(id) {
            self.target = Some(id);
            self.anchor = pos;
            self.caret = pos;
            return;
        }
        self.caret = pos;
        if !extend {
            self.anchor = pos;
        }
    }

    pub fn select_word(&mut self, id: Id, text: &str, at: usize) {
        let (a, b) = word_bounds_at(text, at);
        self.target = Some(id);
        self.anchor = a;
        self.caret = b;
    }
}

/// Computes one highlight rectangle per visual line covered by byte range `start..end` in `shaped`.
pub(crate) fn selection_rects(
    shaped: &ShapedText,
    text: &str,
    start: usize,
    end: usize,
    style: &TextStyle,
    fonts: &mut TextSystem,
    max_w: f32,
) -> Vec<Rect> {
    let start = clamp_boundary(text, start);
    let end = clamp_boundary(text, end);
    if start >= end {
        return Vec::new();
    }
    let mut rows: Vec<(f32, f32, f32, f32)> = Vec::new();
    let mut push_span = |y: f32, h: f32, x0: f32, x1: f32| {
        if x1 <= x0 + 0.1 {
            return;
        }
        if let Some(last) = rows.last_mut()
            && (last.0 - y).abs() < 1.5
        {
            last.1 = last.1.max(h);
            last.2 = last.2.min(x0);
            last.3 = last.3.max(x1);
        } else {
            rows.push((y, h, x0, x1));
        }
    };

    for (idx, ch) in text[start..end].char_indices() {
        let byte = start + idx;
        let next = byte + ch.len_utf8();
        let r0 = shaped.caret_rect(byte);
        let r1 = shaped.caret_rect(next);
        if (r0.y - r1.y).abs() < 1.5 {
            push_span(r0.y, r0.h, r0.x.min(r1.x), r0.x.max(r1.x));
        } else if ch == '\n' {
            push_span(r0.y, r0.h, r0.x, (r0.x + 4.0).min(max_w));
        } else {
            let mut buf = [0u8; 4];
            let cw = fonts.shape(ch.encode_utf8(&mut buf), style, None).width;
            push_span(r0.y, r0.h, r0.x, (r0.x + cw).min(max_w.max(r0.x + cw)));
        }
    }
    rows.into_iter().map(|(y, h, x0, x1)| Rect::new(x0, y, x1 - x0, h)).collect()
}

/// Hooks wired from the Agents panel into a selectable read-only chat text block.
#[derive(Clone)]
pub(crate) struct SelectableHooks {
    pub on_copy: Rc<dyn Fn(&mut Cx, String)>,
    pub on_context_menu: Rc<dyn Fn(&mut Cx, Rect, Option<String>, String, Id, usize)>,
    pub on_scroll: Rc<dyn Fn(&mut Cx, f32)>,
    /// The scrolling area the text lies in. A text outside it (as laid out in the last frame)
    /// paints nothing: a long chat paints the few messages on screen, not all of them.
    pub viewport: Option<Id>,
}

/// Whether a text at `rect` can be seen in the viewport of `hooks`.
fn on_screen(cx: &Cx, hooks: &SelectableHooks, rect: Rect) -> bool {
    let Some(vp) = hooks.viewport.and_then(|v| cx.rect_of(v)) else { return true };
    rect.y < vp.bottom() && rect.bottom() > vp.y && rect.x < vp.x + vp.w && rect.x + rect.w > vp.x
}

/// Read-only wrapped text block with mouse/touch selection, keyboard selection + `Ctrl+C`/`Ctrl+A`,
/// right-click/long-press context menu, and read-only AccessKit `Role::TextInput` exposure.
#[allow(clippy::too_many_arguments, reason = "selectable text needs its layout, styling, selection entity and hooks")]
pub(crate) fn selectable_text(
    cx: &mut Cx,
    id: Id,
    a11y_label: impl Into<String>,
    content: String,
    full_message: String,
    style: TextStyle,
    color: Color,
    fallback_width: f32,
    sel_entity: Entity<ChatSelection>,
    hooks: SelectableHooks,
) -> Element {
    let a11y_label = a11y_label.into();
    let t = cx.theme.clone();
    let known_w = cx.read(&sel_entity, |s| s.widths.get(&id).copied()).unwrap_or(fallback_width).max(60.0);
    let shaped = cx.text.shape(&content, &style, Some(known_w));
    let min_h = style.line_height.unwrap_or(style.size + 4.0);
    let height = shaped.height.max(min_h);

    let (anchor_b, caret_b) = cx.read(&sel_entity, |s| s.raw_offsets_in(id, &content));
    let chars_anchor = content[..anchor_b].chars().count();
    let chars_caret = content[..caret_b].chars().count();

    let text_paint = content.clone();
    let style_paint = style.clone();
    let sel_paint = sel_entity;
    let hooks_paint = hooks.clone();
    let surface = canvas(move |rect, scene, cx| {
        if !on_screen(cx, &hooks_paint, rect) {
            return;
        }
        let w = rect.w.max(60.0);
        let shaped = cx.text.shape(&text_paint, &style_paint, Some(w));
        let (sel_a, sel_b) = cx.read(&sel_paint, |s| s.selection_in(id, &text_paint));
        if sel_a != sel_b {
            let rects = selection_rects(&shaped, &text_paint, sel_a, sel_b, &style_paint, &mut cx.text, w);
            for r in rects {
                scene.quad(Rect::new(rect.x + r.x, rect.y + r.y, r.w, r.h), t.selection);
            }
        }
        scene.text(&shaped, (rect.x, rect.y), color);
        if cx.is_focused(id) && sel_a == sel_b {
            let (_, caret) = cx.read(&sel_paint, |s| s.raw_offsets_in(id, &text_paint));
            let c = shaped.caret_rect(caret);
            scene.quad(Rect::new(rect.x + c.x, rect.y + c.y, 1.5, c.h.max(min_h)), color.faded(0.8));
        }
    })
    .w_full()
    .h(height);

    // Pointer selection + right-click context menu.
    let (text_ptr, full_ptr, style_ptr, sel_ptr, hooks_ptr) =
        (content.clone(), full_message.clone(), style.clone(), sel_entity, hooks.clone());
    // Touch tap / long-press / horizontal-drag selection + vertical scroll forwarding.
    let (text_touch, full_touch, style_touch, sel_touch, hooks_touch) =
        (content.clone(), full_message.clone(), style.clone(), sel_entity, hooks.clone());
    // Keyboard movement, selection, Ctrl+A, Ctrl+C, Shift+F10 context menu.
    let (text_key, full_key, sel_key, hooks_key) = (content.clone(), full_message.clone(), sel_entity, hooks.clone());
    // AccessKit text selection.
    let (text_a11y, sel_a11y) = (content.clone(), sel_entity);
    let sel_layout = sel_entity;

    div()
        .id(id)
        .focusable()
        .key_context("ChatText")
        .w_full()
        .h(height)
        .no_shrink()
        .focus_ring(cx.theme.focus)
        .child(surface)
        .on_layout(move |cx, rect| {
            let prev = cx.read(&sel_layout, |s| s.widths.get(&id).copied()).unwrap_or(0.0);
            if rect.w > 1.0 && (prev - rect.w).abs() > 0.5 {
                cx.update(&sel_layout, |s, _| {
                    s.widths.insert(id, rect.w);
                });
            }
        })
        .on_pointer(move |cx, p| {
            if p.button == Button::Secondary {
                if p.phase == PointerPhase::Down {
                    let selected = cx.read(&sel_ptr, |s| {
                        let sel = s.selected_text_in(id, &text_ptr);
                        (!sel.is_empty()).then(|| sel.to_owned())
                    });
                    (hooks_ptr.on_context_menu)(
                        cx,
                        Rect::new(p.x, p.y, 1.0, 1.0),
                        selected,
                        full_ptr.clone(),
                        id,
                        text_ptr.len(),
                    );
                }
                return;
            }
            let w = cx.read(&sel_ptr, |s| s.widths.get(&id).copied()).unwrap_or(known_w).max(60.0);
            let shaped = cx.text.shape(&text_ptr, &style_ptr, Some(w));
            let at = clamp_boundary(&text_ptr, shaped.index_at(p.local_x.max(0.0), p.local_y.max(0.0)));
            cx.update(&sel_ptr, |s, _| match p.phase {
                PointerPhase::Down => {
                    s.dragging = true;
                    match p.clicks {
                        2 => s.select_word(id, &text_ptr, at),
                        3 => s.select_all(id, text_ptr.len()),
                        _ => s.move_to(id, at, p.mods.shift),
                    }
                }
                PointerPhase::Move => {
                    if s.dragging && s.target == Some(id) {
                        s.move_to(id, at, true);
                    }
                }
                PointerPhase::Up => {
                    s.dragging = false;
                }
            });
        })
        .on_touch(move |cx, touch| {
            let now = cx.now();
            let w = cx.read(&sel_touch, |s| s.widths.get(&id).copied()).unwrap_or(known_w).max(60.0);
            match touch.phase {
                TouchPhase::Start => {
                    cx.update(&sel_touch, |s, _| {
                        if s.touch.is_none() {
                            s.touch = Some(TouchSelect {
                                finger: touch.id,
                                start: (touch.x, touch.y),
                                last: (touch.x, touch.y),
                                started_at: now,
                                moved: false,
                                selecting: false,
                            });
                        }
                    });
                }
                TouchPhase::Move => {
                    let prev = cx.read(&sel_touch, |s| s.touch);
                    let Some(mut g) = prev.filter(|g| g.finger == touch.id) else { return };
                    let (dx, dy) = (touch.x - g.start.0, touch.y - g.start.1);
                    let step_y = g.last.1 - touch.y;
                    if !g.moved && dx.hypot(dy) > TOUCH_SLOP {
                        g.moved = true;
                        // Horizontal drag selects text; vertical drag scrolls the chat stream.
                        if dx.abs() > dy.abs() * 1.4 {
                            g.selecting = true;
                            let shaped = cx.text.shape(&text_touch, &style_touch, Some(w));
                            let start_at =
                                clamp_boundary(&text_touch, shaped.index_at(g.start.0.max(0.0), g.start.1.max(0.0)));
                            cx.update(&sel_touch, |s, _| s.move_to(id, start_at, false));
                        }
                    }
                    g.last = (touch.x, touch.y);
                    cx.update(&sel_touch, |s, _| s.touch = Some(g));
                    if g.selecting {
                        let shaped = cx.text.shape(&text_touch, &style_touch, Some(w));
                        let at = clamp_boundary(&text_touch, shaped.index_at(touch.x.max(0.0), touch.y.max(0.0)));
                        cx.update(&sel_touch, |s, _| s.move_to(id, at, true));
                    } else if g.moved {
                        (hooks_touch.on_scroll)(cx, step_y);
                    }
                }
                TouchPhase::End | TouchPhase::Cancel => {
                    let prev = cx.update(&sel_touch, |s, _| {
                        if s.touch.is_some_and(|g| g.finger == touch.id) { s.touch.take() } else { None }
                    });
                    let Some(g) = prev else { return };
                    if touch.phase == TouchPhase::End && !g.moved {
                        let shaped = cx.text.shape(&text_touch, &style_touch, Some(w));
                        let at = clamp_boundary(&text_touch, shaped.index_at(g.start.0.max(0.0), g.start.1.max(0.0)));
                        if now - g.started_at >= LONG_PRESS_SECS {
                            cx.update(&sel_touch, |s, _| s.select_word(id, &text_touch, at));
                            let selected = cx.read(&sel_touch, |s| {
                                let sel = s.selected_text_in(id, &text_touch);
                                (!sel.is_empty()).then(|| sel.to_owned())
                            });
                            let origin = cx.rect_of(id).unwrap_or_default();
                            (hooks_touch.on_context_menu)(
                                cx,
                                Rect::new(origin.x + g.start.0, origin.y + g.start.1, 1.0, 1.0),
                                selected,
                                full_touch.clone(),
                                id,
                                text_touch.len(),
                            );
                        } else {
                            let clicks = cx.update(&sel_touch, |s, _| {
                                let n = match s.last_tap {
                                    Some((prev_id, t0, p0, n))
                                        if prev_id == id
                                            && now - t0 < 0.45
                                            && (p0.0 - g.start.0).hypot(p0.1 - g.start.1) < 16.0 =>
                                    {
                                        n % 3 + 1
                                    }
                                    _ => 1,
                                };
                                s.last_tap = Some((id, now, g.start, n));
                                match n {
                                    2 => s.select_word(id, &text_touch, at),
                                    3 => s.select_all(id, text_touch.len()),
                                    _ => s.move_to(id, at, false),
                                }
                                n
                            });
                            let _ = clicks;
                        }
                    }
                }
            }
        })
        .on_key(move |cx, key| {
            let cmd = key.mods.ctrl || key.mods.meta;
            let name = key.key.as_str();
            if (cmd && name == "c") || (key.mods.ctrl && name == "insert") {
                let selected = cx.read(&sel_key, |s| s.selected_text_in(id, &text_key).to_owned());
                if !selected.is_empty() {
                    (hooks_key.on_copy)(cx, selected);
                }
                return true;
            }
            if cmd && name == "a" {
                cx.update(&sel_key, |s, _| s.select_all(id, text_key.len()));
                return true;
            }
            if (key.mods.shift && name == "f10") || (key.mods.alt && name == "enter") {
                let selected = cx.read(&sel_key, |s| {
                    let sel = s.selected_text_in(id, &text_key);
                    (!sel.is_empty()).then(|| sel.to_owned())
                });
                let rect = cx.rect_of(id).unwrap_or_default();
                (hooks_key.on_context_menu)(
                    cx,
                    Rect::new(rect.x + 12.0, rect.y + 12.0, 1.0, 1.0),
                    selected,
                    full_key.clone(),
                    id,
                    text_key.len(),
                );
                return true;
            }
            match name {
                "left" => {
                    cx.update(&sel_key, |s, _| {
                        let (a, b) = s.selection_in(id, &text_key);
                        let cur = s.raw_offsets_in(id, &text_key).1;
                        let pos = if cmd {
                            word_left(&text_key, cur)
                        } else if !key.mods.shift && a != b {
                            a
                        } else {
                            prev_char(&text_key, cur)
                        };
                        s.move_to(id, pos, key.mods.shift);
                    });
                    true
                }
                "right" => {
                    cx.update(&sel_key, |s, _| {
                        let (a, b) = s.selection_in(id, &text_key);
                        let cur = s.raw_offsets_in(id, &text_key).1;
                        let pos = if cmd {
                            word_right(&text_key, cur)
                        } else if !key.mods.shift && a != b {
                            b
                        } else {
                            next_char(&text_key, cur)
                        };
                        s.move_to(id, pos, key.mods.shift);
                    });
                    true
                }
                "home" => {
                    cx.update(&sel_key, |s, _| s.move_to(id, 0, key.mods.shift));
                    true
                }
                "end" => {
                    cx.update(&sel_key, |s, _| s.move_to(id, text_key.len(), key.mods.shift));
                    true
                }
                _ => false,
            }
        })
        .on_set_selection(move |cx, anchor_chars, focus_chars| {
            let byte = |chars: usize| text_a11y.char_indices().nth(chars).map_or(text_a11y.len(), |(i, _)| i);
            let (a, b) = (byte(anchor_chars), byte(focus_chars));
            cx.update(&sel_a11y, |s, _| {
                s.target = Some(id);
                s.anchor = a;
                s.caret = b;
                s.dragging = false;
            });
        })
        .access(Access::new(Role::TextInput).label(a11y_label).value(content.clone()).read_only(true).text_run(
            content,
            chars_anchor,
            chars_caret,
        ))
}

// ---- Markdown rendering for agent prose ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MdSpanKind {
    Plain,
    Bold,
    Italic,
    Code,
    Link,
    Heading,
    Marker,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MdSpan {
    /// Byte range inside `ParsedMarkdown::plain`.
    pub start: usize,
    pub end: usize,
    pub kind: MdSpanKind,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MdLine {
    /// Logical indentation in pixels (for bullets and nested lists).
    pub indent: f32,
    /// Continuation indent when this line wraps.
    pub hang_indent: f32,
    /// Byte start inside `ParsedMarkdown::plain`.
    pub byte_start: usize,
    /// Byte end inside `ParsedMarkdown::plain` (excluding trailing `\n`).
    pub byte_end: usize,
    /// True for a horizontal rule (`---`, `***`, `___`).
    pub rule: bool,
    pub spans: Vec<MdSpan>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ParsedMarkdown {
    /// Stripped human-readable text exposed to selection, Copy selection, and AccessKit.
    pub plain: String,
    pub lines: Vec<MdLine>,
}

fn is_word_boundary_char(c: Option<char>) -> bool {
    c.is_none_or(|ch| !ch.is_alphanumeric() && ch != '_')
}

/// Parses inline Markdown (`**bold**`, `__bold__`, `*italic*`, `_italic_`, `` `code` ``,
/// `[label](url)`) into `(text, MdSpanKind)` segments without corrupting `snake_case` identifiers.
fn parse_inline_spans(src: &str) -> Vec<(String, MdSpanKind)> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out: Vec<(String, MdSpanKind)> = Vec::new();
    let mut plain = String::new();
    let flush = |plain: &mut String, out: &mut Vec<(String, MdSpanKind)>| {
        if !plain.is_empty() {
            out.push((std::mem::take(plain), MdSpanKind::Plain));
        }
    };

    let mut i = 0;
    while i < len {
        // Inline code: `code` or ``code with `tick` ``
        if bytes[i] == b'`' {
            let mut ticks = 0;
            while i + ticks < len && bytes[i + ticks] == b'`' {
                ticks += 1;
            }
            let delim = &src[i..i + ticks];
            if let Some(rel_end) = src[i + ticks..].find(delim) {
                let inner = &src[i + ticks..i + ticks + rel_end];
                let trimmed = if ticks > 1 && inner.starts_with(' ') && inner.ends_with(' ') && inner.len() >= 2 {
                    &inner[1..inner.len() - 1]
                } else {
                    inner
                };
                if !trimmed.is_empty() {
                    flush(&mut plain, &mut out);
                    out.push((trimmed.to_owned(), MdSpanKind::Code));
                    i += ticks + rel_end + ticks;
                    continue;
                }
            }
            plain.push_str(delim);
            i += ticks;
            continue;
        }

        // Bold: **text** or __text__
        if (src[i..].starts_with("**") || src[i..].starts_with("__")) && i + 2 < len {
            let delim = &src[i..i + 2];
            let prev_ch = src[..i].chars().next_back();
            let boundary_ok = delim == "**" || is_word_boundary_char(prev_ch);
            if boundary_ok && let Some(rel_end) = src[i + 2..].find(delim) {
                let inner = &src[i + 2..i + 2 + rel_end];
                let after = src[i + 4 + rel_end..].chars().next();
                let end_ok = delim == "**" || is_word_boundary_char(after);
                if end_ok && !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                    flush(&mut plain, &mut out);
                    out.push((inner.to_owned(), MdSpanKind::Bold));
                    i += 4 + rel_end;
                    continue;
                }
            }
        }

        // Italic: *text* or _text_ (underscore requires word boundaries so snake_case stays intact)
        if (bytes[i] == b'*' || bytes[i] == b'_') && i + 1 < len {
            let ch = bytes[i] as char;
            let prev_ch = src[..i].chars().next_back();
            let boundary_ok = ch == '*' || is_word_boundary_char(prev_ch);
            if boundary_ok
                && bytes.get(i + 1) != Some(&bytes[i])
                && let Some(rel_end) = src[i + 1..].find(ch)
            {
                let inner = &src[i + 1..i + 1 + rel_end];
                let after = src[i + 2 + rel_end..].chars().next();
                let end_ok = ch == '*' || is_word_boundary_char(after);
                if end_ok && !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                    flush(&mut plain, &mut out);
                    out.push((inner.to_owned(), MdSpanKind::Italic));
                    i += 2 + rel_end;
                    continue;
                }
            }
        }

        // Link: [label](url)
        if bytes[i] == b'['
            && let Some(close_bracket) = src[i + 1..].find(']')
        {
            let label = &src[i + 1..i + 1 + close_bracket];
            let after_bracket = i + 2 + close_bracket;
            if bytes.get(after_bracket) == Some(&b'(')
                && let Some(close_paren) = src[after_bracket + 1..].find(')')
            {
                let url = &src[after_bracket + 1..after_bracket + 1 + close_paren];
                if !label.is_empty() && !url.is_empty() && !url.contains(' ') {
                    flush(&mut plain, &mut out);
                    out.push((label.to_owned(), MdSpanKind::Link));
                    i = after_bracket + 2 + close_paren;
                    continue;
                }
            }
        }

        let ch = src[i..].chars().next().expect("valid utf8");
        plain.push(ch);
        i += ch.len_utf8();
    }
    flush(&mut plain, &mut out);
    out
}

fn parse_ordered_marker(trimmed: &str) -> Option<(&str, &str)> {
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 4 {
        return None;
    }
    let rest = &trimmed[digits..];
    if let Some(after) = rest.strip_prefix(". ") {
        Some((&trimmed[..digits + 2], after))
    } else if let Some(after) = rest.strip_prefix(") ") {
        Some((&trimmed[..digits + 2], after))
    } else {
        None
    }
}

/// Parses an agent prose segment into styled Markdown lines and stripped plain text.
pub(crate) fn parse_markdown_prose(prose: &str) -> ParsedMarkdown {
    let mut plain = String::new();
    let mut lines = Vec::new();

    for (line_idx, raw_line) in prose.split('\n').enumerate() {
        if line_idx > 0 {
            plain.push('\n');
        }
        let byte_start = plain.len();
        let leading_spaces = raw_line.bytes().take_while(|&b| b == b' ').count();
        let trimmed = raw_line.trim();
        let mut spans = Vec::new();

        if matches!(trimmed, "---" | "***" | "___") {
            lines.push(MdLine { indent: 0.0, hang_indent: 0.0, byte_start, byte_end: byte_start, rule: true, spans });
            continue;
        }

        if let Some(after_hash) = trimmed.strip_prefix('#') {
            let heading_body = after_hash.trim_start_matches('#');
            if heading_body.starts_with(' ') || heading_body.is_empty() {
                let content = heading_body.trim();
                for (text, kind) in parse_inline_spans(content) {
                    let s = plain.len();
                    plain.push_str(&text);
                    let e = plain.len();
                    let k = if kind == MdSpanKind::Code { MdSpanKind::Code } else { MdSpanKind::Heading };
                    spans.push(MdSpan { start: s, end: e, kind: k });
                }
                let byte_end = plain.len();
                lines.push(MdLine { indent: 0.0, hang_indent: 0.0, byte_start, byte_end, rule: false, spans });
                continue;
            }
        }

        let level_indent = ((leading_spaces / 2).min(4) as f32) * 12.0;
        let trimmed_start = raw_line.trim_start();
        if let Some(item_body) = trimmed_start
            .strip_prefix("- ")
            .or_else(|| trimmed_start.strip_prefix("* "))
            .or_else(|| trimmed_start.strip_prefix("+ "))
        {
            let ms = plain.len();
            plain.push_str("\u{2022} ");
            let me = plain.len();
            spans.push(MdSpan { start: ms, end: me, kind: MdSpanKind::Marker });
            for (text, kind) in parse_inline_spans(item_body) {
                let s = plain.len();
                plain.push_str(&text);
                let e = plain.len();
                spans.push(MdSpan { start: s, end: e, kind });
            }
            let byte_end = plain.len();
            lines.push(MdLine {
                indent: level_indent + 4.0,
                hang_indent: level_indent + 16.0,
                byte_start,
                byte_end,
                rule: false,
                spans,
            });
            continue;
        }

        if let Some((marker, item_body)) = parse_ordered_marker(trimmed_start) {
            let ms = plain.len();
            plain.push_str(marker);
            let me = plain.len();
            spans.push(MdSpan { start: ms, end: me, kind: MdSpanKind::Marker });
            for (text, kind) in parse_inline_spans(item_body) {
                let s = plain.len();
                plain.push_str(&text);
                let e = plain.len();
                spans.push(MdSpan { start: s, end: e, kind });
            }
            let byte_end = plain.len();
            lines.push(MdLine {
                indent: level_indent + 4.0,
                hang_indent: level_indent + 20.0,
                byte_start,
                byte_end,
                rule: false,
                spans,
            });
            continue;
        }

        for (text, kind) in parse_inline_spans(raw_line) {
            let s = plain.len();
            plain.push_str(&text);
            let e = plain.len();
            spans.push(MdSpan { start: s, end: e, kind });
        }
        let byte_end = plain.len();
        lines.push(MdLine { indent: 0.0, hang_indent: 0.0, byte_start, byte_end, rule: false, spans });
    }

    ParsedMarkdown { plain, lines }
}

struct LaidRun {
    byte_start: usize,
    byte_end: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    pad_x: f32,
    kind: MdSpanKind,
    shaped: Arc<ShapedText>,
}

struct LaidMarkdown {
    runs: Vec<LaidRun>,
    rules: Vec<f32>,
    height: f32,
    line_h: f32,
}

fn split_tokens(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        let start = i;
        let is_ws = bytes[i].is_ascii_whitespace();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() == is_ws {
            let ch = s[i..].chars().next().expect("utf8");
            i += ch.len_utf8();
        }
        out.push((start, i));
    }
    out
}

fn span_text_style(base: &TextStyle, kind: MdSpanKind, line_h: f32) -> TextStyle {
    match kind {
        MdSpanKind::Plain | MdSpanKind::Link | MdSpanKind::Marker => base.clone().line_height(line_h),
        MdSpanKind::Bold | MdSpanKind::Heading => base.clone().weight(700).line_height(line_h),
        MdSpanKind::Italic => {
            let mut s = base.clone().line_height(line_h);
            s.italic = true;
            s
        }
        MdSpanKind::Code => TextStyle::mono((base.size - 0.5).max(10.0)).line_height(line_h),
    }
}

/// What one message's Markdown became, kept from frame to frame: the view is built anew every
/// frame, and parsing and laying out every message of a long chat again took most of the frame.
struct MarkdownEntry {
    markdown: String,
    doc: Rc<ParsedMarkdown>,
    /// The layouts at the widths asked for last, newest last; the style they were made with.
    laid: Vec<(f32, TextStyle, Rc<LaidMarkdown>)>,
    used: u64,
}

thread_local! {
    static MARKDOWN: std::cell::RefCell<(u64, HashMap<Id, MarkdownEntry>)> = std::cell::RefCell::default();
}

/// Entries kept; older ones (by last use) go when there are more.
const MARKDOWN_KEPT: usize = 600;

fn parsed_markdown(id: Id, markdown: &str) -> Rc<ParsedMarkdown> {
    MARKDOWN.with(|cache| {
        let mut cache = cache.borrow_mut();
        let (clock, entries) = &mut *cache;
        *clock += 1;
        let now = *clock;
        if let Some(e) = entries.get_mut(&id)
            && e.markdown == markdown
        {
            e.used = now;
            return e.doc.clone();
        }
        if entries.len() >= MARKDOWN_KEPT {
            let mut uses: Vec<u64> = entries.values().map(|e| e.used).collect();
            uses.sort_unstable();
            let cut = uses[uses.len() / 2];
            entries.retain(|_, e| e.used > cut);
        }
        let doc = Rc::new(parse_markdown_prose(markdown));
        entries
            .insert(id, MarkdownEntry { markdown: markdown.to_owned(), doc: doc.clone(), laid: Vec::new(), used: now });
        doc
    })
}

fn laid_markdown(
    id: Id,
    doc: &Rc<ParsedMarkdown>,
    style: &TextStyle,
    w: f32,
    fonts: &mut TextSystem,
) -> Rc<LaidMarkdown> {
    let found = MARKDOWN.with(|cache| {
        let cache = cache.borrow();
        let e = cache.1.get(&id).filter(|e| Rc::ptr_eq(&e.doc, doc))?;
        e.laid.iter().find(|(lw, ls, _)| (lw - w).abs() < 0.25 && ls == style).map(|(_, _, l)| l.clone())
    });
    if let Some(laid) = found {
        return laid;
    }
    let laid = Rc::new(layout_markdown(doc, style, w, fonts));
    MARKDOWN.with(|cache| {
        if let Some(e) = cache.borrow_mut().1.get_mut(&id).filter(|e| Rc::ptr_eq(&e.doc, doc)) {
            e.laid.push((w, style.clone(), laid.clone()));
            if e.laid.len() > 2 {
                e.laid.remove(0);
            }
        }
    });
    laid
}

fn layout_markdown(doc: &ParsedMarkdown, base: &TextStyle, max_w: f32, fonts: &mut TextSystem) -> LaidMarkdown {
    let max_w = max_w.max(60.0);
    let line_h = base.line_height.unwrap_or(base.size + 4.0);
    let mut runs = Vec::new();
    let mut rules = Vec::new();
    let mut y = 0.0_f32;

    for (idx, line) in doc.lines.iter().enumerate() {
        if idx > 0 {
            y += line_h;
        }
        if line.rule {
            rules.push(y + line_h * 0.5);
            continue;
        }
        let mut x = line.indent;
        let mut line_has_content = false;

        for span in &line.spans {
            let text = &doc.plain[span.start..span.end];
            if text.is_empty() {
                continue;
            }
            let st = span_text_style(base, span.kind, line_h);
            if span.kind == MdSpanKind::Code {
                let shaped = fonts.shape(text, &st, None);
                let pad_x = 3.5;
                let total_w = shaped.width + pad_x * 2.0;
                if line_has_content && x + total_w > max_w {
                    y += line_h;
                    x = line.hang_indent;
                }
                runs.push(LaidRun {
                    byte_start: span.start,
                    byte_end: span.end,
                    x,
                    y,
                    w: total_w,
                    h: line_h,
                    pad_x,
                    kind: span.kind,
                    shaped,
                });
                x += total_w;
                line_has_content = true;
                continue;
            }

            for (ts, te) in split_tokens(text) {
                let piece = &text[ts..te];
                let shaped = fonts.shape(piece, &st, None);
                let is_ws = piece.bytes().all(|b| b.is_ascii_whitespace());
                if line_has_content && !is_ws && x + shaped.width > max_w {
                    y += line_h;
                    x = line.hang_indent;
                }
                if !line_has_content && is_ws && x == line.hang_indent && span.kind != MdSpanKind::Marker {
                    continue;
                }
                let w = shaped.width;
                runs.push(LaidRun {
                    byte_start: span.start + ts,
                    byte_end: span.start + te,
                    x,
                    y,
                    w,
                    h: line_h,
                    pad_x: 0.0,
                    kind: span.kind,
                    shaped,
                });
                x += w;
                line_has_content = true;
            }
        }
    }

    let height = (y + line_h).max(line_h);
    LaidMarkdown { runs, rules, height, line_h }
}

impl LaidMarkdown {
    fn index_at(&self, px: f32, py: f32, plain: &str) -> usize {
        if self.runs.is_empty() {
            return 0;
        }
        let target_row = (py.max(0.0) / self.line_h).floor() * self.line_h;
        let mut best_on_row: Option<&LaidRun> = None;
        for r in &self.runs {
            if (r.y - target_row).abs() < self.line_h * 0.6 {
                if px >= r.x && px <= r.x + r.w {
                    let local = (px - (r.x + r.pad_x)).max(0.0);
                    let rel = r.shaped.index_at(local, 0.0).min(r.byte_end - r.byte_start);
                    return clamp_boundary(plain, r.byte_start + rel);
                }
                if px < r.x && best_on_row.is_none() {
                    return clamp_boundary(plain, r.byte_start);
                }
                best_on_row = Some(r);
            }
        }
        if let Some(last) = best_on_row {
            return clamp_boundary(plain, last.byte_end);
        }
        if py < 0.0 { 0 } else { plain.len() }
    }

    fn selection_rects(&self, start: usize, end: usize) -> Vec<Rect> {
        if start >= end {
            return Vec::new();
        }
        let mut out = Vec::new();
        for r in &self.runs {
            let a = start.max(r.byte_start);
            let b = end.min(r.byte_end);
            if a >= b {
                continue;
            }
            let x0 = if a == r.byte_start { r.x } else { r.x + r.pad_x + r.shaped.caret_rect(a - r.byte_start).x };
            let x1 = if b == r.byte_end { r.x + r.w } else { r.x + r.pad_x + r.shaped.caret_rect(b - r.byte_start).x };
            if x1 > x0 + 0.1 {
                out.push(Rect::new(x0, r.y, x1 - x0, r.h));
            }
        }
        out
    }

    fn caret_rect(&self, byte: usize) -> Rect {
        for r in &self.runs {
            if byte >= r.byte_start && byte <= r.byte_end {
                let cx = r.x + r.pad_x + r.shaped.caret_rect(byte - r.byte_start).x;
                return Rect::new(cx, r.y, 1.5, r.h);
            }
        }
        if let Some(last) = self.runs.last() {
            return Rect::new(last.x + last.w, last.y, 1.5, last.h);
        }
        Rect::new(0.0, 0.0, 1.5, self.line_h)
    }

    fn paint(
        &self,
        origin: Rect,
        scene: &mut Scene,
        theme: &Theme,
        color: Color,
        selection: (usize, usize),
        caret: Option<usize>,
    ) {
        let (sel_a, sel_b) = selection;
        if sel_a != sel_b {
            for r in self.selection_rects(sel_a, sel_b) {
                scene.quad(Rect::new(origin.x + r.x, origin.y + r.y, r.w, r.h), theme.selection);
            }
        }
        for &ry in &self.rules {
            scene.quad(Rect::new(origin.x, origin.y + ry, origin.w, 1.0), theme.line);
        }
        for r in &self.runs {
            let rx = origin.x + r.x;
            let ry = origin.y + r.y;
            match r.kind {
                MdSpanKind::Code => {
                    let pill = Rect::new(rx, ry + 1.0, r.w, (r.h - 2.0).max(10.0));
                    scene.quad(pill, theme.raised);
                    scene.border(pill, theme.line, 1.0);
                    scene.text(&r.shaped, (rx + r.pad_x, ry), theme.text);
                }
                MdSpanKind::Link => {
                    scene.text(&r.shaped, (rx, ry), theme.cue);
                    scene.quad(Rect::new(rx, ry + r.h - 2.0, r.w, 1.0), theme.cue.faded(0.75));
                }
                MdSpanKind::Marker => {
                    scene.text(&r.shaped, (rx, ry), theme.text_muted);
                }
                MdSpanKind::Plain | MdSpanKind::Bold | MdSpanKind::Italic | MdSpanKind::Heading => {
                    scene.text(&r.shaped, (rx, ry), color);
                }
            }
        }
        if let Some(pos) = caret {
            let c = self.caret_rect(pos);
            scene.quad(Rect::new(origin.x + c.x, origin.y + c.y, 1.5, c.h), color.faded(0.8));
        }
    }
}

/// Read-only selectable wrapped Markdown block for agent prose: renders **bold**, *italic*,
/// `inline code` chips, headings, bullet/numbered lists, horizontal rules, and links while keeping
/// mouse/touch/keyboard selection, Copy, and AccessKit `Role::TextInput` support.
#[allow(
    clippy::too_many_arguments,
    reason = "selectable markdown needs its layout, styling, selection entity and hooks"
)]
pub(crate) fn selectable_markdown(
    cx: &mut Cx,
    id: Id,
    a11y_label: impl Into<String>,
    markdown: String,
    full_message: String,
    style: TextStyle,
    color: Color,
    fallback_width: f32,
    sel_entity: Entity<ChatSelection>,
    hooks: SelectableHooks,
) -> Element {
    let a11y_label = a11y_label.into();
    let doc = parsed_markdown(id, &markdown);
    let content = doc.plain.clone();
    let t = cx.theme.clone();
    let known_w = cx.read(&sel_entity, |s| s.widths.get(&id).copied()).unwrap_or(fallback_width).max(60.0);
    let initial = laid_markdown(id, &doc, &style, known_w, &mut cx.text);
    let height = initial.height;

    let (anchor_b, caret_b) = cx.read(&sel_entity, |s| s.raw_offsets_in(id, &content));
    let chars_anchor = content[..anchor_b].chars().count();
    let chars_caret = content[..caret_b].chars().count();

    let doc_paint = doc.clone();
    let style_paint = style.clone();
    let sel_paint = sel_entity;
    let hooks_paint = hooks.clone();
    let surface = canvas(move |rect, scene, cx| {
        if !on_screen(cx, &hooks_paint, rect) {
            return;
        }
        let w = rect.w.max(60.0);
        let laid = laid_markdown(id, &doc_paint, &style_paint, w, &mut cx.text);
        let (sel_a, sel_b) = cx.read(&sel_paint, |s| s.selection_in(id, &doc_paint.plain));
        let caret = (cx.is_focused(id) && sel_a == sel_b)
            .then(|| cx.read(&sel_paint, |s| s.raw_offsets_in(id, &doc_paint.plain).1));
        laid.paint(rect, scene, &t, color, (sel_a, sel_b), caret);
    })
    .w_full()
    .h(height);

    let (doc_ptr, full_ptr, style_ptr, sel_ptr, hooks_ptr) =
        (doc.clone(), full_message.clone(), style.clone(), sel_entity, hooks.clone());
    let (doc_touch, full_touch, style_touch, sel_touch, hooks_touch) =
        (doc.clone(), full_message.clone(), style.clone(), sel_entity, hooks.clone());
    let (text_key, full_key, sel_key, hooks_key) = (content.clone(), full_message, sel_entity, hooks);
    let (text_a11y, sel_a11y) = (content.clone(), sel_entity);
    let sel_layout = sel_entity;

    div()
        .id(id)
        .focusable()
        .key_context("ChatText")
        .w_full()
        .h(height)
        .no_shrink()
        .focus_ring(cx.theme.focus)
        .child(surface)
        .on_layout(move |cx, rect| {
            let prev = cx.read(&sel_layout, |s| s.widths.get(&id).copied()).unwrap_or(0.0);
            if rect.w > 1.0 && (prev - rect.w).abs() > 0.5 {
                cx.update(&sel_layout, |s, _| {
                    s.widths.insert(id, rect.w);
                });
            }
        })
        .on_pointer(move |cx, p| {
            let text_ptr = &doc_ptr.plain;
            if p.button == Button::Secondary {
                if p.phase == PointerPhase::Down {
                    let selected = cx.read(&sel_ptr, |s| {
                        let sel = s.selected_text_in(id, text_ptr);
                        (!sel.is_empty()).then(|| sel.to_owned())
                    });
                    (hooks_ptr.on_context_menu)(
                        cx,
                        Rect::new(p.x, p.y, 1.0, 1.0),
                        selected,
                        full_ptr.clone(),
                        id,
                        text_ptr.len(),
                    );
                }
                return;
            }
            let w = cx.read(&sel_ptr, |s| s.widths.get(&id).copied()).unwrap_or(known_w).max(60.0);
            let laid = layout_markdown(&doc_ptr, &style_ptr, w, &mut cx.text);
            let at = laid.index_at(p.local_x.max(0.0), p.local_y.max(0.0), text_ptr);
            cx.update(&sel_ptr, |s, _| match p.phase {
                PointerPhase::Down => {
                    s.dragging = true;
                    match p.clicks {
                        2 => s.select_word(id, text_ptr, at),
                        3 => s.select_all(id, text_ptr.len()),
                        _ => s.move_to(id, at, p.mods.shift),
                    }
                }
                PointerPhase::Move => {
                    if s.dragging && s.target == Some(id) {
                        s.move_to(id, at, true);
                    }
                }
                PointerPhase::Up => {
                    s.dragging = false;
                }
            });
        })
        .on_touch(move |cx, touch| {
            let text_touch = &doc_touch.plain;
            let now = cx.now();
            let w = cx.read(&sel_touch, |s| s.widths.get(&id).copied()).unwrap_or(known_w).max(60.0);
            match touch.phase {
                TouchPhase::Start => {
                    cx.update(&sel_touch, |s, _| {
                        if s.touch.is_none() {
                            s.touch = Some(TouchSelect {
                                finger: touch.id,
                                start: (touch.x, touch.y),
                                last: (touch.x, touch.y),
                                started_at: now,
                                moved: false,
                                selecting: false,
                            });
                        }
                    });
                }
                TouchPhase::Move => {
                    let prev = cx.read(&sel_touch, |s| s.touch);
                    let Some(mut g) = prev.filter(|g| g.finger == touch.id) else { return };
                    let (dx, dy) = (touch.x - g.start.0, touch.y - g.start.1);
                    let step_y = g.last.1 - touch.y;
                    if !g.moved && dx.hypot(dy) > TOUCH_SLOP {
                        g.moved = true;
                        if dx.abs() > dy.abs() * 1.4 {
                            g.selecting = true;
                            let laid = layout_markdown(&doc_touch, &style_touch, w, &mut cx.text);
                            let start_at = laid.index_at(g.start.0.max(0.0), g.start.1.max(0.0), text_touch);
                            cx.update(&sel_touch, |s, _| s.move_to(id, start_at, false));
                        }
                    }
                    g.last = (touch.x, touch.y);
                    cx.update(&sel_touch, |s, _| s.touch = Some(g));
                    if g.selecting {
                        let laid = layout_markdown(&doc_touch, &style_touch, w, &mut cx.text);
                        let at = laid.index_at(touch.x.max(0.0), touch.y.max(0.0), text_touch);
                        cx.update(&sel_touch, |s, _| s.move_to(id, at, true));
                    } else if g.moved {
                        (hooks_touch.on_scroll)(cx, step_y);
                    }
                }
                TouchPhase::End => {
                    let prev = cx.read(&sel_touch, |s| s.touch);
                    cx.update(&sel_touch, |s, _| {
                        if s.touch.is_some_and(|g| g.finger == touch.id) {
                            s.touch = None;
                        }
                    });
                    let Some(g) = prev.filter(|g| g.finger == touch.id) else { return };
                    if !g.moved && !g.selecting && now - g.started_at >= LONG_PRESS_SECS {
                        let laid = layout_markdown(&doc_touch, &style_touch, w, &mut cx.text);
                        let at = laid.index_at(touch.x.max(0.0), touch.y.max(0.0), text_touch);
                        let selected = cx.update(&sel_touch, |s, _| {
                            s.select_word(id, text_touch, at);
                            let sel = s.selected_text_in(id, text_touch);
                            (!sel.is_empty()).then(|| sel.to_owned())
                        });
                        let anchor = cx.rect_of(id).map_or(Rect::new(touch.x, touch.y, 1.0, 1.0), |r| {
                            Rect::new(r.x + touch.x, r.y + touch.y, 1.0, 1.0)
                        });
                        (hooks_touch.on_context_menu)(cx, anchor, selected, full_touch.clone(), id, text_touch.len());
                    } else if !g.moved && !g.selecting {
                        let prev_tap = cx.read(&sel_touch, |s| s.last_tap);
                        let taps = match prev_tap {
                            Some((tid, at_t, (px, py), count))
                                if tid == id && now - at_t < 0.45 && (touch.x - px).hypot(touch.y - py) < 24.0 =>
                            {
                                count + 1
                            }
                            _ => 1,
                        };
                        let laid = layout_markdown(&doc_touch, &style_touch, w, &mut cx.text);
                        let at = laid.index_at(touch.x.max(0.0), touch.y.max(0.0), text_touch);
                        cx.update(&sel_touch, |s, _| {
                            s.last_tap = Some((id, now, (touch.x, touch.y), taps));
                            match taps {
                                2 => s.select_word(id, text_touch, at),
                                3 => s.select_all(id, text_touch.len()),
                                _ => s.move_to(id, at, false),
                            }
                        });
                    }
                }
                TouchPhase::Cancel => {
                    cx.update(&sel_touch, |s, _| {
                        if s.touch.is_some_and(|g| g.finger == touch.id) {
                            s.touch = None;
                        }
                    });
                }
            }
        })
        .on_key(move |cx, key| {
            let cmd = key.mods.ctrl || key.mods.meta;
            match key.key.as_str() {
                "a" if cmd => {
                    cx.update(&sel_key, |s, _| s.select_all(id, text_key.len()));
                    true
                }
                "c" if cmd => {
                    let selected = cx.read(&sel_key, |s| s.selected_text_in(id, &text_key).to_owned());
                    if !selected.is_empty() {
                        (hooks_key.on_copy)(cx, selected);
                    }
                    true
                }
                "f10" if key.mods.shift => {
                    let selected = cx.read(&sel_key, |s| {
                        let sel = s.selected_text_in(id, &text_key);
                        (!sel.is_empty()).then(|| sel.to_owned())
                    });
                    let anchor = cx
                        .rect_of(id)
                        .map_or(Rect::new(20.0, 20.0, 1.0, 1.0), |r| Rect::new(r.x + 12.0, r.y + 12.0, 1.0, 1.0));
                    (hooks_key.on_context_menu)(cx, anchor, selected, full_key.clone(), id, text_key.len());
                    true
                }
                "left" => {
                    cx.update(&sel_key, |s, _| {
                        let (a, b) = s.selection_in(id, &text_key);
                        let cur = s.raw_offsets_in(id, &text_key).1;
                        let pos = if cmd {
                            word_left(&text_key, cur)
                        } else if !key.mods.shift && a != b {
                            a
                        } else {
                            prev_char(&text_key, cur)
                        };
                        s.move_to(id, pos, key.mods.shift);
                    });
                    true
                }
                "right" => {
                    cx.update(&sel_key, |s, _| {
                        let (a, b) = s.selection_in(id, &text_key);
                        let cur = s.raw_offsets_in(id, &text_key).1;
                        let pos = if cmd {
                            word_right(&text_key, cur)
                        } else if !key.mods.shift && a != b {
                            b
                        } else {
                            next_char(&text_key, cur)
                        };
                        s.move_to(id, pos, key.mods.shift);
                    });
                    true
                }
                "home" => {
                    cx.update(&sel_key, |s, _| s.move_to(id, 0, key.mods.shift));
                    true
                }
                "end" => {
                    cx.update(&sel_key, |s, _| s.move_to(id, text_key.len(), key.mods.shift));
                    true
                }
                _ => false,
            }
        })
        .on_set_selection(move |cx, anchor_chars, focus_chars| {
            let byte = |chars: usize| text_a11y.char_indices().nth(chars).map_or(text_a11y.len(), |(i, _)| i);
            let (a, b) = (byte(anchor_chars), byte(focus_chars));
            cx.update(&sel_a11y, |s, _| {
                s.target = Some(id);
                s.anchor = a;
                s.caret = b;
                s.dragging = false;
            });
        })
        .access(Access::new(Role::TextInput).label(a11y_label).value(content.clone()).read_only(true).text_run(
            content,
            chars_anchor,
            chars_caret,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_parsed_and_laid_out_once_until_its_text_or_width_changes() {
        let mut fonts = TextSystem::new();
        let style = TextStyle::sans(13.0);
        let id = Id::new("cache-test").with(1usize);
        let doc = parsed_markdown(id, "Some **bold** text and `code`.");
        assert!(
            Rc::ptr_eq(&doc, &parsed_markdown(id, "Some **bold** text and `code`.")),
            "the same text is not parsed again"
        );
        let laid = laid_markdown(id, &doc, &style, 300.0, &mut fonts);
        assert!(
            Rc::ptr_eq(&laid, &laid_markdown(id, &doc, &style, 300.0, &mut fonts)),
            "the same width is not laid out again"
        );
        let narrow = laid_markdown(id, &doc, &style, 80.0, &mut fonts);
        assert!(!Rc::ptr_eq(&laid, &narrow), "another width is laid out");
        assert!(narrow.height > laid.height, "the narrow layout wraps");
        let changed = parsed_markdown(id, "Other text.");
        assert!(!Rc::ptr_eq(&doc, &changed), "a new text is parsed");
        assert_eq!(changed.plain, "Other text.");
    }

    #[test]
    fn parses_prose_and_fenced_code_blocks_preserving_indentation() {
        let msg = "Here is the fix:\n```rust\nfn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n```\nRun `cargo test`.";
        let segs = parse_message_segments(msg);
        assert_eq!(
            segs,
            vec![
                MessageSegment::Prose("Here is the fix:".into()),
                MessageSegment::Code {
                    lang: Some("rust".into()),
                    code: "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}".into(),
                },
                MessageSegment::Prose("Run `cargo test`.".into()),
            ]
        );
    }

    #[test]
    fn handles_unclosed_code_fence_and_plain_prose() {
        assert_eq!(parse_message_segments("Just plain text."), vec![MessageSegment::Prose("Just plain text.".into())]);
        let segs = parse_message_segments("Start\n```\nlet x = 1;");
        assert_eq!(
            segs,
            vec![MessageSegment::Prose("Start".into()), MessageSegment::Code { lang: None, code: "let x = 1;".into() },]
        );
    }

    #[test]
    fn word_selection_and_multibyte_boundaries_work() {
        let mut sel = ChatSelection::default();
        let id = Id::new("msg");
        let s = "Check zażółć_123 now";
        sel.select_word(id, s, 8);
        assert_eq!(sel.selected_text_in(id, s), "zażółć_123");
        sel.select_all(id, s.len());
        assert_eq!(sel.selected_text_in(id, s), s);
    }

    #[test]
    fn selection_rects_span_multiple_wrapped_lines() {
        let mut fonts = TextSystem::new();
        let style = TextStyle::sans(12.0).line_height(16.0);
        let text = "One two three four five six seven eight nine ten eleven twelve";
        let shaped = fonts.shape(text, &style, Some(120.0));
        assert!(shaped.line_count() >= 2, "expected wrapped lines");
        let rects = selection_rects(&shaped, text, 0, text.len(), &style, &mut fonts, 120.0);
        assert!(rects.len() >= 2, "expected a highlight rect per visual line: {rects:?}");
        for r in &rects {
            assert!(r.w > 0.0 && r.h > 0.0, "empty highlight rect: {r:?}");
        }
    }

    #[test]
    fn parses_markdown_bold_italic_code_lists_headings_links_and_preserves_snake_case() {
        let src = concat!(
            "## Summary\n",
            "**Done** — checked `taco_ui_state` and *verified* `README.md`.\n",
            "- First item with snake_case_name and [docs](https://example.com)\n",
            "1. Second numbered item\n",
            "---"
        );
        let parsed = parse_markdown_prose(src);
        assert!(!parsed.plain.contains("**"), "raw bold markers must be stripped: {}", parsed.plain);
        assert!(!parsed.plain.contains('`'), "raw code ticks must be stripped: {}", parsed.plain);
        assert!(parsed.plain.contains("snake_case_name"), "snake_case must stay intact: {}", parsed.plain);
        assert!(parsed.plain.contains("\u{2022} First item"), "bullet marker expected: {}", parsed.plain);
        assert!(parsed.plain.contains("1. Second numbered item"), "ordered marker expected: {}", parsed.plain);
        assert_eq!(parsed.lines.len(), 5);
        assert!(parsed.lines[0].spans.iter().all(|s| s.kind == MdSpanKind::Heading));
        assert!(
            parsed.lines[1].spans.iter().any(|s| s.kind == MdSpanKind::Bold && &parsed.plain[s.start..s.end] == "Done")
        );
        assert!(
            parsed.lines[1]
                .spans
                .iter()
                .any(|s| s.kind == MdSpanKind::Code && &parsed.plain[s.start..s.end] == "taco_ui_state")
        );
        assert!(
            parsed.lines[1]
                .spans
                .iter()
                .any(|s| s.kind == MdSpanKind::Italic && &parsed.plain[s.start..s.end] == "verified")
        );
        assert!(
            parsed.lines[2].spans.iter().any(|s| s.kind == MdSpanKind::Link && &parsed.plain[s.start..s.end] == "docs")
        );
        assert!(parsed.lines[4].rule);

        let mut fonts = TextSystem::new();
        let laid = layout_markdown(&parsed, &TextStyle::sans(12.0).line_height(16.0), 220.0, &mut fonts);
        assert!(laid.height >= 80.0);
        assert!(!laid.selection_rects(0, parsed.plain.len()).is_empty());
    }
}
