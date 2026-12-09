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

use taco_render::{Color, Rect, ShapedText, TextStyle, TextSystem};
use taco_ui::{Access, Button, Cx, Element, Entity, Id, PointerPhase, Role, TouchPhase, canvas, div};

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
    let surface = canvas(move |rect, scene, cx| {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
