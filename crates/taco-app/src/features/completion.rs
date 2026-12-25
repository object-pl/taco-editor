//! Completion: the list opens after a trigger character or a word start, or on Ctrl+Space,
//! shows at most [`ROWS`] rows at the start of the word, narrows while the word is typed, and
//! inserts the chosen item with its additional edits.
//!
//! Snippets are reduced to plain text: tab stops and placeholders become their default text,
//! choices their first option, variables nothing. The caret goes to the first tab stop (its
//! placeholder text selected when it has one), else to `$0`, else to the end.

use std::ops::Range;

use rustaco_core::{Edit, Selection, Selections, rank_completions};
use rustaco_lsp::{CompletionItem, JsonValue};
use taco_ui::{Access, Cx, Element, Role, Side, div, text};

use super::{ExtMsg, Kind, Pending, completion_list_id, completion_option_id};
use crate::app::{App, Msg, ids, send};

/// Rows the list shows at once.
pub(crate) const ROWS: usize = 8;
/// Items kept after filtering.
const MAX_ITEMS: usize = 300;
/// A word longer than this does not open completion by itself.
const MAX_PREFIX: usize = 64;

pub(crate) struct Completion {
    pub path: String,
    pub items: Vec<CompletionItem>,
    /// Where the filtered word starts, in the buffer.
    pub start: usize,
    /// The caret when the server was asked.
    pub asked_at: usize,
    /// Indices into `items`, best first.
    pub filtered: Vec<usize>,
    /// Index into `filtered`.
    pub selected: usize,
}

impl Completion {
    /// Narrows the list to the items matching `word`, keeping the selection on the same item
    /// when it is still there.
    fn refilter(&mut self, word: &str) {
        let keep = self.filtered.get(self.selected).copied();
        let texts: Vec<String> =
            self.items.iter().map(|i| i.filter_text.clone().unwrap_or_else(|| i.label.clone())).collect();
        let sorts: Vec<String> =
            self.items.iter().map(|i| i.sort_text.clone().unwrap_or_else(|| i.label.clone())).collect();
        self.filtered =
            rank_completions(word, &texts, &sorts, false).into_iter().take(MAX_ITEMS).map(|(i, _)| i).collect();
        self.selected = keep.and_then(|k| self.filtered.iter().position(|&i| i == k)).unwrap_or(0);
    }

    pub fn selected_option(&self) -> usize {
        self.selected
    }

    /// The first visible row, so that the selected row is inside the window.
    fn window_start(&self) -> usize {
        window_start(self.selected, self.filtered.len())
    }
}

/// The first of the [`ROWS`] rows shown of a list of `n` with row `selected` in sight.
pub(super) fn window_start(selected: usize, n: usize) -> usize {
    selected.saturating_sub(ROWS - 1).min(n.saturating_sub(ROWS))
}

pub(super) fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Where the word before `at` starts.
fn word_start(rope: &rustaco_core::Rope, at: usize) -> usize {
    let mut i = at;
    while i > 0 && is_word(rope.char(i - 1)) {
        i -= 1;
    }
    i
}

/// A short tag for an LSP `CompletionItemKind`.
fn kind_tag(kind: Option<u64>) -> &'static str {
    match kind {
        Some(2) => "mth",
        Some(3) => "fn",
        Some(4) => "new",
        Some(5) => "fld",
        Some(6) => "var",
        Some(7) => "cls",
        Some(8) => "ifc",
        Some(9) => "mod",
        Some(10) => "prp",
        Some(13) => "enm",
        Some(14) => "kw",
        Some(15) => "snp",
        Some(20) => "mbr",
        Some(21) => "cst",
        Some(22) => "str",
        _ => "",
    }
}

