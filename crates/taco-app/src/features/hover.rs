//! Hover: a card with what the server says about the symbol under the pointer or the caret,
//! and the diagnostics underlined there.
//!
//! It opens when the pointer has rested on the text for half a second (a mouse), on the
//! command "Editor: Show hover" (Ctrl+K, Ctrl+I) and on a long press (a finger). The server's
//! markdown is shown as plain styled text: headings in bold, code blocks in the monospace
//! font on a darker ground, paragraphs wrapped, list items with a bullet; inline markup
//! (code spans, emphasis, links) is reduced to its text. It closes on a key, a click, when the
//! pointer moves to another word, or shortly after the pointer leaves the card and the text.

use std::ops::Range;

use rustaco_lsp::JsonValue;
use taco_render::{Color, Rect};
use taco_ui::{Access, Cx, DiagnosticSeverity, Element, Role, Side, div, text};

use super::{ExtMsg, HOVER_DELAY, Kind, Pending, hover_id};
use crate::app::{App, Msg, send};

/// Lines of text a card shows at most; the rest is cut with an ellipsis.
const MAX_LINES: usize = 22;
/// Lines of one code block.
const MAX_CODE_LINES: usize = 12;
/// Characters of a paragraph the card shows.
const MAX_PARAGRAPH: usize = 600;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Block {
    Heading(String),
    Text(String),
    Code(String),
    /// The parameter of the active call, shown in the accent colour.
    ActiveParameter(String),
    Rule,
}

pub(crate) struct HoverCard {
    pub path: String,
    /// The text the card is about; the card closes when the pointer leaves it.
    pub range: Range<usize>,
    pub blocks: Vec<Block>,
    pub problems: Vec<(DiagnosticSeverity, String)>,
    /// True for signature help: typing continues the call and keeps the card.
    pub signature: bool,
}

/// Markdown as blocks of plain text.
pub(crate) fn parse_markdown(src: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut paragraph = String::new();
    let mut code: Option<Vec<String>> = None;
    let flush = |paragraph: &mut String, blocks: &mut Vec<Block>| {
        let t = strip_inline(paragraph.trim());
        if !t.is_empty() {
            blocks.push(Block::Text(t));
        }
        paragraph.clear();
    };
    for line in src.lines() {
        if let Some(lines) = code.as_mut() {
            if line.trim_start().starts_with("```") {
                let mut lines = code.take().unwrap_or_default();
                if lines.len() > MAX_CODE_LINES {
                    lines.truncate(MAX_CODE_LINES);
                    lines.push("...".to_owned());
                }
                blocks.push(Block::Code(lines.join("\n")));
            } else {
                lines.push(line.trim_end().to_owned());
            }
            continue;
        }
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            flush(&mut paragraph, &mut blocks);
            code = Some(Vec::new());
        } else if trimmed.is_empty() {
            flush(&mut paragraph, &mut blocks);
        } else if matches!(trimmed, "---" | "***" | "___") {
            flush(&mut paragraph, &mut blocks);
            blocks.push(Block::Rule);
        } else if let Some(h) = trimmed.strip_prefix('#') {
            flush(&mut paragraph, &mut blocks);
            blocks.push(Block::Heading(strip_inline(h.trim_start_matches('#').trim())));
        } else if let Some(item) = bullet(trimmed) {
            flush(&mut paragraph, &mut blocks);
            blocks.push(Block::Text(format!("\u{2022} {}", strip_inline(item))));
        } else {
            if !paragraph.is_empty() {
                paragraph.push(' ');
            }
            paragraph.push_str(trimmed);
        }
    }
    if let Some(lines) = code {
        blocks.push(Block::Code(lines.join("\n")));
    }
    flush(&mut paragraph, &mut blocks);
    blocks
}

fn bullet(line: &str) -> Option<&str> {
    if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
        return Some(rest);
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    (digits > 0).then(|| line[digits..].strip_prefix(". ")).flatten()
}

