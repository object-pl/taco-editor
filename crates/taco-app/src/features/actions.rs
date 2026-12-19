//! Signature help, code actions, rename and formatting: the features the server offers from
//! `textDocument/signatureHelp`, `textDocument/codeAction`, `textDocument/rename` and
//! `textDocument/formatting`.
//!
//! Signature help reuses the hover card and stays open while the call is typed.
//! Code actions open a list at the caret; the chosen one applies its edit and runs its command.
//! Rename asks for the new name in a dialog, then applies the workspace edit to the open buffers.
//! Formatting applies the edits of the whole document in one undo step.

use std::ops::Range;
use std::rc::Rc;

use rustaco_core::{Document, Edit};
use rustaco_lsp::{JsonValue, SignatureHelp, TextEdit, WorkspaceEdit};
use taco_render::{Color, Rect};
use taco_ui::widgets::{ButtonKind, InputHooks, InputState, button, dialog, input};
use taco_ui::{Access, Cx, Element, Entity, Role, Side, div, text};

use super::hover::{Block, HoverCard, parse_markdown, word_bounds};
use super::{
    ExtMsg, Kind, Pending, QuickFixList, RenamePrompt, quick_fix_list_id, quick_fix_option_id, rename_cancel_id,
    rename_confirm_id, rename_dialog_id, rename_input_id,
};
use crate::app::{App, Msg, ids, send};
use crate::view::modal_width;

/// Width of the rename dialog, clamped to narrow phone viewports.
const DIALOG_WIDTH: f32 = 440.0;

/// The active signature, its active parameter and its documentation as card blocks.
fn signature_blocks(help: &SignatureHelp) -> Vec<Block> {
    let index = help.active_signature.min(help.signatures.len().saturating_sub(1));
    let Some((label, doc, params)) = help.signatures.get(index) else { return Vec::new() };
    let mut blocks = vec![Block::Code(label.clone())];
    if let Some(param) = params.get(help.active_parameter) {
        blocks.push(Block::ActiveParameter(format!("Parameter: {param}")));
    }
    if let Some(doc) = doc {
        blocks.extend(parse_markdown(doc));
    }
    blocks
}

/// Applies server edits to a document in one undo step and returns the caret after them.
fn apply_lsp_edits(doc: &mut Document, edits: &[TextEdit]) -> usize {
    if edits.is_empty() {
        return doc.selections().primary().head;
    }
    let len = doc.len_chars();
    let mapped: Vec<Edit> = edits
        .iter()
        .map(|t| {
            let start = t.range.start.min(len);
            let end = t.range.end.min(len).max(start);
            Edit::new(start, end, t.text.clone())
        })
        .collect();
    doc.apply_edits(mapped);
    doc.selections().primary().head
}