/// A snippet as plain text, and the range of the text the caret goes to (empty: a caret).
pub(crate) fn plain_snippet(src: &str) -> (String, Range<usize>) {
    struct Out {
        text: String,
        chars: usize,
        stops: Vec<(u32, Range<usize>)>,
    }
    fn push(o: &mut Out, c: char) {
        o.text.push(c);
        o.chars += 1;
    }
    /// Reads until `end` (a `}` closing a placeholder) or the end of the input.
    fn run(it: &mut std::iter::Peekable<std::str::Chars<'_>>, o: &mut Out, nested: bool) {
        while let Some(&c) = it.peek() {
            it.next();
            match c {
                '\\' => match it.peek() {
                    Some(&n) if matches!(n, '$' | '}' | '\\' | ',' | '|') => {
                        it.next();
                        push(o, n);
                    }
                    _ => push(o, '\\'),
                },
                '}' if nested => return,
                '$' => dollar(it, o),
                c => push(o, c),
            }
        }
    }
    fn dollar(it: &mut std::iter::Peekable<std::str::Chars<'_>>, o: &mut Out) {
        match it.peek().copied() {
            Some(d) if d.is_ascii_digit() => {
                let mut n = 0u32;
                while let Some(&d) = it.peek() {
                    let Some(v) = d.to_digit(10) else { break };
                    n = n.saturating_mul(10).saturating_add(v);
                    it.next();
                }
                o.stops.push((n, o.chars..o.chars));
            }
            Some('{') => {
                it.next();
                let mut head = String::new();
                while let Some(&c) = it.peek() {
                    if matches!(c, ':' | '|' | '}') {
                        break;
                    }
                    head.push(c);
                    it.next();
                }
                let number = head.parse::<u32>().ok();
                let begin = o.chars;
                match it.peek().copied() {
                    Some(':') => {
                        it.next();
                        run(it, o, true);
                    }
                    Some('|') => {
                        it.next();
                        // Choices: the first one, up to a comma or the closing `|}`.
                        while let Some(&c) = it.peek() {
                            if matches!(c, ',' | '|') {
                                break;
                            }
                            it.next();
                            push(o, c);
                        }
                        for c in it.by_ref() {
                            if c == '}' {
                                break;
                            }
                        }
                    }
                    _ => {
                        it.next();
                    }
                }
                if let Some(n) = number {
                    o.stops.push((n, begin..o.chars));
                }
            }
            Some(c) if c.is_alphabetic() || c == '_' => {
                // A variable such as `$TM_FILENAME` has no value here.
                while it.peek().is_some_and(|c| c.is_alphanumeric() || *c == '_') {
                    it.next();
                }
            }
            _ => push(o, '$'),
        }
    }
    let mut o = Out { text: String::new(), chars: 0, stops: Vec::new() };
    run(&mut src.chars().peekable(), &mut o, false);
    let first = o.stops.iter().filter(|(n, _)| *n > 0).min_by_key(|(n, _)| *n);
    let at = first.or_else(|| o.stops.iter().find(|(n, _)| *n == 0)).map(|(_, r)| r.clone());
    let end = o.chars;
    (o.text, at.unwrap_or(end..end))
}