/// Inline markdown without its markup: code spans, `**bold**`, links and escapes.
fn strip_inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '`' => {}
            '*' | '_' if chars.get(i + 1) == Some(&chars[i]) => i += 1,
            '\\' if chars.get(i + 1).is_some_and(|c| c.is_ascii_punctuation()) => {
                i += 1;
                out.push(chars[i]);
            }
            '[' => {
                // [text](target): the text.
                let close = chars[i..].iter().position(|&c| c == ']').map(|p| p + i);
                match close {
                    Some(c) if chars.get(c + 1) == Some(&'(') => {
                        if let Some(end) = chars[c..].iter().position(|&x| x == ')').map(|p| p + c) {
                            out.extend(&chars[i + 1..c]);
                            i = end;
                        } else {
                            out.push('[');
                        }
                    }
                    _ => out.push('['),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    out
}

/// The bounds of the word around `at`.
pub(super) fn word_bounds(rope: &rustaco_core::Rope, at: usize) -> Range<usize> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let len = rope.len_chars();
    let mut start = at.min(len);
    while start > 0 && is_word(rope.char(start - 1)) {
        start -= 1;
    }
    let mut end = at.min(len);
    while end < len && is_word(rope.char(end)) {
        end += 1;
    }
    if start == end { at.min(len)..(at + 1).min(len) } else { start..end }
}