/// A word that can be renamed: non-empty and made of letters, digits or underscores.
fn is_symbol_word(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

impl App {
    /// Asks the server for the signature of the call at the caret (Ctrl+Shift+Space).
    pub(crate) fn request_signature_help(&mut self, cx: &mut Cx) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let now = cx.now();
        let Some(live) = self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) else { return };
        let (ext, Some(buffer)) = (live.ext, live.buffers.iter().find(|b| b.id == path)) else { return };
        let editor = buffer.editor;
        let asked = match live.lsp.as_mut() {
            Some(lsp) => cx.read(&editor, |e| {
                let caret = e.doc.selections().primary().head;
                let version = e.doc.model().version();
                lsp.ask_signature_help(&path, e.doc.model(), caret).map(|rx| (caret, version, rx))
            }),
            None => {
                self.say("No language server for this file");
                return;
            }
        };
        match asked {
            Some((at, version, rx)) => {
                let p = Pending::new(Kind::SignatureHelp { at }, &path, version, rx, now);
                cx.update(&ext, |s, _| s.pending.push(p));
                cx.request_frame_at(now + 0.03);
            }
            None => self.say("The language server is not ready for signature help"),
        }
    }

    pub(crate) fn finish_signature_help(
        &mut self,
        cx: &mut Cx,
        path: &str,
        version: u64,
        at: usize,
        value: &JsonValue,
    ) {
        let Some(live) = self.live() else { return };
        let ext = live.ext;
        let (Some(buffer), Some(lsp)) = (live.buffer(path), live.lsp.as_ref()) else { return };
        let (stale, help) =
            cx.read(&buffer.editor, |e| (e.doc.model().version() != version, lsp.signature_help_of(value)));
        if stale || self.active_buffer_id(cx).as_deref() != Some(path) {
            return;
        }
        let Some(help) = help.filter(|h| !h.signatures.is_empty()) else {
            self.say("No signature help here");
            return;
        };
        let card = HoverCard {
            path: path.to_owned(),
            range: at..at,
            blocks: signature_blocks(&help),
            problems: Vec::new(),
            signature: true,
        };
        cx.update(&ext, |s, _| {
            s.hover = Some(card);
            s.over_card = false;
        });
        self.close_completion(cx);
    }

    /// Asks the server for the code actions at the diagnostic under the caret, or at the caret.
    pub(crate) fn request_code_actions(&mut self, cx: &mut Cx) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let now = cx.now();
        let Some(live) = self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) else { return };
        let (ext, Some(buffer)) = (live.ext, live.buffers.iter().find(|b| b.id == path)) else { return };
        let editor = buffer.editor;
        let caret = cx.read(&editor, |e| e.doc.selections().primary().head);
        let range = code_action_range(cx, ext, &editor, &path, caret);
        let asked = match live.lsp.as_mut() {
            Some(lsp) => cx.read(&editor, |e| {
                let version = e.doc.model().version();
                lsp.ask_code_actions(&path, e.doc.model(), range.clone()).map(|rx| (version, rx))
            }),
            None => {
                self.say("No language server for this file");
                return;
            }
        };
        match asked {
            Some((version, rx)) => {
                let p = Pending::new(Kind::CodeActions, &path, version, rx, now);
                cx.update(&ext, |s, _| s.pending.push(p));
                cx.request_frame_at(now + 0.03);
            }
            None => self.say("The language server is not ready for code actions"),
        }
    }

    pub(crate) fn finish_code_actions(&mut self, cx: &mut Cx, path: &str, version: u64, value: &JsonValue) {
        let Some(live) = self.live() else { return };
        let (Some(buffer), Some(lsp)) = (live.buffer(path), live.lsp.as_ref()) else { return };
        let ext = live.ext;
        let (stale, actions) = cx.read(&buffer.editor, |e| {
            (e.doc.model().version() != version, lsp.code_actions_of(path, e.doc.model(), value))
        });
        if stale || self.active_buffer_id(cx).as_deref() != Some(path) {
            return;
        }
        if actions.is_empty() {
            self.say("No code actions here");
            return;
        }
        cx.update(&ext, |s, _| {
            s.quick_fixes = Some(QuickFixList { path: path.to_owned(), actions, selected: 0 });
        });
        self.close_completion(cx);
    }

    /// The quick fix list as a floating card at the caret, if one is open.
    pub(crate) fn quick_fix_card(&self, cx: &mut Cx) -> Option<Element> {
        let live = self.live()?;
        let path = self.active_buffer_id(cx)?;
        let (titles, selected) = cx.read(&live.ext, |s| {
            let l = s.quick_fixes.as_ref()?;
            if l.path != path {
                return None;
            }
            Some((l.actions.iter().map(|a| a.title.clone()).collect::<Vec<_>>(), l.selected))
        })?;
        let buffer = live.buffer(&path)?;
        let area = cx.rect_of(self.active_editor_element(cx)?)?;
        let caret = cx.read(&buffer.editor, |e| {
            let at = e.doc.selections().primary().head;
            e.view.position_rect(e.doc.rope(), at)
        })?;
        let anchor = Rect::new(area.x + caret.x, area.y + caret.y, 0.0, caret.height);
        let t = cx.theme.clone();
        let q = self.queue;
        let row_h = t.row_height();
        let n = titles.len();
        let mut column = div().col().py(2.0).w(380.0);
        for (k, title) in titles.into_iter().enumerate() {
            let is_selected = k == selected;
            let row = div()
                .id(quick_fix_option_id(k))
                .row()
                .items_center()
                .gap(8.0)
                .h(row_h)
                .px(8.0)
                .no_shrink()
                .clip()
                .bg(if is_selected { t.selection } else { Color::TRANSPARENT })
                .hover_bg(t.hover)
                .on_click(move |cx, _| send(cx, q, Msg::Ext(ExtMsg::ApplyCodeAction(k))))
                .child(text(&title, t.ui_text(), t.text).no_shrink());
            column = column.child(
                row.access(Access::new(Role::ListBoxOption).label(title).selected(is_selected).position(k + 1, n)),
            );
        }
        Some(
            column.id(quick_fix_list_id()).bg(t.raised).border(t.line_strong).floating(anchor, Side::Below).access(
                Access::new(Role::ListBox)
                    .label("Code actions")
                    .size_of_set(n)
                    .active_descendant(quick_fix_option_id(selected)),
            ),
        )
    }

    /// Applies the code action at index `i` of the visible list: its edit, then its command.
    pub(crate) fn apply_code_action(&mut self, cx: &mut Cx, i: usize) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        let picked = cx.read(&ext, |s| {
            let l = s.quick_fixes.as_ref()?;
            l.actions.get(i).cloned().map(|a| (l.path.clone(), a))
        });
        let Some((path, action)) = picked else { return };
        cx.update(&ext, |s, _| s.quick_fixes = None);
        self.close_completion(cx);
        if let Some(edit) = &action.edit
            && self.apply_workspace_edit(cx, &path, edit) > 0
        {
            self.focus_buffer(cx, &path);
        }
        let mut failure = None;
        if let Some(command) = &action.command {
            let now = cx.now();
            let asked = match self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) {
                Some(live) => {
                    let version =
                        live.buffer(&path).map(|b| cx.read(&b.editor, |e| e.doc.model().version())).unwrap_or(0);
                    match live.lsp.as_mut() {
                        Some(lsp) => lsp.ask_execute_command(command).map(|rx| (version, rx)),
                        None => None,
                    }
                }
                None => None,
            };
            match asked {
                Some((version, rx)) => {
                    let p = Pending::new(Kind::ExecuteCommand, &path, version, rx, now);
                    cx.update(&ext, |s, _| s.pending.push(p));
                    cx.request_frame_at(now + 0.03);
                }
                None => failure = Some("The language server is not ready for the command"),
            }
        }
        match failure {
            Some(msg) => self.say(msg),
            None => self.say(format!("Applied {}", action.title)),
        }
    }

    pub(crate) fn close_code_actions(&mut self, cx: &mut Cx) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        if cx.read(&ext, |s| s.quick_fixes.is_some()) {
            cx.update(&ext, |s, _| s.quick_fixes = None);
        }
    }

    /// Applies a workspace edit to the buffer it was asked about and to the other open buffers.
    /// Returns how many buffers changed.
    fn apply_workspace_edit(&mut self, cx: &mut Cx, path: &str, edit: &WorkspaceEdit) -> usize {
        let Some(live) = self.live() else { return 0 };
        let mut changed = 0;
        if !edit.local.is_empty()
            && let Some(buffer) = live.buffer(path)
        {
            let caret = cx.update(&buffer.editor, |e, _| apply_lsp_edits(&mut e.doc, &edit.local));
            cx.update(&buffer.editor, |e, _| e.view.reveal(e.doc.rope(), caret));
            changed += 1;
        }
        if let Some(lsp) = live.lsp.as_ref() {
            for (uri, raw) in &edit.other {
                let Some(rel) = lsp.relative_path(uri) else { continue };
                let Some(buffer) = live.buffer(&rel) else { continue };
                let edits: Vec<TextEdit> = cx.read(&buffer.editor, |e| {
                    let model = e.doc.model();
                    raw.iter()
                        .filter_map(|v| {
                            let range = lsp.char_range_of(model, &v["range"])?;
                            Some(TextEdit::new(range, v["newText"].as_str().unwrap_or("")))
                        })
                        .collect()
                });
                if edits.is_empty() {
                    continue;
                }
                cx.update(&buffer.editor, |e, _| {
                    apply_lsp_edits(&mut e.doc, &edits);
                });
                changed += 1;
            }
        }
        changed
    }

    fn focus_buffer(&mut self, cx: &mut Cx, path: &str) {
        let id = self.active_editor_element(cx).unwrap_or_else(|| ids::editor(path));
        cx.request_focus(id);
    }

    /// Opens the rename prompt with the word under the caret filled in (F2).
    pub(crate) fn open_rename_prompt(&mut self, cx: &mut Cx) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let Some(live) = self.live() else { return };
        let Some(buffer) = live.buffer(&path) else { return };
        let ext = live.ext;
        let editor = buffer.editor;
        let (at, current) = cx.read(&editor, |e| {
            let rope = e.doc.rope();
            let caret = e.doc.selections().primary().head;
            let bounds = word_bounds(rope, caret);
            (bounds.start, rope.slice(bounds).to_string())
        });
        if !is_symbol_word(&current) {
            self.say("No symbol to rename here");
            return;
        }
        self.close_completion(cx);
        self.close_hover(cx);
        self.close_code_actions(cx);
        let mut state = InputState::new(&current);
        state.select_all(cx.now());
        let input = cx.new_entity(state);
        let prompt = RenamePrompt { path, at, current, input, error: None };
        if let Some(old) = cx.update(&ext, |s, _| s.rename.replace(prompt)) {
            cx.remove(old.input);
        }
        cx.request_focus(rename_input_id());
    }

    /// Sends the name in the rename prompt to the server.
    pub(crate) fn submit_symbol_rename(&mut self, cx: &mut Cx) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        let Some((path, at, current, input)) = cx.read(&ext, |s| {
            let r = s.rename.as_ref()?;
            Some((r.path.clone(), r.at, r.current.clone(), r.input))
        }) else {
            return;
        };
        let name = cx.read(&input, |i| i.text.trim().to_owned());
        let error = if name.is_empty() {
            Some("A new name is required".to_owned())
        } else if name == current {
            Some("The new name is the same as the current one".to_owned())
        } else {
            None
        };
        if let Some(err) = error {
            cx.update(&ext, |s, _| {
                if let Some(r) = s.rename.as_mut() {
                    r.error = Some(err);
                }
            });
            cx.request_focus(rename_input_id());
            return;
        }
        let now = cx.now();
        let (asked, failure) = {
            let Some(live) = self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) else {
                return;
            };
            let editor = live.buffer(&path).map(|b| b.editor);
            match (live.lsp.as_mut(), editor) {
                (Some(lsp), Some(editor)) => cx.read(&editor, |e| {
                    let version = e.doc.model().version();
                    (lsp.ask_rename(&path, e.doc.model(), at, &name).map(|rx| (version, rx)), None)
                }),
                (None, _) => (None, Some("No language server for this file")),
                (Some(_), None) => (None, Some("The language server is not ready for rename")),
            }
        };
        if let Some(old) = cx.update(&ext, |s, _| s.rename.take()) {
            cx.remove(old.input);
        }
        match asked {
            Some((version, rx)) => {
                let p = Pending::new(Kind::Rename { at, new_name: name }, &path, version, rx, now);
                cx.update(&ext, |s, _| s.pending.push(p));
                cx.request_frame_at(now + 0.03);
                self.focus_buffer(cx, &path);
            }
            None => {
                self.focus_buffer(cx, &path);
                if let Some(msg) = failure {
                    self.say(msg);
                }
            }
        }
    }

    pub(crate) fn close_rename_prompt(&mut self, cx: &mut Cx) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        if let Some(old) = cx.update(&ext, |s, _| s.rename.take()) {
            cx.remove(old.input);
        }
        if let Some(path) = self.active_buffer_id(cx) {
            self.focus_buffer(cx, &path);
        }
    }

    pub(crate) fn finish_rename(
        &mut self,
        cx: &mut Cx,
        path: &str,
        version: u64,
        _at: usize,
        new_name: &str,
        value: &JsonValue,
    ) {
        let (stale, edit) = {
            let Some(live) = self.live() else { return };
            let (Some(buffer), Some(lsp)) = (live.buffer(path), live.lsp.as_ref()) else { return };
            cx.read(&buffer.editor, |e| {
                (e.doc.model().version() != version, lsp.workspace_edit_of(path, e.doc.model(), value))
            })
        };
        if stale || self.active_buffer_id(cx).as_deref() != Some(path) {
            return;
        }
        if edit.local.is_empty() && edit.other.is_empty() {
            self.say("The language server returned no edits");
            return;
        }
        let changed = self.apply_workspace_edit(cx, path, &edit);
        if changed == 0 {
            self.say("The renamed files are not open");
            return;
        }
        self.focus_buffer(cx, path);
        self.say(format!("Renamed to {new_name}"));
    }

    /// Formats the active document with the server (Shift+Alt+F).
    pub(crate) fn format_document(&mut self, cx: &mut Cx) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let now = cx.now();
        let tab_size = self.settings.tab_size;
        let Some(live) = self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) else { return };
        let (ext, Some(buffer)) = (live.ext, live.buffers.iter().find(|b| b.id == path)) else { return };
        let editor = buffer.editor;
        let asked = match live.lsp.as_mut() {
            Some(lsp) => cx.read(&editor, |e| {
                let version = e.doc.model().version();
                lsp.ask_formatting(&path, e.doc.model(), tab_size).map(|rx| (version, rx))
            }),
            None => {
                self.say("No language server for this file");
                return;
            }
        };
        match asked {
            Some((version, rx)) => {
                let p = Pending::new(Kind::Formatting, &path, version, rx, now);
                cx.update(&ext, |s, _| s.pending.push(p));
                cx.request_frame_at(now + 0.03);
            }
            None => self.say("The language server is not ready for formatting"),
        }
    }

    pub(crate) fn finish_formatting(&mut self, cx: &mut Cx, path: &str, version: u64, value: &JsonValue) {
        let (stale, edits) = {
            let Some(live) = self.live() else { return };
            let (Some(buffer), Some(lsp)) = (live.buffer(path), live.lsp.as_ref()) else { return };
            cx.read(&buffer.editor, |e| (e.doc.model().version() != version, lsp.text_edits_of(e.doc.model(), value)))
        };
        if stale || self.active_buffer_id(cx).as_deref() != Some(path) {
            return;
        }
        if edits.is_empty() {
            self.say("Already formatted");
            return;
        }
        if let Some(buffer) = self.live().and_then(|l| l.buffer(path)) {
            let caret = cx.update(&buffer.editor, |e, _| apply_lsp_edits(&mut e.doc, &edits));
            cx.update(&buffer.editor, |e, _| e.view.reveal(e.doc.rope(), caret));
        }
        self.focus_buffer(cx, path);
        self.say("Formatted the document");
    }

    /// Builds the modal dialog of the rename prompt.
    pub(crate) fn rename_dialog_popup(&self, cx: &mut Cx) -> Option<Element> {
        let live = self.live()?;
        let (current, input_entity, error) = cx.read(&live.ext, |s| {
            let r = s.rename.as_ref()?;
            Some((r.current.clone(), r.input, r.error.clone()))
        })?;
        let t = cx.theme.clone();
        let q = self.queue;
        let width = modal_width(cx, DIALOG_WIDTH);
        let hooks = InputHooks {
            on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::Ext(ExtMsg::SubmitRename)))),
            on_escape: Some(Rc::new(move |cx| send(cx, q, Msg::Ext(ExtMsg::CancelRename)))),
            ..InputHooks::default()
        };
        let mut body = div()
            .col()
            .gap(10.0)
            .p(16.0)
            .child(text(current, t.small_mono(), t.text_muted).wrapped())
            .child(input(cx, rename_input_id(), "New name", "New name", &input_entity, hooks));
        if let Some(err) = error {
            body = body.child(text(err, t.ui_text(), t.note).wrapped());
        }
        let submit = move |cx: &mut Cx| send(cx, q, Msg::Ext(ExtMsg::SubmitRename));
        let cancel = move |cx: &mut Cx| send(cx, q, Msg::Ext(ExtMsg::CancelRename));
        let buttons = vec![
            button(cx, rename_confirm_id(), "Rename", ButtonKind::Primary, submit),
            button(cx, rename_cancel_id(), "Cancel", ButtonKind::Ghost, cancel),
        ];
        let content =
            div().col().w(width).child(body).child(div().h(1.0).bg(t.line).no_shrink()).child(
                div().row().items_center().justify_end().gap(8.0).px(16.0).py(10.0).bg(t.raised).children(buttons),
            );
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::Ext(ExtMsg::CancelRename)));
        Some(dialog(cx, rename_dialog_id(), "Rename symbol", dismiss, content))
    }
}

