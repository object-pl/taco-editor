//! Going somewhere: to a definition (F12, Ctrl+click), back to where the jump started
//! (Alt+Left), through the references of a symbol (Shift+F12) and between problems (F8).
//!
//! One answer with one place jumps at once. Several places, and every list of references, go
//! to the references panel in the bottom area; its rows open the place and keep the way back.

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use rustaco_core::Rope;
use rustaco_lsp::{JsonValue, Location, PositionEncoding};
use taco_ui::widgets::{ListState, RowContent, list};
use taco_ui::{Cx, Element, Entity, div, text};

use super::{ExtMsg, Kind, Pending, references_id};
use crate::app::{App, BottomView, Msg, send};

/// Where a jump started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Jump {
    pub path: String,
    pub offset: usize,
}

/// A place a list leads to, with the line it is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub path: String,
    pub line: usize,
    /// Chars from the start of the line.
    pub column: usize,
    pub preview: String,
}

pub(crate) struct RefList {
    pub title: String,
    pub entries: Vec<Target>,
    pub list: Entity<ListState>,
}

/// Jumps remembered for the way back.
const BACK_LIMIT: usize = 50;
/// Places a list keeps.
const MAX_TARGETS: usize = 500;

/// A column given in the server's units, as chars of `line`.
fn column_in_chars(line: &str, character: usize, encoding: PositionEncoding) -> usize {
    match encoding {
        PositionEncoding::Utf8 => {
            let mut bytes = 0;
            for (i, c) in line.chars().enumerate() {
                if bytes >= character {
                    return i;
                }
                bytes += c.len_utf8();
            }
            line.chars().count()
        }
        PositionEncoding::Utf16 => {
            let mut units = 0;
            for (i, c) in line.chars().enumerate() {
                if units >= character {
                    return i;
                }
                units += c.len_utf16();
            }
            line.chars().count()
        }
    }
}

fn line_of(text: &str, line: usize) -> &str {
    text.lines().nth(line).unwrap_or("")
}