impl App {
    /// Asks for the hover at `at` (the caret for `None`). `manual` says a person asked, so an
    /// empty answer is reported.
    pub(crate) fn request_hover(&mut self, cx: &mut Cx, at: Option<usize>, manual: bool) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let now = cx.now();
        let Some(live) = self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) else { return };
        let (ext, Some(buffer)) = (live.ext, live.buffers.iter().find(|b| b.id == path)) else { return };
        let editor = buffer.editor;
        let at = at.unwrap_or_else(|| cx.read(&editor, |e| e.doc.selections().primary().head));
        if cx.read(&ext, |s| s.hover.as_ref().is_some_and(|h| h.path == path && h.range.contains(&at))) {
            return;
        }
        let asked = match live.lsp.as_mut() {
            Some(lsp) if lsp.offers("hoverProvider") => cx.read(&editor, |e| {
                let version = e.doc.model().version();
                lsp.ask(&path, e.doc.model(), at, "textDocument/hover", JsonValue::Object(Default::default()))
                    .map(|rx| (version, rx))
            }),
            _ => None,
        };
        match asked {
            Some((version, rx)) => {
                let p = Pending::new(Kind::Hover { at, manual }, &path, version, rx, now);
                cx.update(&ext, |s, _| s.pending.push(p));
                cx.request_frame_at(now + 0.03);
            }
            None => {
                // No server answer to wait for: the diagnostics at the place are the hover.
                let range = cx.read(&editor, |e| word_bounds(e.doc.rope(), at));
                self.show_hover(cx, &path, at, range, Vec::new(), manual);
            }
        }
    }

    pub(crate) fn finish_hover(
        &mut self,
        cx: &mut Cx,
        path: &str,
        version: u64,
        at: usize,
        manual: bool,
        value: &JsonValue,
    ) {
        let Some(live) = self.live() else { return };
        let (Some(buffer), Some(lsp)) = (live.buffer(path), live.lsp.as_ref()) else { return };
        let (stale, hover, bounds) = cx.read(&buffer.editor, |e| {
            let stale = e.doc.model().version() != version;
            (stale, lsp.hover_of(e.doc.model(), value), word_bounds(e.doc.rope(), at))
        });
        if stale || self.active_buffer_id(cx).as_deref() != Some(path) {
            return;
        }
        let (blocks, range) = match hover {
            Some(h) => {
                let blocks = h.contents.iter().flat_map(|c| parse_markdown(c)).collect();
                (blocks, h.range.filter(|r| r.contains(&at)).unwrap_or(bounds))
            }
            None => (Vec::new(), bounds),
        };
        self.show_hover(cx, path, at, range, blocks, manual);
    }

    fn show_hover(
        &mut self,
        cx: &mut Cx,
        path: &str,
        at: usize,
        range: Range<usize>,
        blocks: Vec<Block>,
        manual: bool,
    ) {
        let problems = self.marks_at(cx, path, at);
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        if blocks.is_empty() && problems.is_empty() {
            if manual {
                self.say("No hover information here");
            }
            self.close_hover(cx);
            return;
        }
        let card = HoverCard { path: path.to_owned(), range, blocks, problems, signature: false };
        cx.update(&ext, |s, _| {
            s.hover = Some(card);
            s.over_card = false;
        });
        // A new card replaces a completion list that would sit on top of it.
        self.close_completion(cx);
    }

    pub(crate) fn close_hover(&mut self, cx: &mut Cx) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        if cx.read(&ext, |s| s.hover.is_some()) {
            cx.update(&ext, |s, _| {
                s.hover = None;
                s.over_card = false;
            });
        }
    }

    /// Asks for a hover after the pointer rested, and closes the card when it should go.
    pub(crate) fn hover_upkeep(&mut self, cx: &mut Cx) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let Some(live) = self.live() else { return };
        let (ext, Some(buffer)) = (live.ext, live.buffer(&path)) else { return };
        let editor = buffer.editor;
        let now = cx.now();
        let (probe, leave_at, over_card, card) = cx.read(&ext, |s| {
            (s.probe, s.leave_at, s.over_card, s.hover.as_ref().map(|h| (h.path.clone(), h.range.clone(), h.signature)))
        });
        if let Some((card_path, _, _)) = &card
            && *card_path != path
        {
            self.close_hover(cx);
            return;
        }
        if card.as_ref().is_some_and(|(_, _, signature)| *signature) {
            // A signature card follows the call at the caret, not the pointer.
            return;
        }
        if let (Some(_), Some(l)) = (&card, leave_at)
            && now - l >= 0.4
            && !over_card
        {
            self.close_hover(cx);
            return;
        }
        let Some(p) = probe else { return };
        if !self.active_editor_element(cx).is_some_and(|e| cx.is_focused(e)) && card.is_none() {
            return;
        }
        let under = cx.read(&editor, |e| e.char_at(p.x, p.y));
        if let Some((_, range, _)) = &card
            && under.is_none_or(|u| !range.contains(&u))
            && !over_card
        {
            self.close_hover(cx);
        }
        if p.asked {
            return;
        }
        if now - p.at < HOVER_DELAY {
            cx.request_frame_at(p.at + HOVER_DELAY);
            return;
        }
        cx.update(&ext, |s, _| {
            if let Some(p) = s.probe.as_mut() {
                p.asked = true;
            }
        });
        if let Some(at) = under {
            self.request_hover(cx, Some(at), false);
        }
    }

    /// The hover card as a floating card above the text it is about.
    pub(crate) fn hover_card(&self, cx: &mut Cx) -> Option<Element> {
        let live = self.live()?;
        let (path, range, blocks, problems, signature) = cx.read(&live.ext, |s| {
            let h = s.hover.as_ref()?;
            Some((h.path.clone(), h.range.clone(), h.blocks.clone(), h.problems.clone(), h.signature))
        })?;
        if self.active_buffer_id(cx).as_deref() != Some(&path) {
            return None;
        }
        let buffer = live.buffer(&path)?;
        let area = cx.rect_of(self.active_editor_element(cx)?)?;
        let at = cx.read(&buffer.editor, |e| e.view.position_rect(e.doc.rope(), range.start))?;
        let anchor = Rect::new(area.x + at.x, area.y + at.y, 0.0, at.height);
        let t = cx.theme.clone();
        let q = self.queue;
        let ext = live.ext;
        let mut column = div().col().gap(6.0).p(10.0).max_w(520.0);
        let mut spoken = Vec::new();
        let mut lines = 0;
        for (severity, message) in &problems {
            let (word, color) = match severity {
                DiagnosticSeverity::Error => ("error", t.note),
                DiagnosticSeverity::Warning => ("warning", t.accent),
                DiagnosticSeverity::Hint => ("hint", t.text_muted),
            };
            spoken.push(format!("{word}: {message}"));
            column = column.child(
                div()
                    .row()
                    .gap(8.0)
                    .child(text(word, t.code_text().line_height(16.0), color).no_shrink())
                    .child(text(message, t.ui_text(), t.text).wrapped().grow(1.0)),
            );
            lines += 2;
        }
        for block in &blocks {
            if lines >= MAX_LINES {
                column = column.child(text("...", t.ui_text(), t.text_muted));
                break;
            }
            match block {
                Block::Heading(h) => {
                    spoken.push(h.clone());
                    column = column.child(text(h, t.ui_text().weight(700), t.text).wrapped());
                    lines += 1;
                }
                Block::Text(s) => {
                    let s: String = if s.chars().count() > MAX_PARAGRAPH {
                        s.chars().take(MAX_PARAGRAPH).collect::<String>() + "..."
                    } else {
                        s.clone()
                    };
                    spoken.push(s.clone());
                    lines += 1 + s.len() / 70;
                    column = column.child(text(s, t.ui_text(), t.text_muted.over(t.raised)).wrapped());
                }
                Block::Code(c) => {
                    spoken.push(c.replace('\n', " "));
                    lines += c.lines().count();
                    let mut code = div().col().p(6.0).bg(t.paper.over(t.raised)).border(t.line);
                    for l in c.lines() {
                        code = code.child(text(l, t.code_text().line_height(16.0), t.text));
                    }
                    column = column.child(code);
                }
                Block::ActiveParameter(p) => {
                    spoken.push(p.clone());
                    column = column.child(text(p, t.ui_text().weight(600), t.accent).wrapped());
                    lines += 1;
                }
                Block::Rule => column = column.child(div().h(1.0).bg(t.line).no_shrink()),
            }
        }
        let mut card = column
            .id(hover_id())
            .bg(t.raised)
            .border(t.line_strong)
            .on_hover_enter(move |cx| cx.update(&ext, |s, _| s.over_card = true))
            .floating(anchor, Side::Above)
            .access(Access::new(Role::Tooltip).label(spoken.join(". ")));
        if !signature {
            card = card.on_hover_leave(move |cx| send(cx, q, Msg::Ext(ExtMsg::CloseHover)));
        }
        let _ = Color::TRANSPARENT;
        Some(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hover_text_becomes_code_and_text_blocks() {
        let md = "```rust\nfn answer() -> u32\n```\n\n---\n\nReturns **the** answer, see [the docs](https://example.com/x) and `u32`.\nIt wraps\nover lines.\n\n# Notes\n- one\n- two\n1. three";
        assert_eq!(
            parse_markdown(md),
            vec![
                Block::Code("fn answer() -> u32".into()),
                Block::Rule,
                Block::Text("Returns the answer, see the docs and u32. It wraps over lines.".into()),
                Block::Heading("Notes".into()),
                Block::Text("\u{2022} one".into()),
                Block::Text("\u{2022} two".into()),
                Block::Text("\u{2022} three".into()),
            ]
        );
    }

    #[test]
    fn a_long_code_block_is_cut_and_an_open_fence_is_kept() {
        let body: String = (0..30).map(|i| format!("line {i}\n")).collect();
        let blocks = parse_markdown(&format!("```\n{body}```"));
        let Block::Code(c) = &blocks[0] else { panic!("code") };
        assert_eq!(c.lines().count(), MAX_CODE_LINES + 1);
        assert!(c.ends_with("..."));
        assert_eq!(parse_markdown("```\nunclosed"), vec![Block::Code("unclosed".into())]);
    }

    #[test]
    fn escapes_and_stray_brackets_survive() {
        assert_eq!(strip_inline(r"a \* b [not a link"), "a * b [not a link");
        assert_eq!(strip_inline("[a](b) [c](d"), "a [c](d");
    }

    #[test]
    fn the_word_around_a_char() {
        let rope = rustaco_core::Rope::from_str("let foo_bar = 1;");
        assert_eq!(word_bounds(&rope, 6), 4..11);
        assert_eq!(word_bounds(&rope, 11), 4..11);
        assert_eq!(word_bounds(&rope, 12), 12..13);
    }
}
