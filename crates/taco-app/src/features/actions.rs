//! Signature help, code actions, rename and formatting: the features the server offers from
//! `textDocument/signatureHelp`, `textDocument/codeAction`, `textDocument/rename` and
//! `textDocument/formatting`.
//!
//! Signature help reuses the hover card and follows the caret through the call.
//! Code actions open a list at the caret; the chosen one applies its edit and runs its command,
//! whose edits come back as `workspace/applyEdit`.
//! Rename asks for the new name in a dialog. Formatting edits the whole document.
//!
//! Every edit of the server goes through [`App::apply_workspace_edit`] or the same checks: a
//! request remembers the versions of the open buffers, and an answer for a text that changed
//! since then, for a read-only text or for a file outside the workspace is refused as a whole,
//! with the reason in the status bar. A file that is not open is opened in a tab and edited
//! there, so the change can be seen, undone and saved like any other.

use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

use rustaco_core::{Document, Edit, TextModel};
use rustaco_lsp::{JsonValue, SignatureHelp, TextEdit};
use taco_render::{Color, Rect};
use taco_ui::widgets::{ButtonKind, InputHooks, InputState, button, dialog, input};
use taco_ui::{Access, Cx, Element, Entity, Role, Side, div, text};

use super::completion::{ROWS, window_start};
use super::hover::{Block, HoverCard, parse_markdown, word_bounds};
use super::{
    ExtMsg, Kind, Pending, QuickFix, QuickFixList, REQUEST_TIMEOUT, RenamePrompt, RunningCommand, Versions,
    quick_fix_list_id, quick_fix_option_id, rename_cancel_id, rename_confirm_id, rename_dialog_id, rename_input_id,
};
use crate::app::{App, BufferKind, Msg, ids, send};
use crate::lsp::{Answer, LspHandle};
use crate::media::{FileContent, classify_file};
use crate::view::modal_width;

/// Width of the rename dialog, clamped to narrow phone viewports.
const DIALOG_WIDTH: f32 = 440.0;
/// Seconds after the answer of a command in which its edits are still taken: a server may send
/// them without waiting for each other.
const COMMAND_GRACE: f64 = 1.0;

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

/// The edits of a `WorkspaceEdit` per document, as the server sent them. `Err` says what in it
/// cannot be done here.
fn edits_by_uri(edit: &JsonValue) -> Result<Vec<(String, Vec<JsonValue>)>, String> {
    let list = |v: &JsonValue| v.as_array().cloned().unwrap_or_default();
    if let Some(changes) = edit["documentChanges"].as_array() {
        return changes
            .iter()
            .map(|c| match c["textDocument"]["uri"].as_str() {
                Some(uri) => Ok((uri.to_owned(), list(&c["edits"]))),
                None => Err("it creates, renames or deletes files, which is not supported".to_owned()),
            })
            .collect();
    }
    Ok(edit["changes"]
        .as_object()
        .map(|m| m.iter().map(|(uri, edits)| (uri.clone(), list(edits))).collect())
        .unwrap_or_default())
}