impl App {
    /// Asks the server for completion at the caret. `trigger` is the character that opened it.
    pub(crate) fn request_completion(&mut self, cx: &mut Cx, trigger: Option<char>, manual: bool) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let now = cx.now();
        let Some(live) = self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) else { return };
        let (ext, Some(buffer)) = (live.ext, live.buffers.iter().find(|b| b.id == path)) else { return };
        let Some(lsp) = live.lsp.as_mut() else {
            if manual {
                self.say("No language server for this file");
            }
            return;
        };
        let editor = buffer.editor;
        // One request at a time; a later keystroke asks again when this one is answered.
        if cx.read(&ext, |s| s.pending.iter().any(|p| matches!(p.kind, Kind::Completion { .. }))) {
            return;
        }
        let asked = cx.read(&editor, |e| {
            let caret = e.doc.selections().primary().head;
            let start = if trigger.is_some_and(|c| !is_word(c)) { caret } else { word_start(e.doc.rope(), caret) };
            let version = e.doc.model().version();
            lsp.ask_completion(&path, e.doc.model(), caret, trigger).map(|rx| (caret, start, version, rx))
        });
        match asked {
            Some((caret, start, version, rx)) => {
                let p = Pending::new(Kind::Completion { start, caret, manual }, &path, version, rx, now);
                cx.update(&ext, |s, _| s.pending.push(p));
                cx.request_frame_at(now + 0.03);
            }
            None if manual => self.say("The language server is not ready"),
            None => {}
        }
    }

    #[allow(clippy::too_many_arguments, reason = "the meta of the request and its answer")]
    pub(crate) fn finish_completion(
        &mut self,
        cx: &mut Cx,
        path: &str,
        version: u64,
        start: usize,
        caret: usize,
        manual: bool,
        value: &JsonValue,
    ) {
        let Some(live) = self.live() else { return };
        let (ext, Some(buffer), Some(lsp)) = (live.ext, live.buffer(path), live.lsp.as_ref()) else { return };
        // Typing since the request is fine as long as it only extended the word.
        let still_good = cx.read(&buffer.editor, |e| {
            let m = e.doc.model();
            m.version() == version
                || m.events_since(version)
                    .is_ok_and(|mut ev| ev.all(|x| x.start >= start && x.old_end == x.start && !x.text.contains('\n')))
        });
        if !still_good || self.active_buffer_id(cx).as_deref() != Some(path) {
            return;
        }
        let (items, now_caret, word, now_start) = cx.read(&buffer.editor, |e| {
            let items = lsp.completion_items(e.doc.model(), value);
            let caret_now = e.doc.selections().primary().head;
            let s = start.min(caret_now);
            let word: String = e.doc.rope().slice(s..caret_now).to_string();
            (items, caret_now, word, s)
        });
        let _ = now_caret;
        if items.is_empty() || word.chars().count() > MAX_PREFIX {
            if manual {
                self.say("No suggestions");
            }
            return;
        }
        let mut c = Completion {
            path: path.to_owned(),
            items,
            start: now_start,
            asked_at: caret,
            filtered: Vec::new(),
            selected: 0,
        };
        c.refilter(&word);
        if c.filtered.is_empty() {
            if manual {
                self.say("No suggestions");
            }
            return;
        }
        cx.update(&ext, |s, _| s.completion = Some(c));
    }

    /// Called when the active buffer changed: filters an open list, closes it, or asks for a
    /// new one after a typed character.
    pub(crate) fn completion_follows(&mut self, cx: &mut Cx, path: &str, typed: Option<char>, focused: bool) {
        let Some(live) = self.live() else { return };
        let (ext, Some(buffer)) = (live.ext, live.buffer(path)) else { return };
        let triggers = live.lsp.as_ref().map(|l| l.trigger_characters()).unwrap_or_default();
        let open = cx.read(&ext, |s| s.completion.as_ref().map(|c| (c.start, c.path.clone())));
        let (caret, text_to_caret) = cx.read(&buffer.editor, |e| {
            let caret = e.doc.selections().primary().head;
            (caret, e.doc.rope().slice(open.as_ref().map_or(caret, |o| o.0.min(caret))..caret).to_string())
        });
        if let Some((start, p)) = open {
            let in_word = p == path
                && caret >= start
                && text_to_caret.chars().all(is_word)
                && text_to_caret.chars().count() <= MAX_PREFIX;
            if !focused || !in_word {
                // A trigger character after a closed list may open a new one.
                self.close_completion(cx);
            } else {
                cx.update(&ext, |s, _| {
                    if let Some(c) = s.completion.as_mut() {
                        c.refilter(&text_to_caret);
                    }
                });
                if cx.read(&ext, |s| s.completion.as_ref().is_some_and(|c| c.filtered.is_empty())) {
                    self.close_completion(cx);
                }
                return;
            }
        }
        let Some(c) = typed else { return };
        if !focused {
            return;
        }
        if triggers.contains(&c) {
            self.request_completion(cx, Some(c), false);
        } else if is_word(c) {
            self.request_completion(cx, None, false);
        }
    }

    pub(crate) fn close_completion(&mut self, cx: &mut Cx) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        if cx.read(&ext, |s| s.completion.is_some()) {
            cx.update(&ext, |s, _| s.completion = None);
        }
    }

    /// Inserts the completion at index `pick` of the visible list (the selected one for
    /// `None`) with its additional edits, and puts the caret where a snippet says.
    pub(crate) fn accept_completion(&mut self, cx: &mut Cx, pick: Option<usize>) {
        let Some(live) = self.live() else { return };
        let ext = live.ext;
        let Some((path, item, start, asked_at)) = cx.read(&ext, |s| {
            let c = s.completion.as_ref()?;
            let item = c.items.get(*c.filtered.get(pick.unwrap_or(c.selected))?)?.clone();
            Some((c.path.clone(), item, c.start, c.asked_at))
        }) else {
            return;
        };
        let Some(buffer) = live.buffer(&path) else { return };
        cx.update(&buffer.editor, |e, _| {
            let len = e.doc.len_chars();
            let caret = e.doc.selections().primary().head;
            let (from, to) = match &item.range {
                Some(r) => (r.start, (r.end + caret.saturating_sub(asked_at)).max(r.start)),
                None => (start.min(caret), caret),
            };
            let (from, to) = (from.min(len), to.min(len));
            let (text, stop) = if item.is_snippet {
                plain_snippet(&item.insert_text)
            } else {
                let n = item.insert_text.chars().count();
                (item.insert_text.clone(), n..n)
            };
            let mut edits = vec![Edit::new(from, to, text)];
            let mut shift = 0isize;
            for a in &item.additional_edits {
                let (s, t) = (a.range.start.min(len), a.range.end.min(len).max(a.range.start.min(len)));
                if t <= from {
                    shift += a.text.chars().count() as isize - (t - s) as isize;
                }
                edits.push(Edit::new(s, t, a.text.clone()));
            }
            e.doc.apply_edits(edits);
            let base = (from as isize + shift).max(0) as usize;
            let sel = Selection::new(base + stop.start, base + stop.end);
            e.doc.set_selections(Selections::single(sel));
            e.view.reveal(e.doc.rope(), sel.head);
        });
        self.close_completion(cx);
        cx.request_focus(self.active_editor_element(cx).unwrap_or_else(|| ids::editor(&path)));
    }

    /// The completion list as a floating card at the start of the word, if one is open.
    pub(crate) fn completion_card(&self, cx: &mut Cx) -> Option<Element> {
        let live = self.live()?;
        let path = self.active_buffer_id(cx)?;
        let (path_of, items, selected, first, start, n) = cx.read(&live.ext, |s| {
            let c = s.completion.as_ref()?;
            let rows: Vec<(usize, &CompletionItem)> = c
                .filtered
                .iter()
                .enumerate()
                .skip(c.window_start())
                .take(ROWS)
                .map(|(k, &i)| (k, &c.items[i]))
                .collect();
            let owned: Vec<(usize, String, String, &'static str)> = rows
                .into_iter()
                .map(|(k, it)| (k, it.label.clone(), it.detail.clone().unwrap_or_default(), kind_tag(it.kind)))
                .collect();
            Some((c.path.clone(), owned, c.selected, c.window_start(), c.start, c.filtered.len()))
        })?;
        if path_of != path {
            return None;
        }
        let buffer = live.buffer(&path)?;
        let area = cx.rect_of(self.active_editor_element(cx)?)?;
        let caret = cx.read(&buffer.editor, |e| e.view.position_rect(e.doc.rope(), start))?;
        let anchor = taco_render::Rect::new(area.x + caret.x, area.y + caret.y, 0.0, caret.height);
        let t = cx.theme.clone();
        let q = self.queue;
        let row_h = t.row_height();
        let _ = first;
        let mut column = div().col().w(380.0).py(2.0);
        for (k, label, detail, tag) in items {
            let is_selected = k == selected;
            let mut row = div()
                .id(completion_option_id(k))
                .row()
                .items_center()
                .gap(8.0)
                .h(row_h)
                .px(8.0)
                .no_shrink()
                .clip()
                .bg(if is_selected { t.selection } else { taco_render::Color::TRANSPARENT })
                .hover_bg(t.hover)
                .on_click(move |cx, _| send(cx, q, Msg::Ext(ExtMsg::AcceptCompletion(Some(k)))))
                .child(text(tag, t.code_text().line_height(16.0), t.text_muted).w(28.0).no_shrink())
                .child(text(&label, t.code_text().line_height(16.0), t.text).no_shrink());
            if !detail.is_empty() {
                row = row.child(div().grow(1.0)).child(text(&detail, t.code_text().line_height(16.0), t.text_muted));
            }
            let label_for_access = if detail.is_empty() { label } else { format!("{label}, {detail}") };
            column = column.child(row.access(
                Access::new(Role::ListBoxOption).label(label_for_access).selected(is_selected).position(k + 1, n),
            ));
        }
        let list =
            column.id(completion_list_id()).bg(t.raised).border(t.line_strong).floating(anchor, Side::Below).access(
                Access::new(Role::ListBox)
                    .label("Completions")
                    .size_of_set(n)
                    .active_descendant(completion_option_id(selected)),
            );
        Some(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(src: &str) -> (String, String) {
        let (text, r) = plain_snippet(src);
        let sel: String = text.chars().skip(r.start).take(r.len()).collect();
        let caret: String = text.chars().take(r.start).collect();
        (text, format!("{caret}|{sel}"))
    }

    #[test]
    fn a_snippet_without_stops_puts_the_caret_at_the_end() {
        assert_eq!(plain("println!"), ("println!".to_owned(), "println!|".to_owned()));
    }

    #[test]
    fn tab_stops_placeholders_and_the_final_stop() {
        assert_eq!(plain("foo($0)"), ("foo()".to_owned(), "foo(|".to_owned()));
        // The first stop wins over $0, and its placeholder is selected.
        let (text, at) = plain("fn ${1:name}(${2:args}) {\n\t$0\n}");
        assert_eq!(text, "fn name(args) {\n\t\n}");
        assert_eq!(at, "fn |name");
        assert_eq!(plain("a$1b$2c").1, "a|");
    }

    #[test]
    fn choices_variables_nesting_and_escapes() {
        assert_eq!(plain("${1|one,two,three|} x").0, "one x");
        assert_eq!(plain("$TM_FILENAME_BASE!").0, "!");
        assert_eq!(plain("${1:a ${2:b}}").0, "a b");
        assert_eq!(plain(r"cost: \$5 \} \\").0, r"cost: $5 } \");
        assert_eq!(plain("a$").0, "a$");
    }

    #[test]
    fn a_window_keeps_the_selected_row_visible() {
        let mut c = Completion {
            path: String::new(),
            items: Vec::new(),
            start: 0,
            asked_at: 0,
            filtered: (0..20).collect(),
            selected: 0,
        };
        assert_eq!(c.window_start(), 0);
        c.selected = 7;
        assert_eq!(c.window_start(), 0);
        c.selected = 8;
        assert_eq!(c.window_start(), 1);
        c.selected = 19;
        assert_eq!(c.window_start(), 12);
    }

    #[test]
    fn filtering_ranks_prefix_matches_first_and_keeps_the_selection() {
        let mut c = Completion {
            path: String::new(),
            items: ["print", "println!", "format!", "sprint"].iter().map(|l| CompletionItem::new(*l)).collect(),
            start: 0,
            asked_at: 0,
            filtered: Vec::new(),
            selected: 0,
        };
        c.refilter("");
        assert_eq!(c.filtered.len(), 4);
        c.refilter("pri");
        let labels: Vec<&str> = c.filtered.iter().map(|&i| c.items[i].label.as_str()).collect();
        assert!(labels.contains(&"print") && labels.contains(&"println!"));
        assert!(!labels.contains(&"format!"));
        assert!(labels[0].starts_with("pri"), "{labels:?}");
    }

    #[test]
    fn word_start_stops_at_non_word_chars() {
        let rope = rustaco_core::Rope::from_str("let foo.bar_baz");
        assert_eq!(word_start(&rope, 15), 8);
        assert_eq!(word_start(&rope, 7), 4);
        assert_eq!(word_start(&rope, 8), 8);
    }
}