impl App {
    fn remember_jump(&mut self, cx: &mut Cx) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let Some(live) = self.live() else { return };
        let Some(buffer) = live.buffer(&path) else { return };
        let offset = cx.read(&buffer.editor, |e| e.doc.selections().primary().head);
        let ext = live.ext;
        cx.update(&ext, |s, _| {
            if s.back.last().is_some_and(|j| j.path == path && j.offset == offset) {
                return;
            }
            s.back.push(Jump { path, offset });
            if s.back.len() > BACK_LIMIT {
                s.back.remove(0);
            }
        });
    }

    /// Opens `path` with the caret at a char offset.
    fn open_offset(&mut self, cx: &mut Cx, path: &str, offset: usize) {
        self.open_file(cx, path);
        let Some(buffer) = self.live().and_then(|l| l.buffer(path)) else { return };
        cx.update(&buffer.editor, |e, _| {
            let at = offset.min(e.doc.len_chars());
            e.doc.set_selections(rustaco_core::Selections::single(rustaco_core::Selection::cursor(at)));
            e.view.reveal(e.doc.rope(), at);
        });
    }

    pub(crate) fn go_back(&mut self, cx: &mut Cx) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        match cx.update(&ext, |s, _| s.back.pop()) {
            Some(j) => self.open_offset(cx, &j.path, j.offset),
            None => self.say("Nowhere to go back to"),
        }
    }

    pub(crate) fn request_definition(&mut self, cx: &mut Cx, at: Option<usize>) {
        self.ask_places(cx, at, "textDocument/definition", "definitions", true);
    }

    pub(crate) fn request_references(&mut self, cx: &mut Cx) {
        self.ask_places(cx, None, "textDocument/references", "references", false);
    }

    fn ask_places(&mut self, cx: &mut Cx, at: Option<usize>, method: &str, what: &str, definition: bool) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let now = cx.now();
        let Some(live) = self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) else { return };
        let (ext, Some(buffer)) = (live.ext, live.buffers.iter().find(|b| b.id == path)) else { return };
        let editor = buffer.editor;
        let Some(lsp) = live.lsp.as_mut() else {
            self.say("No language server for this file");
            return;
        };
        let extra = if definition {
            JsonValue::Object(Default::default())
        } else {
            serde_json::json!({ "context": { "includeDeclaration": true } })
        };
        let asked = cx.read(&editor, |e| {
            let caret = e.doc.selections().primary().head;
            let version = e.doc.model().version();
            lsp.ask(&path, e.doc.model(), at.unwrap_or(caret), method, extra).map(|rx| (caret, version, rx))
        });
        match asked {
            Some((caret, version, rx)) => {
                let kind = if definition { Kind::Definition { from: caret } } else { Kind::References };
                let p = Pending::new(kind, &path, version, rx, now);
                cx.update(&ext, |s, _| s.pending.push(p));
                cx.request_frame_at(now + 0.03);
            }
            None => self.say(format!("The language server is not ready for {what}")),
        }
    }

    /// The places of an answer, as targets with the line they are on. Places outside the
    /// workspace are left out.
    fn targets_of(&self, cx: &Cx, path: &str, value: &JsonValue) -> (Vec<Target>, usize) {
        let Some(live) = self.live() else { return (Vec::new(), 0) };
        let (Some(buffer), Some(lsp)) = (live.buffer(path), live.lsp.as_ref()) else { return (Vec::new(), 0) };
        let locations: Vec<Location> = cx.read(&buffer.editor, |e| lsp.locations_of(path, e.doc.model(), value));
        let encoding = lsp.encoding();
        let ws = &self.slots[self.active].ws;
        let mut texts: HashMap<String, String> = HashMap::new();
        let mut outside = 0;
        let mut out = Vec::new();
        for loc in locations.iter().take(MAX_TARGETS) {
            let Some(target_path) = lsp.relative_path(&loc.uri) else {
                outside += 1;
                continue;
            };
            // The text of the file: the buffer when it is open, else the file.
            if !texts.contains_key(&target_path) {
                let text = match live.buffer(&target_path) {
                    Some(b) => cx.read(&b.editor, |e| e.doc.text()),
                    None => ws
                        .read(Path::new(&target_path))
                        .map(|b| String::from_utf8_lossy(&b).into_owned())
                        .unwrap_or_default(),
                };
                texts.insert(target_path.clone(), text);
            }
            let text = &texts[&target_path];
            let (line, column) = match &loc.range {
                Some(r) => {
                    let rope = Rope::from_str(text);
                    let start = r.start.min(rope.len_chars());
                    let line = rope.char_to_line(start);
                    (line, start - rope.line_to_char(line))
                }
                None => {
                    let line = loc.lsp_range["start"]["line"].as_u64().unwrap_or(0) as usize;
                    let character = loc.lsp_range["start"]["character"].as_u64().unwrap_or(0) as usize;
                    (line, column_in_chars(line_of(text, line), character, encoding))
                }
            };
            out.push(Target {
                path: target_path.clone(),
                line,
                column,
                preview: line_of(text, line).trim().to_owned(),
            });
        }
        (out, outside)
    }

    pub(crate) fn finish_definition(&mut self, cx: &mut Cx, path: &str, _from: usize, value: &JsonValue) {
        let (targets, outside) = self.targets_of(cx, path, value);
        match targets.len() {
            0 if outside > 0 => self.say("The definition is outside the workspace"),
            0 => self.say("No definition found"),
            1 => {
                self.remember_jump(cx);
                let t = &targets[0];
                self.open_at(cx, &t.path, t.line, t.column);
            }
            n => {
                self.show_places(cx, format!("Definitions ({n})"), targets);
            }
        }
    }

    pub(crate) fn finish_references(&mut self, cx: &mut Cx, path: &str, value: &JsonValue) {
        let (targets, _) = self.targets_of(cx, path, value);
        if targets.is_empty() {
            self.say("No references found");
            return;
        }
        let n = targets.len();
        self.show_places(cx, format!("References ({n})"), targets);
    }

    fn show_places(&mut self, cx: &mut Cx, title: String, entries: Vec<Target>) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        let list = cx.new_entity(ListState { selected: Some(0), ..ListState::default() });
        if let Some(old) = cx.update(&ext, |s, _| s.refs.replace(RefList { title, entries, list })) {
            cx.remove(old.list);
        }
        self.bottom = Some(BottomView::References);
        let n = cx.read(&ext, |s| s.refs.as_ref().map_or(0, |r| r.entries.len()));
        self.say(format!("{n} places listed in the References panel"));
    }

    pub(crate) fn open_reference(&mut self, cx: &mut Cx, i: usize) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        let Some(t) = cx.read(&ext, |s| s.refs.as_ref().and_then(|r| r.entries.get(i).cloned())) else { return };
        self.remember_jump(cx);
        self.open_at(cx, &t.path, t.line, t.column);
    }

    /// The next or previous problem after the caret, across files, wrapping round.
    pub(crate) fn step_problem(&mut self, cx: &mut Cx, forward: bool) {
        let Some(live) = self.live() else { return };
        if live.problems.is_empty() {
            self.say("No problems have been reported");
            return;
        }
        let here = self.active_buffer_id(cx).and_then(|id| {
            let b = live.buffer(&id)?;
            let s = cx.read(&b.editor, |e| e.accessibility());
            Some((id, s.caret.line, s.caret.column))
        });
        let keys: Vec<(&str, usize, usize)> =
            live.problems.iter().map(|p| (p.path.as_str(), p.line, p.column)).collect();
        let Some(i) = pick_problem(&keys, here.as_ref().map(|(p, l, c)| (p.as_str(), *l, *c)), forward) else {
            return;
        };
        let p = live.problems[i].clone();
        self.open_at(cx, &p.path, p.line, p.column);
        let kind = if p.error { "error" } else { "warning" };
        self.say(format!(
            "Problem {} of {}, {kind}: {}",
            i + 1,
            self.live().map_or(0, |l| l.problems.len()),
            p.message
        ));
    }

    /// The body of the references panel.
    pub(crate) fn references_body(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let Some(live) = self.live() else { return div() };
        let Some((entries, state)) = cx.read(&live.ext, |s| s.refs.as_ref().map(|r| (r.entries.clone(), r.list)))
        else {
            return div().col().p(12.0).child(text(
                "Nothing listed yet. Shift+F12 lists references.",
                t.ui_text(),
                t.text_muted,
            ));
        };
        let rows = Rc::new(entries);
        let source = rows.clone();
        list(
            cx,
            references_id(),
            "References",
            &state,
            rows.len(),
            t.row_height(),
            move |cx, i, _| {
                let t = &cx.theme;
                let r = &source[i];
                RowContent {
                    element: div()
                        .row()
                        .items_center()
                        .gap(12.0)
                        .px(12.0)
                        .grow(1.0)
                        .child(text(&r.preview, t.code_text().line_height(16.0), t.text).grow(1.0))
                        .child(text(
                            format!("{}:{}", r.path, r.line + 1),
                            t.code_text().line_height(16.0),
                            t.text_muted,
                        )),
                    label: format!("{}, line {}: {}", r.path, r.line + 1, r.preview),
                }
            },
            Some(Rc::new(move |cx, i| send(cx, q, Msg::Ext(ExtMsg::OpenReference(i))))),
        )
        .grow(1.0)
    }

    /// The title of the references panel.
    pub(crate) fn references_title(&self, cx: &Cx) -> Option<String> {
        let live = self.live()?;
        cx.read(&live.ext, |s| s.refs.as_ref().map(|r| r.title.clone()))
    }
}