/// A word that can be renamed: non-empty and made of letters, digits or underscores.
fn is_symbol_word(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

impl App {
    /// The open buffers' versions, after bringing the server up to date with them: what an
    /// answer to a request sent now is about.
    fn sync_versions(&mut self, cx: &mut Cx) -> Versions {
        let Some(live) = self.live_mut() else { return Versions::new() };
        let mut versions = Versions::new();
        for b in &live.buffers {
            cx.read(&b.editor, |e| {
                if let Some(lsp) = live.lsp.as_mut() {
                    lsp.sync(&b.id, e.doc.model());
                }
                versions.insert(b.id.clone(), e.doc.model().version());
            });
        }
        versions
    }

    /// Sends a request about buffer `path` when the server offers `provider`. `ask` gets the
    /// caret; `Err` is the sentence for the status bar.
    fn ask_server(
        &mut self,
        cx: &mut Cx,
        path: &str,
        (provider, what): (&str, &str),
        ask: impl FnOnce(&mut LspHandle, &TextModel, usize) -> Option<Answer>,
        kind: impl FnOnce(usize) -> Kind,
    ) -> Result<(), String> {
        let now = cx.now();
        let live = self.live_mut().ok_or("No workspace is open")?;
        let ext = live.ext;
        let lsp = live.lsp.as_mut().ok_or("No language server for this file")?;
        if !lsp.is_ready() {
            return Err(format!("The language server is not ready for {what}"));
        }
        let buffer = live.buffers.iter().find(|b| b.id == path).filter(|b| lsp.serves(&b.id));
        let editor = buffer.ok_or("No language server for this file")?.editor;
        if !lsp.offers(provider) {
            return Err(format!("The language server does not offer {what}"));
        }
        let (caret, version, rx) = cx.read(&editor, |e| {
            let caret = e.doc.selections().primary().head;
            (caret, e.doc.model().version(), ask(lsp, e.doc.model(), caret))
        });
        let rx = rx.ok_or_else(|| format!("The language server is not ready for {what}"))?;
        let p = Pending::new(kind(caret), path, version, rx, now);
        cx.update(&ext, |s, _| s.pending.push(p));
        cx.request_frame_at(now + 0.03);
        Ok(())
    }

    /// Whether buffer `path` takes no edits, said in the status bar.
    fn refuse_read_only(&mut self, cx: &Cx, path: &str) -> bool {
        let read_only = self.live().and_then(|l| l.buffer(path)).is_some_and(|b| cx.read(&b.editor, |e| e.read_only));
        if read_only {
            self.say(format!("{path} is read-only"));
        }
        read_only
    }

    // ---- signature help ----

    /// Asks the server for the signature of the call at the caret. `manual` says a person asked
    /// (Ctrl+Shift+Space), so an empty answer is reported; otherwise an open card is followed.
    pub(crate) fn request_signature_help(&mut self, cx: &mut Cx, manual: bool) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let asked = self.ask_server(
            cx,
            &path,
            ("signatureHelpProvider", "signature help"),
            |lsp, model, caret| lsp.ask_signature_help(&path, model, caret),
            |at| Kind::SignatureHelp { at, manual },
        );
        match asked {
            Ok(()) => {
                if let Some(ext) = self.live().map(|l| l.ext) {
                    let at = self.caret_and_version(cx, &path);
                    cx.update(&ext, |s, _| s.signature_asked = at);
                }
            }
            Err(why) if manual => self.say(why),
            Err(_) => self.close_hover(cx),
        }
    }

    fn caret_and_version(&self, cx: &Cx, path: &str) -> Option<(usize, u64)> {
        let buffer = self.live()?.buffer(path)?;
        Some(cx.read(&buffer.editor, |e| (e.doc.selections().primary().head, e.doc.model().version())))
    }

    /// Asks again for an open signature card when the caret or the text moved on, one request at
    /// a time, so the marked parameter is the one being typed.
    pub(super) fn signature_upkeep(&mut self, cx: &mut Cx) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        let here = self.caret_and_version(cx, &path);
        let follow = cx.read(&ext, |s| {
            s.hover.as_ref().is_some_and(|h| h.signature && h.path == path)
                && s.signature_asked != here
                && !s.pending.iter().any(|p| matches!(p.kind, Kind::SignatureHelp { .. }))
        });
        if follow {
            self.request_signature_help(cx, false);
        }
    }

    pub(crate) fn finish_signature_help(
        &mut self,
        cx: &mut Cx,
        path: &str,
        version: u64,
        at: usize,
        manual: bool,
        value: &JsonValue,
    ) {
        let Some(live) = self.live() else { return };
        let ext = live.ext;
        let (Some(buffer), Some(lsp)) = (live.buffer(path), live.lsp.as_ref()) else { return };
        let (stale, help) =
            cx.read(&buffer.editor, |e| (e.doc.model().version() != version, lsp.signature_help_of(value)));
        if self.active_buffer_id(cx).as_deref() != Some(path) {
            return;
        }
        let open = cx.read(&ext, |s| s.hover.as_ref().is_some_and(|h| h.signature));
        if stale {
            // An open card is asked for again by `signature_upkeep`.
            if manual && !open {
                self.request_signature_help(cx, true);
            }
            return;
        }
        // The card was closed while its next answer was on the way.
        if !manual && !open {
            return;
        }
        let Some(help) = help.filter(|h| !h.signatures.is_empty()) else {
            if manual {
                self.say("No signature help here");
            }
            if open {
                self.close_hover(cx);
            }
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
        if manual {
            self.close_completion(cx);
        }
    }

    // ---- code actions ----

    /// Asks the server for the code actions at the diagnostic under the caret, or at the caret.
    pub(crate) fn request_code_actions(&mut self, cx: &mut Cx) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let Some(live) = self.live() else { return };
        let (ext, Some(buffer)) = (live.ext, live.buffer(&path)) else { return };
        let editor = buffer.editor;
        let caret = cx.read(&editor, |e| e.doc.selections().primary().head);
        let range = code_action_range(cx, ext, &editor, &path, caret);
        let versions = self.sync_versions(cx);
        let asked = self.ask_server(
            cx,
            &path,
            ("codeActionProvider", "code actions"),
            |lsp, model, _| lsp.ask_code_actions(&path, model, range),
            |_| Kind::CodeActions { versions },
        );
        if let Err(why) = asked {
            self.say(why);
        }
    }

    pub(crate) fn finish_code_actions(
        &mut self,
        cx: &mut Cx,
        path: &str,
        version: u64,
        versions: Versions,
        value: &JsonValue,
    ) {
        let Some(live) = self.live() else { return };
        let (Some(buffer), Some(lsp)) = (live.buffer(path), live.lsp.as_ref()) else { return };
        let ext = live.ext;
        let (stale, actions) = cx.read(&buffer.editor, |e| {
            (e.doc.model().version() != version, lsp.code_actions_of(path, e.doc.model(), value))
        });
        if self.active_buffer_id(cx).as_deref() != Some(path) {
            return;
        }
        if stale {
            self.say("No code actions: the text changed in the meantime");
            return;
        }
        if actions.is_empty() {
            self.say("No code actions here");
            return;
        }
        let raw = value.as_array().map(Vec::as_slice).unwrap_or(&[]);
        let actions = actions
            .into_iter()
            .zip(raw)
            .map(|(a, raw)| QuickFix {
                title: a.title,
                edit: raw.get("edit").filter(|e| !e.is_null()).cloned(),
                command: a.command,
            })
            .collect();
        cx.update(&ext, |s, _| {
            s.quick_fixes =
                Some(QuickFixList { path: path.to_owned(), version, versions, actions, selected: 0, focused: false });
        });
        self.close_completion(cx);
        self.close_hover(cx);
        self.focus_buffer(cx, path);
    }

    /// Closes the quick fix list when it is not about what is on screen any more: another tab,
    /// a changed text, or a text area that lost the focus.
    pub(super) fn quick_fix_upkeep(&mut self, cx: &mut Cx) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        let Some((path, version, was_focused)) =
            cx.read(&ext, |s| s.quick_fixes.as_ref().map(|l| (l.path.clone(), l.version, l.focused)))
        else {
            return;
        };
        let current = self.active_buffer_id(cx).as_deref() == Some(path.as_str())
            && self.caret_and_version(cx, &path).is_some_and(|(_, v)| v == version);
        let focused = self.active_editor_element(cx).is_some_and(|e| cx.is_focused(e));
        if !current || (was_focused && !focused) {
            self.close_code_actions(cx);
        } else if focused && !was_focused {
            cx.update(&ext, |s, _| {
                if let Some(l) = s.quick_fixes.as_mut() {
                    l.focused = true;
                }
            });
        }
    }

    /// The quick fix list as a floating card at the caret, if one is open.
    pub(crate) fn quick_fix_card(&self, cx: &mut Cx) -> Option<Element> {
        let live = self.live()?;
        let path = self.active_buffer_id(cx)?;
        let (titles, selected, n) = cx.read(&live.ext, |s| {
            let l = s.quick_fixes.as_ref()?;
            if l.path != path {
                return None;
            }
            // The rows around the selected one, as in the completion list.
            let n = l.actions.len();
            let rows = l.actions.iter().enumerate().skip(window_start(l.selected, n)).take(ROWS);
            Some((rows.map(|(k, a)| (k, a.title.clone())).collect::<Vec<_>>(), l.selected, n))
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
        let mut column = div().col().py(2.0).w(380.0);
        for (k, title) in titles {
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
        let Some(list) = cx.update(&ext, |s, _| s.quick_fixes.take()) else { return };
        let Some(action) = list.actions.get(i) else { return };
        self.close_completion(cx);
        self.focus_buffer(cx, &list.path);
        if let Some(edit) = &action.edit
            && let Err(why) = self.apply_workspace_edit(cx, edit, &list.versions)
        {
            self.say(format!("{} was not applied: {why}", action.title));
            return;
        }
        match &action.command {
            Some(command) => self.run_server_command(cx, &list.path, action, command),
            None if action.edit.is_some() => self.say(format!("Applied {}", action.title)),
            None => self.say(format!("{} came without an edit", action.title)),
        }
    }

    /// Runs a command of a code action on the server. Its edits come back through
    /// [`App::apply_server_edit`] before or shortly after its answer.
    fn run_server_command(&mut self, cx: &mut Cx, path: &str, action: &QuickFix, command: &JsonValue) {
        let versions = self.sync_versions(cx);
        let asked = self.ask_server(
            cx,
            path,
            ("executeCommandProvider", "commands"),
            |lsp, _, _| lsp.ask_execute_command(command),
            |_| Kind::ExecuteCommand,
        );
        if let Err(why) = asked {
            // The edit of the action, if it had one, is in the text by now.
            self.say(match action.edit {
                Some(_) => format!("Applied the edit of {}, but not its command: {why}", action.title),
                None => why,
            });
            return;
        }
        let until = cx.now() + REQUEST_TIMEOUT;
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        cx.update(&ext, |s, _| {
            s.command = Some(RunningCommand { title: action.title.clone(), versions, until, failed: false });
        });
    }

    pub(crate) fn finish_command(&mut self, cx: &mut Cx) {
        let until = cx.now() + COMMAND_GRACE;
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        let done = cx.update(&ext, |s, _| {
            let c = s.command.as_mut()?;
            c.until = until;
            (!c.failed).then(|| c.title.clone())
        });
        if let Some(title) = done {
            self.say(format!("Applied {title}"));
        }
    }

    /// Answers `workspace/applyEdit`: the edit of the command that runs is applied, one that
    /// nobody asked for is refused, and the server is told which.
    pub(crate) fn apply_server_edit(&mut self, cx: &mut Cx, id: JsonValue, params: &JsonValue) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        let now = cx.now();
        let running = cx.read(&ext, |s| {
            s.command.as_ref().filter(|c| now < c.until).map(|c| (c.title.clone(), c.versions.clone()))
        });
        let result = match &running {
            Some((_, versions)) => self.apply_workspace_edit(cx, &params["edit"], versions),
            None => Err("no command is running".to_owned()),
        };
        let answer = match &result {
            Ok(_) => serde_json::json!({ "applied": true }),
            Err(why) => serde_json::json!({ "applied": false, "failureReason": why }),
        };
        if let Some(lsp) = self.live().and_then(|l| l.lsp.as_ref()) {
            lsp.respond(id, answer);
        }
        match result {
            Ok(files) => {
                // The next edit of the same command is about the text as it is now.
                let fresh: Vec<_> =
                    files.into_iter().filter_map(|f| self.caret_and_version(cx, &f).map(|(_, v)| (f, v))).collect();
                cx.update(&ext, |s, _| {
                    if let Some(c) = s.command.as_mut() {
                        c.versions.extend(fresh);
                    }
                });
            }
            Err(why) => {
                if let Some((title, _)) = running {
                    cx.update(&ext, |s, _| {
                        if let Some(c) = s.command.as_mut() {
                            c.failed = true;
                        }
                    });
                    self.say(format!("{title} was not applied: {why}"));
                }
            }
        }
    }

    pub(crate) fn close_code_actions(&mut self, cx: &mut Cx) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        if cx.read(&ext, |s| s.quick_fixes.is_some()) {
            cx.update(&ext, |s, _| s.quick_fixes = None);
        }
    }

    // ---- edits of the server ----

    /// Applies a `WorkspaceEdit` that answers a request sent when the open buffers had
    /// `versions`: all of it, one undo step per file, or none of it with the reason. Returns
    /// the ids of the changed buffers; a file that was not open is opened in a tab.
    fn apply_workspace_edit(
        &mut self,
        cx: &mut Cx,
        edit: &JsonValue,
        versions: &Versions,
    ) -> Result<Vec<String>, String> {
        let mut files: Vec<(String, Vec<JsonValue>)> = Vec::new();
        for (uri, edits) in edits_by_uri(edit)? {
            if edits.is_empty() {
                continue;
            }
            let id = self.lsp_buffer_id(&uri).ok_or_else(|| format!("{uri} is outside the workspace"))?;
            match files.iter_mut().find(|(f, _)| *f == id) {
                Some((_, list)) => list.extend(edits),
                None => files.push((id, edits)),
            }
        }
        let mut unopened = Vec::new();
        for (id, _) in &files {
            if let Some(text) = self.check_editable(cx, id, versions)? {
                unopened.push((id.clone(), text));
            }
        }
        // Nothing below refuses: from here on the whole edit is applied.
        for (id, text) in &unopened {
            let label = id.rsplit('/').next().unwrap_or(id);
            let buffer = self.make_buffer(cx, id, label, BufferKind::File, text);
            if let Some(live) = self.live_mut() {
                live.buffers.push(buffer);
            }
            self.lsp_did_open(cx, id);
        }
        if !unopened.is_empty() {
            self.sync_panes(cx);
        }
        let active = self.active_buffer_id(cx);
        let live = self.live().ok_or("no workspace is open")?;
        let lsp = live.lsp.as_ref().ok_or("the language server is gone")?;
        for (id, raw) in &files {
            let Some(buffer) = live.buffer(id) else { continue };
            let edits: Vec<TextEdit> = cx.read(&buffer.editor, |e| lsp.text_edits_of(e.doc.model(), raw));
            cx.update(&buffer.editor, |e, _| {
                let caret = apply_lsp_edits(&mut e.doc, &edits);
                if active.as_ref() == Some(id) {
                    e.view.reveal(e.doc.rope(), caret);
                }
            });
        }
        Ok(files.into_iter().map(|(id, _)| id).collect())
    }

    /// Checks that the server's edits of file `id` are about the text there is now. Returns the
    /// text of a file that has to be opened first.
    fn check_editable(&self, cx: &Cx, id: &str, versions: &Versions) -> Result<Option<String>, String> {
        let live = self.live().ok_or("no workspace is open")?;
        let lsp = live.lsp.as_ref().ok_or("the language server is gone")?;
        if let Some(buffer) = live.buffer(id) {
            let (version, read_only) = cx.read(&buffer.editor, |e| (e.doc.model().version(), e.read_only));
            if read_only {
                return Err(format!("{id} is read-only"));
            }
            if versions.get(id) != Some(&version) {
                return Err(format!("{id} changed in the meantime"));
            }
            // The server read a file it was not given from the disk.
            if !lsp.serves(id) && buffer.is_dirty(cx) {
                return Err(format!("{id} has unsaved changes the language server does not know"));
            }
            return Ok(None);
        }
        if versions.contains_key(id) {
            return Err(format!("{id} was closed in the meantime"));
        }
        if self.session().is_some_and(|s| s.read_only()) {
            return Err(format!("{id} is read-only"));
        }
        let bytes = self.slots[self.active].ws.read(Path::new(id)).map_err(|e| format!("cannot open {id}: {e}"))?;
        match classify_file(id, &bytes) {
            FileContent::Text(text) => Ok(Some(text)),
            _ => Err(format!("{id} is not a text file")),
        }
    }

    /// Puts the focus on the text area if it shows `path`.
    fn focus_buffer(&mut self, cx: &mut Cx, path: &str) {
        if self.active_buffer_id(cx).as_deref() == Some(path) {
            let id = self.active_editor_element(cx).unwrap_or_else(|| ids::editor(path));
            cx.request_focus(id);
        }
    }

    // ---- rename ----

    /// F2 in the text: renames the symbol in a file the language server works on, the file
    /// otherwise, as everywhere else in the window.
    pub(crate) fn rename_here(&mut self, cx: &mut Cx) {
        let symbol = self.active_buffer_id(cx).is_some_and(|path| {
            let Some(live) = self.live() else { return false };
            let (Some(buffer), Some(lsp)) = (live.buffer(&path), live.lsp.as_ref()) else { return false };
            lsp.serves(&path) || (lsp.is_starting() && buffer.language == Some(lsp.language))
        });
        if symbol {
            self.open_rename_prompt(cx);
        } else {
            self.run_command(cx, "file.rename");
        }
    }

    /// Opens the rename prompt with the word under the caret filled in.
    pub(crate) fn open_rename_prompt(&mut self, cx: &mut Cx) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        if self.refuse_read_only(cx, &path) {
            return;
        }
        let Some(live) = self.live() else { return };
        let Some(buffer) = live.buffer(&path) else { return };
        let ext = live.ext;
        let editor = buffer.editor;
        let refusal = match &live.lsp {
            None => Some("No language server for this file"),
            Some(l) if !l.is_ready() => Some("The language server is not ready for rename"),
            Some(l) if !l.serves(&path) => Some("No language server for this file"),
            Some(l) if !l.offers("renameProvider") => Some("The language server does not offer rename"),
            Some(_) => None,
        };
        if let Some(why) = refusal {
            self.say(why);
            return;
        }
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
        self.close_rename_prompt(cx);
        // The text can change under the dialog: an agent writes, a file is loaded again.
        let same = self.live().and_then(|l| l.buffer(&path)).is_some_and(|b| {
            cx.read(&b.editor, |e| {
                let rope = e.doc.rope();
                at <= rope.len_chars() && rope.slice(word_bounds(rope, at)) == current
            })
        });
        if !same {
            self.say(format!("Not renamed: {path} changed in the meantime"));
            return;
        }
        let versions = self.sync_versions(cx);
        let new_name = name.clone();
        let asked = self.ask_server(
            cx,
            &path,
            ("renameProvider", "rename"),
            |lsp, model, _| lsp.ask_rename(&path, model, at, &name),
            |_| Kind::Rename { new_name, versions },
        );
        if let Err(why) = asked {
            self.say(why);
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

    pub(crate) fn finish_rename(&mut self, cx: &mut Cx, new_name: &str, versions: &Versions, value: &JsonValue) {
        match self.apply_workspace_edit(cx, value, versions) {
            Ok(files) if files.is_empty() => self.say("The language server returned no edits"),
            Ok(files) if files.len() == 1 => self.say(format!("Renamed to {new_name}")),
            Ok(files) => self.say(format!("Renamed to {new_name} in {} files", files.len())),
            Err(why) => self.say(format!("Not renamed: {why}")),
        }
    }

    // ---- formatting ----

    /// Formats the active document with the server (Shift+Alt+F).
    pub(crate) fn format_document(&mut self, cx: &mut Cx) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        if self.refuse_read_only(cx, &path) {
            return;
        }
        let tab_size = self.settings.tab_size;
        let asked = self.ask_server(
            cx,
            &path,
            ("documentFormattingProvider", "formatting"),
            |lsp, model, _| lsp.ask_formatting(&path, model, tab_size),
            |_| Kind::Formatting,
        );
        if let Err(why) = asked {
            self.say(why);
        }
    }

    pub(crate) fn finish_formatting(&mut self, cx: &mut Cx, path: &str, version: u64, value: &JsonValue) {
        let versions = HashMap::from([(path.to_owned(), version)]);
        if let Err(why) = self.check_editable(cx, path, &versions) {
            self.say(format!("Not formatted: {why}"));
            return;
        }
        let active = self.active_buffer_id(cx).as_deref() == Some(path);
        let Some(live) = self.live() else { return };
        let (Some(buffer), Some(lsp)) = (live.buffer(path), live.lsp.as_ref()) else { return };
        let raw = value.as_array().map(Vec::as_slice).unwrap_or(&[]);
        let edits = cx.read(&buffer.editor, |e| lsp.text_edits_of(e.doc.model(), raw));
        if edits.is_empty() {
            self.say("Already formatted");
            return;
        }
        cx.update(&buffer.editor, |e, _| {
            let caret = apply_lsp_edits(&mut e.doc, &edits);
            if active {
                e.view.reveal(e.doc.rope(), caret);
            }
        });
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
    fn a_workspace_edit_is_read_per_document_and_file_operations_are_refused() {
        let edit = |text: &str| json!({ "range": range(0, 0, 0, 0), "newText": text });
        let changes = json!({ "changes": { "file:///w/a.rs": [edit("x")], "file:///w/b.rs": [edit("y"), edit("z")] } });
        let mut read = edits_by_uri(&changes).unwrap();
        read.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            read.iter().map(|(u, e)| (u.as_str(), e.len())).collect::<Vec<_>>(),
            [("file:///w/a.rs", 1), ("file:///w/b.rs", 2)]
        );
        // With both forms present, `documentChanges` is the one to use.
        let both = json!({
            "changes": { "file:///w/a.rs": [edit("x")] },
            "documentChanges": [{ "textDocument": { "uri": "file:///w/c.rs", "version": 1 }, "edits": [edit("y")] }],
        });
        assert_eq!(edits_by_uri(&both).unwrap()[0].0, "file:///w/c.rs");
        let moves = json!({ "documentChanges": [{ "kind": "rename", "oldUri": "file:///w/a.rs", "newUri": "file:///w/b.rs" }] });
        assert!(edits_by_uri(&moves).is_err());
    }
}