/// The diagnostic under the caret with the smallest range that contains it, else the caret.
fn code_action_range(
    cx: &Cx,
    ext: Entity<super::EditorExt>,
    editor: &Entity<taco_ui::RustacoEditor>,
    path: &str,
    at: usize,
) -> Range<usize> {
    let found = cx.read(&ext, |s| {
        let marks = s.marks.get(path)?;
        let ids: Vec<rustaco_core::DecorationId> = marks.iter().map(|m| m.id).collect();
        cx.read(editor, |e| {
            let model = e.doc.model();
            ids.iter()
                .filter_map(|id| model.decorations.get(*id))
                .map(|d| d.range.clone())
                .filter(|r| r.start <= at && at < r.end)
                .min_by_key(|r| r.end - r.start)
        })
    });
    found.unwrap_or(at..at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustaco_lsp::Session;
    use serde_json::json;

    fn range(sl: usize, sc: usize, el: usize, ec: usize) -> JsonValue {
        json!({
            "start": { "line": sl, "character": sc },
            "end": { "line": el, "character": ec },
        })
    }

    #[test]
    fn signature_help_decodes_and_marks_the_active_parameter() {
        let session = Session::new();
        let help = session
            .signature_help(&json!({
                "signatures": [
                    {
                        "label": "fn add(x: u32)",
                        "parameters": [{ "label": "x: u32" }],
                        "documentation": "One argument."
                    },
                    {
                        "label": "fn add(x: u32, y: u32)",
                        "parameters": [{ "label": "x: u32" }, { "label": "y: u32" }],
                        "documentation": "Adds `y` to `x`."
                    }
                ],
                "activeSignature": 1,
                "activeParameter": 1
            }))
            .expect("signature help");
        assert_eq!(help.active_signature, 1);
        assert_eq!(help.active_parameter, 1);
        let blocks = signature_blocks(&help);
        assert_eq!(blocks[0], Block::Code("fn add(x: u32, y: u32)".to_owned()));
        assert_eq!(blocks[1], Block::ActiveParameter("Parameter: y: u32".to_owned()));
        assert!(blocks.iter().any(|b| matches!(b, Block::Text(t) if t.contains("Adds y to x"))));
    }

    #[test]
    fn formatting_edits_replace_the_document_text() {
        let session = Session::new();
        let model = rustaco_core::TextModel::new("fn main() {\nlet x=1;\n}\n");
        let edits = session.text_edits(
            &model,
            &json!([{
                "range": range(1, 0, 1, 8),
                "newText": "    let x = 1;"
            }]),
        );
        let mut doc = Document::new("fn main() {\nlet x=1;\n}\n");
        apply_lsp_edits(&mut doc, &edits);
        assert_eq!(doc.text(), "fn main() {\n    let x = 1;\n}\n");
    }

    #[test]
    fn rename_decodes_local_and_other_documents_and_applies_local_edits() {
        let session = Session::new();
        let model = rustaco_core::TextModel::new("fn foo() {}\n");
        let (doc, _) = session.open("file:///work/src/lib.rs", "rust", &model);
        let edit = session.workspace_edit(
            &doc,
            &model,
            &json!({
                "changes": {
                    "file:///work/src/lib.rs": [{
                        "range": range(0, 3, 0, 6),
                        "newText": "bar"
                    }],
                    "file:///work/src/main.rs": [{
                        "range": range(0, 3, 0, 6),
                        "newText": "bar"
                    }]
                }
            }),
        );
        assert_eq!(edit.local.len(), 1);
        assert_eq!(edit.local[0].range, 3..6);
        assert_eq!(edit.local[0].text, "bar");
        assert_eq!(edit.other.len(), 1);
        let mut doc = Document::new("fn foo() {}\n");
        apply_lsp_edits(&mut doc, &edit.local);
        assert_eq!(doc.text(), "fn bar() {}\n");

        let (uri, raw) = &edit.other[0];
        assert_eq!(uri, "file:///work/src/main.rs");
        let other_model = rustaco_core::TextModel::new("fn foo() {}\n");
        let other_range = session.char_range(&other_model, &raw[0]["range"]);
        assert_eq!(other_range, 3..6);
        let mut other = Document::new("fn foo() {}\n");
        apply_lsp_edits(&mut other, &[TextEdit::new(other_range, raw[0]["newText"].as_str().unwrap_or(""))]);
        assert_eq!(other.text(), "fn bar() {}\n");
    }

    #[test]
    fn code_actions_decode_edits_and_commands() {
        let session = Session::new();
        let model = rustaco_core::TextModel::new("fn main() { foo(); }\n");
        let (doc, _) = session.open("file:///work/src/lib.rs", "rust", &model);
        let actions = session.code_actions(
            &doc,
            &model,
            &json!([
                {
                    "title": "Import foo",
                    "kind": "quickfix",
                    "edit": {
                        "changes": {
                            "file:///work/src/lib.rs": [{
                                "range": range(0, 0, 0, 0),
                                "newText": "use foo;\n"
                            }]
                        }
                    }
                },
                {
                    "title": "Run the fix",
                    "command": { "title": "Run the fix", "command": "demo.fix", "arguments": [7] }
                }
            ]),
        );
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].title, "Import foo");
        let edit = actions[0].edit.as_ref().expect("edit");
        assert_eq!(edit.local.len(), 1);
        let mut doc = Document::new("fn main() { foo(); }\n");
        apply_lsp_edits(&mut doc, &edit.local);
        assert_eq!(doc.text(), "use foo;\nfn main() { foo(); }\n");
        assert!(actions[1].edit.is_none());
        let command = actions[1].command.as_ref().expect("command");
        assert_eq!(Session::execute_command_params(command)["command"], "demo.fix");
    }
}