/// Releases the entities of the features when a workspace is deactivated.
pub(crate) fn release(cx: &mut Cx, ext: Entity<super::EditorExt>) {
    if let Some(r) = cx.update(&ext, |s, _| s.refs.take()) {
        cx.remove(r.list);
    }
    cx.remove(ext);
}

/// The index of the problem after (or before) `here`, wrapping, among `problems` sorted by
/// path and position.
fn pick_problem(problems: &[(&str, usize, usize)], here: Option<(&str, usize, usize)>, forward: bool) -> Option<usize> {
    if problems.is_empty() {
        return None;
    }
    let Some(here) = here else {
        return Some(if forward { 0 } else { problems.len() - 1 });
    };
    if forward {
        problems.iter().position(|p| *p > here).or(Some(0))
    } else {
        problems.iter().rposition(|p| *p < here).or(Some(problems.len() - 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_columns_become_chars() {
        // "a" + emoji (2 UTF-16 units, 4 bytes) + "b"
        let line = "a\u{1F600}b";
        assert_eq!(column_in_chars(line, 3, PositionEncoding::Utf16), 2);
        assert_eq!(column_in_chars(line, 5, PositionEncoding::Utf8), 2);
        assert_eq!(column_in_chars(line, 99, PositionEncoding::Utf8), 3);
        assert_eq!(column_in_chars("abc", 2, PositionEncoding::Utf16), 2);
    }

    #[test]
    fn problems_are_stepped_through_and_wrap() {
        let p = [("a.rs", 1, 0), ("a.rs", 5, 2), ("b.rs", 0, 0)];
        assert_eq!(pick_problem(&p, Some(("a.rs", 1, 0)), true), Some(1));
        assert_eq!(pick_problem(&p, Some(("a.rs", 3, 0)), true), Some(1));
        assert_eq!(pick_problem(&p, Some(("b.rs", 0, 0)), true), Some(0));
        assert_eq!(pick_problem(&p, Some(("a.rs", 5, 2)), false), Some(0));
        assert_eq!(pick_problem(&p, Some(("a.rs", 1, 0)), false), Some(2));
        assert_eq!(pick_problem(&p, None, false), Some(2));
        assert_eq!(pick_problem(&[], None, true), None);
    }
}
