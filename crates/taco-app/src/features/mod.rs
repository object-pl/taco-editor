//! What the language server gives the text area, and the diff view: completion, hover,
//! definitions and references, diagnostics underlined in the text, signature help, rename,
//! code actions and formatting.
//!
//! The state is one entity per workspace (`Live::ext`), so the hooks of the text area (which run
//! with the context and no `&mut App`) can read and change it; what needs the application (an
//! accepted completion edits a buffer, a definition opens a file) goes through
//! `Msg::Ext(ExtMsg)`. Requests to the server never block a frame: the answer comes back on a
//! channel that `App::features_upkeep` polls (`lsp::requests`).
//!
//! The pointer, the keys and the touch gestures of the text area reach this module through
//! [`EditorHooks`]; the popups are floating cards (`Element::floating`) that leave the focus
//! in the text area, so the soft keyboard and the IME are not disturbed.

mod actions;
mod completion;
mod diff;
pub(crate) mod hover;
mod navigate;

use std::collections::HashMap;
use std::rc::Rc;

use rustaco_core::DecorationId;
use rustaco_lsp::JsonValue;
use taco_ui::widgets::{EditorHooks, InputState};
use taco_ui::{Cx, DiagnosticSeverity, Element, Entity, Id, Keystroke, PointerPhase};

use crate::app::{App, Msg, Queue, send};
use crate::lsp::Answer;

pub(crate) use completion::Completion;
pub use diff::HunkOp;
pub(crate) use diff::spans_of;
pub(crate) use hover::HoverCard;
pub(crate) use navigate::{Jump, RefList};

/// Seconds the pointer rests on the text before a hover is asked for.
const HOVER_DELAY: f64 = 0.5;
/// Seconds a request may take before the answer is dropped.
const REQUEST_TIMEOUT: f64 = 10.0;
/// Seconds between the two keys of a chord (Ctrl+K, Ctrl+I).
const CHORD_WINDOW: f64 = 2.0;

/// What a feature asks of the application.
#[derive(Clone, Debug, PartialEq)]
pub enum ExtMsg {
    /// Ask for completion at the caret (Ctrl+Space, or a command).
    Complete,
    /// Insert the completion with this index in the visible list, or the selected one.
    AcceptCompletion(Option<usize>),
    CloseCompletion,
    /// Hover at a char offset, or at the caret.
    Hover(Option<usize>),
    CloseHover,
    /// Go to the definition of the symbol at a char offset, or at the caret.
    Definition(Option<usize>),
    /// List the references of the symbol at the caret.
    References,
    /// Back to where the last jump started.
    Back,
    /// Open the entry of the references list.
    OpenReference(usize),
    /// Move to the next or previous problem.
    Problem(bool),
    /// Compare the active buffer with its file.
    CompareSaved,
    /// List the files git reports as changed.
    ShowChanges,
    /// Open the diff of the file with this index in the changes list.
    OpenChange(usize),
    /// An action of a hunk of the diff in tab `tab`.
    HunkAction {
        tab: String,
        op: HunkOp,
        hunk: usize,
    },
    /// Show the signature of the call at the caret (Ctrl+Shift+Space).
    SignatureHelp,
    /// Ask for the code actions at the caret or the diagnostic under it (Ctrl+.).
    CodeActions,
    /// Apply the quick fix at this index in the visible list.
    ApplyCodeAction(usize),
    /// Close the quick fix list.
    CloseCodeActions,
    /// Ask for the new name of the symbol at the caret.
    Rename,
    /// F2 in the text: the symbol where a language server works on the file, else the file.
    RenameHere,
    /// Confirm the rename prompt with the name in its field.
    SubmitRename,
    /// Close the rename prompt.
    CancelRename,
    /// Format the active document (Shift+Alt+F).
    FormatDocument,
}

/// The state of the features of the active workspace.
#[derive(Default)]
pub(crate) struct EditorExt {
    pub completion: Option<Completion>,
    pub hover: Option<HoverCard>,
    /// Where the pointer rests over the text, and since when.
    pub probe: Option<Probe>,
    /// When the pointer left the text area; the hover card closes shortly after unless the
    /// pointer went onto the card.
    pub leave_at: Option<f64>,
    pub over_card: bool,
    pub pending: Vec<Pending>,
    pub back: Vec<Jump>,
    pub refs: Option<RefList>,
    /// A Ctrl+K was pressed at this time.
    pub chord: Option<f64>,
    /// What the typing detector saw last.
    pub watch: Option<Watch>,
    /// The diagnostics underlined in each buffer, with their messages.
    pub marks: HashMap<String, Vec<Mark>>,
    /// The caret and the version of the buffer when diagnostics were last announced.
    pub diag_watch: Option<Watch>,
    /// The diagnostic under the caret that was announced last: path, start, message.
    pub announced: Option<(String, usize, String)>,
    /// The next pointer release belongs to a Ctrl+click that was handled on press.
    pub swallow_up: bool,
    /// The diff tabs.
    pub diffs: Vec<diff::DiffTab>,
    /// The list of changed files shown in the bottom panel.
    pub changes: Option<diff::ChangeList>,
    /// The quick fix list at the caret.
    pub quick_fixes: Option<QuickFixList>,
    /// The rename prompt of the active buffer.
    pub rename: Option<RenamePrompt>,
    /// The caret and the version of the text signature help was asked for last.
    pub signature_asked: Option<(usize, u64)>,
    /// The command of a code action that runs on the server.
    pub command: Option<RunningCommand>,
}

/// The versions of the open buffers when a request went out, by buffer id.
pub(crate) type Versions = HashMap<String, u64>;

/// A code action as the server offered it, with its `WorkspaceEdit` and its `Command`.
pub(crate) struct QuickFix {
    pub title: String,
    pub edit: Option<JsonValue>,
    pub command: Option<JsonValue>,
}

pub(crate) struct RunningCommand {
    pub title: String,
    /// What the edits of the command are about.
    pub versions: Versions,
    /// Until when its edits are taken.
    pub until: f64,
    /// An edit of it was refused.
    pub failed: bool,
}

pub(crate) struct QuickFixList {
    pub path: String,
    /// The version of the text the actions are for.
    pub version: u64,
    pub versions: Versions,
    pub actions: Vec<QuickFix>,
    pub selected: usize,
    /// The text area had the focus since the list opened; losing it closes the list.
    pub focused: bool,
}

pub(crate) struct RenamePrompt {
    pub path: String,
    /// The char offset whose symbol is renamed.
    pub at: usize,
    /// The word under the caret when the prompt opened.
    pub current: String,
    pub input: Entity<InputState>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Probe {
    /// Position inside the text area.
    pub x: f32,
    pub y: f32,
    pub at: f64,
    pub asked: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Watch {
    pub path: String,
    pub version: u64,
    pub caret: usize,
}

/// A diagnostic as it is underlined.
#[derive(Clone, Debug)]
pub(crate) struct Mark {
    pub id: DecorationId,
    pub severity: DiagnosticSeverity,
    pub message: String,
}

/// A request in flight.
pub(crate) struct Pending {
    pub kind: Kind,
    pub path: String,
    /// The buffer's version when the request was made.
    pub version: u64,
    pub rx: Answer,
    pub deadline: f64,
}

pub(crate) enum Kind {
    Completion { start: usize, caret: usize, manual: bool },
    Hover { at: usize, manual: bool },
    Definition { from: usize },
    References,
    SignatureHelp { at: usize, manual: bool },
    CodeActions { versions: Versions },
    Rename { new_name: String, versions: Versions },
    Formatting,
    ExecuteCommand,
}

impl Pending {
    pub fn new(kind: Kind, path: &str, version: u64, rx: Answer, now: f64) -> Pending {
        Pending { kind, path: path.to_owned(), version, rx, deadline: now + REQUEST_TIMEOUT }
    }
}

pub(crate) fn completion_list_id() -> Id {
    Id::new("completion-list")
}

pub fn completion_option_id(i: usize) -> Id {
    completion_list_id().with(i)
}

pub(crate) fn hover_id() -> Id {
    Id::new("hover-card")
}

pub(crate) fn references_id() -> Id {
    Id::new("references")
}

pub(crate) fn quick_fix_list_id() -> Id {
    Id::new("quick-fix-list")
}

pub fn quick_fix_option_id(i: usize) -> Id {
    quick_fix_list_id().with(i)
}

pub(crate) fn rename_dialog_id() -> Id {
    Id::new("rename-dialog")
}

pub(crate) fn rename_input_id() -> Id {
    Id::new("rename-input")
}

pub(crate) fn rename_confirm_id() -> Id {
    Id::new("rename-confirm")
}

pub(crate) fn rename_cancel_id() -> Id {
    Id::new("rename-cancel")
}

impl App {
    /// The hooks that connect the text area of buffer `path` to the features.
    pub(crate) fn editor_hooks(&self, cx: &Cx, path: &str) -> EditorHooks {
        let Some(live) = self.live() else { return EditorHooks::default() };
        let (ext, q) = (live.ext, self.queue);
        let editor = live.buffer(path).map(|b| b.editor);
        let selected = cx.read(&ext, |s| match (&s.completion, &s.quick_fixes) {
            (Some(c), _) => Some(completion_option_id(c.selected_option())),
            (None, Some(l)) if l.path == path => Some(quick_fix_option_id(l.selected)),
            _ => None,
        });
        let of = path.to_owned();
        let key = {
            let hook: Rc<dyn Fn(&mut Cx, &Keystroke) -> bool> =
                Rc::new(move |cx, key| before_key(cx, ext, q, &of, key));
            hook
        };
        let pointer = editor.map(|editor| {
            let hook: Rc<dyn Fn(&mut Cx, &taco_ui::Pointer) -> bool> =
                Rc::new(move |cx, p| before_pointer(cx, ext, q, editor, p));
            hook
        });
        let hover: Rc<dyn Fn(&mut Cx, &taco_ui::Pointer)> = Rc::new(move |cx, p| {
            let now = cx.now();
            let same = cx.read(&ext, |s| s.probe.is_some_and(|o| o.x == p.local_x && o.y == p.local_y));
            if !same {
                cx.update(&ext, |s, _| {
                    s.probe = Some(Probe { x: p.local_x, y: p.local_y, at: now, asked: false });
                    s.leave_at = None;
                });
                cx.request_frame_at(now + HOVER_DELAY);
            }
        });
        let leave: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| {
            let now = cx.now();
            cx.update(&ext, |s, _| {
                s.probe = None;
                s.leave_at = Some(now);
            });
            cx.request_frame_at(now + 0.5);
        });
        let long_press: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::Ext(ExtMsg::Hover(None))));
        EditorHooks {
            before_key: Some(key),
            before_pointer: pointer,
            on_hover: Some(hover),
            on_hover_leave: Some(leave),
            on_long_press: Some(long_press),
            active_descendant: selected,
            mirror: None,
        }
    }

    /// The floating cards over the text area: completion list, hover card and quick fixes.
    pub(crate) fn editor_cards(&self, cx: &mut Cx) -> Vec<Element> {
        let mut cards = Vec::new();
        if let Some(c) = self.completion_card(cx) {
            cards.push(c);
        }
        if let Some(c) = self.hover_card(cx) {
            cards.push(c);
        }
        if let Some(c) = self.quick_fix_card(cx) {
            cards.push(c);
        }
        cards
    }

    pub(crate) fn handle_ext(&mut self, cx: &mut Cx, msg: ExtMsg) {
        match msg {
            ExtMsg::Complete => self.request_completion(cx, None, true),
            ExtMsg::AcceptCompletion(pick) => self.accept_completion(cx, pick),
            ExtMsg::CloseCompletion => self.close_completion(cx),
            ExtMsg::Hover(at) => self.request_hover(cx, at, true),
            ExtMsg::CloseHover => self.close_hover(cx),
            ExtMsg::Definition(at) => self.request_definition(cx, at),
            ExtMsg::References => self.request_references(cx),
            ExtMsg::Back => self.go_back(cx),
            ExtMsg::OpenReference(i) => self.open_reference(cx, i),
            ExtMsg::Problem(forward) => self.step_problem(cx, forward),
            ExtMsg::CompareSaved => self.compare_with_saved(cx),
            ExtMsg::ShowChanges => self.show_changes(cx),
            ExtMsg::OpenChange(i) => self.open_change(cx, i),
            ExtMsg::HunkAction { tab, op, hunk } => self.hunk_action(cx, &tab, op, hunk),
            ExtMsg::SignatureHelp => self.request_signature_help(cx, true),
            ExtMsg::CodeActions => self.request_code_actions(cx),
            ExtMsg::ApplyCodeAction(i) => self.apply_code_action(cx, i),
            ExtMsg::CloseCodeActions => self.close_code_actions(cx),
            ExtMsg::Rename => self.open_rename_prompt(cx),
            ExtMsg::RenameHere => self.rename_here(cx),
            ExtMsg::SubmitRename => self.submit_symbol_rename(cx),
            ExtMsg::CancelRename => self.close_rename_prompt(cx),
            ExtMsg::FormatDocument => self.format_document(cx),
        }
    }

    /// The commands of the features. Returns false for an id that is not one of them.
    pub(crate) fn run_feature_command(&mut self, cx: &mut Cx, id: &str) -> bool {
        let msg = match id {
            "editor.complete" => ExtMsg::Complete,
            "editor.hover" => ExtMsg::Hover(None),
            "editor.definition" => ExtMsg::Definition(None),
            "editor.references" => ExtMsg::References,
            "editor.back" => ExtMsg::Back,
            "problem.next" => ExtMsg::Problem(true),
            "problem.previous" => ExtMsg::Problem(false),
            "diff.saved" => ExtMsg::CompareSaved,
            "git.changes" => ExtMsg::ShowChanges,
            "editor.signature_help" => ExtMsg::SignatureHelp,
            "editor.quick_fix" => ExtMsg::CodeActions,
            "lsp.rename" => ExtMsg::Rename,
            "editor.format" => ExtMsg::FormatDocument,
            _ => return false,
        };
        self.handle_ext(cx, msg);
        true
    }

    /// Per-frame upkeep of the features: diagnostics onto the text, answers of requests,
    /// completion that follows the typing, hover after a rest of the pointer.
    pub(crate) fn features_upkeep(&mut self, cx: &mut Cx) {
        self.apply_fresh_diagnostics(cx);
        self.poll_features(cx);
        self.watch_typing(cx);
        self.signature_upkeep(cx);
        self.quick_fix_upkeep(cx);
        self.announce_diagnostic(cx);
        self.hover_upkeep(cx);
        self.diff_upkeep(cx);
    }

    /// Puts the diagnostics the server published on the buffers they belong to.
    fn apply_fresh_diagnostics(&mut self, cx: &mut Cx) {
        let Some(live) = self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) else { return };
        let Some(lsp) = live.lsp.as_mut() else { return };
        if lsp.fresh.is_empty() {
            return;
        }
        let fresh: Vec<(String, JsonValue)> = std::mem::take(&mut lsp.fresh);
        let ext = live.ext;
        for (path, params) in fresh {
            let Some(buffer) = live.buffers.iter().find(|b| b.id == path) else { continue };
            let diagnostics = cx.read(&buffer.editor, |e| lsp.diagnostics_of(e.doc.model(), &params));
            let items: Vec<_> = diagnostics
                .iter()
                .map(|d| {
                    let severity = match d.severity {
                        rustaco_lsp::Severity::Error => DiagnosticSeverity::Error,
                        rustaco_lsp::Severity::Warning => DiagnosticSeverity::Warning,
                        _ => DiagnosticSeverity::Hint,
                    };
                    (d.range.clone(), severity)
                })
                .collect();
            let ids = cx.update(&buffer.editor, |e, _| e.set_diagnostics(&items));
            let messages: Vec<_> =
                diagnostics.iter().zip(&items).map(|(d, (_, severity))| (*severity, d.message.clone())).collect();
            cx.update(&buffer.editor, |e, _| e.set_diagnostic_messages(&ids, &messages));
            let marks = ids
                .into_iter()
                .zip(diagnostics.iter().zip(&items))
                .map(|(id, (d, (_, severity)))| Mark { id, severity: *severity, message: d.message.clone() })
                .collect();
            cx.update(&ext, |s, _| {
                s.marks.insert(path, marks);
            });
        }
    }

    /// The marks at a char of a buffer: severity and message.
    pub(crate) fn marks_at(&self, cx: &Cx, path: &str, at: usize) -> Vec<(DiagnosticSeverity, String)> {
        let Some(live) = self.live() else { return Vec::new() };
        let Some(buffer) = live.buffer(path) else { return Vec::new() };
        cx.read(&live.ext, |s| {
            let Some(marks) = s.marks.get(path) else { return Vec::new() };
            cx.read(&buffer.editor, |e| {
                marks
                    .iter()
                    .filter(|m| {
                        e.doc.model().decorations.get(m.id).is_some_and(|d| d.range.start <= at && at < d.range.end)
                    })
                    .map(|m| (m.severity, m.message.clone()))
                    .collect()
            })
        })
    }

    /// Polls the requests in flight and acts on the answers that arrived.
    fn poll_features(&mut self, cx: &mut Cx) {
        let Some(ext) = self.live().map(|l| l.ext) else { return };
        if cx.read(&ext, |s| s.pending.is_empty()) {
            return;
        }
        let now = cx.now();
        let list = cx.update(&ext, |s, _| std::mem::take(&mut s.pending));
        let mut keep = Vec::new();
        let mut done = Vec::new();
        for p in list {
            match p.rx.try_recv() {
                Ok(answer) => done.push((p, answer)),
                Err(std::sync::mpsc::TryRecvError::Empty) if now < p.deadline => keep.push(p),
                Err(std::sync::mpsc::TryRecvError::Empty) => self.say("The language server did not answer in time"),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
            }
        }
        if !keep.is_empty() {
            cx.update(&ext, |s, _| s.pending.extend(keep));
            cx.request_frame_at(now + 0.03);
        }
        for (p, answer) in done {
            match answer {
                Ok(value) => match p.kind {
                    Kind::Completion { start, caret, manual } => {
                        self.finish_completion(cx, &p.path, p.version, start, caret, manual, &value)
                    }
                    Kind::Hover { at, manual } => self.finish_hover(cx, &p.path, p.version, at, manual, &value),
                    Kind::Definition { from } => self.finish_definition(cx, &p.path, from, &value),
                    Kind::References => self.finish_references(cx, &p.path, &value),
                    Kind::SignatureHelp { at, manual } => {
                        self.finish_signature_help(cx, &p.path, p.version, at, manual, &value)
                    }
                    Kind::CodeActions { versions } => {
                        self.finish_code_actions(cx, &p.path, p.version, versions, &value)
                    }
                    Kind::Rename { new_name, versions } => self.finish_rename(cx, &new_name, &versions, &value),
                    Kind::Formatting => self.finish_formatting(cx, &p.path, p.version, &value),
                    Kind::ExecuteCommand => self.finish_command(cx),
                },
                Err(e) => self.say(format!("The language server: {e}")),
            }
        }
    }

    /// Says the diagnostic under the caret when the caret arrives on one by moving, so a screen
    /// reader reads it after the line (the status bar's messages are a polite live region).
    /// Typing says nothing, and a message the status already shows is not said twice.
    fn announce_diagnostic(&mut self, cx: &mut Cx) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let Some(live) = self.live() else { return };
        let (ext, Some(buffer)) = (live.ext, live.buffer(&path)) else { return };
        if !self.active_editor_element(cx).is_some_and(|e| cx.is_focused(e)) {
            return;
        }
        let (version, caret, found) = cx.read(&buffer.editor, |e| {
            (e.doc.model().version(), e.doc.selections().primary().head, e.accessibility().diagnostic)
        });
        let seen = cx.read(&ext, |s| s.diag_watch.clone());
        let moved = seen.as_ref().is_some_and(|w| w.path == path && w.version == version && w.caret != caret);
        cx.update(&ext, |s, _| s.diag_watch = Some(Watch { path: path.clone(), version, caret }));
        let key = found.as_ref().map(|d| (path.clone(), d.range.start, d.message.clone()));
        if cx.read(&ext, |s| s.announced == key) {
            return;
        }
        cx.update(&ext, |s, _| s.announced = key);
        let Some(d) = found.filter(|_| moved) else { return };
        let shown = self.active_slot().and_then(|s| s.status.last()).is_some_and(|m| m.contains(&d.message));
        if !shown {
            self.say(format!("{}: {}", d.severity.label(), d.message.trim_end_matches('.')));
        }
    }

    /// Watches the active buffer for typing: a trigger character or a word start opens
    /// completion, more typing filters the list, a caret that leaves the word closes it.
    fn watch_typing(&mut self, cx: &mut Cx) {
        let Some(path) = self.active_buffer_id(cx) else { return };
        let Some(live) = self.live() else { return };
        let (ext, Some(buffer)) = (live.ext, live.buffer(&path)) else { return };
        let (version, caret) =
            cx.read(&buffer.editor, |e| (e.doc.model().version(), e.doc.selections().primary().head));
        let focused = self.active_editor_element(cx).is_some_and(|e| cx.is_focused(e));
        let seen = cx.read(&ext, |s| s.watch.clone());
        let unchanged = seen.as_ref().is_some_and(|w| w.path == path && w.version == version && w.caret == caret);
        if unchanged {
            if !focused && cx.read(&ext, |s| s.completion.is_some()) {
                self.close_completion(cx);
            }
            return;
        }
        let typed = match &seen {
            Some(w) if w.path == path && w.version != version => cx.read(&buffer.editor, |e| {
                let mut events = e.doc.model().events_since(w.version).ok()?;
                let first = events.next()?;
                let single = events.next().is_none();
                // One char, or a whole word as a soft keyboard commits it.
                let n = first.text.chars().count();
                let word = n == 1 || (n <= 32 && first.text.chars().all(completion::is_word));
                (single && first.old_end == first.start && first.new_end == caret && word)
                    .then(|| first.text.chars().last())
                    .flatten()
            }),
            _ => None,
        };
        let moved_buffer = seen.as_ref().is_none_or(|w| w.path != path);
        cx.update(&ext, |s, _| s.watch = Some(Watch { path: path.clone(), version, caret }));
        if moved_buffer {
            self.close_completion(cx);
            return;
        }
        self.completion_follows(cx, &path, typed, focused);
    }
}

/// Keys the text area offers the features first: the completion list takes the arrows,
/// Enter, Tab and Escape; Ctrl+K Ctrl+I shows the hover.
fn before_key(cx: &mut Cx, ext: Entity<EditorExt>, q: Entity<Queue>, path: &str, key: &Keystroke) -> bool {
    let now = cx.now();
    let plain = !key.mods.ctrl && !key.mods.alt && !key.mods.meta;
    if let Some(at) = cx.read(&ext, |s| s.chord) {
        cx.update(&ext, |s, _| s.chord = None);
        if now - at < CHORD_WINDOW && key.mods.ctrl && !key.mods.shift && key.key == "i" {
            send(cx, q, Msg::Ext(ExtMsg::Hover(None)));
            return true;
        }
        if now - at < CHORD_WINDOW && key.mods.ctrl && !key.mods.shift && !key.mods.alt && key.key == "o" {
            send(cx, q, Msg::Command("folder.open"));
            return true;
        }
    }
    if key.mods.ctrl && !key.mods.shift && !key.mods.alt && key.key == "k" {
        cx.update(&ext, |s, _| s.chord = Some(now));
        return true;
    }
    // The quick fix list of this text takes the arrows, Enter and Escape while it is open.
    let list = cx.read(&ext, |s| {
        s.quick_fixes.as_ref().filter(|l| l.path == path).map(|l| (l.selected, l.actions.len().saturating_sub(1)))
    });
    if let Some((selected, last)) = list {
        let select = |cx: &mut Cx, i: usize| {
            cx.update(&ext, |s, _| {
                if let Some(l) = s.quick_fixes.as_mut() {
                    l.selected = i.min(last);
                }
            });
        };
        match key.key.as_str() {
            "escape" => send(cx, q, Msg::Ext(ExtMsg::CloseCodeActions)),
            "arrowdown" if plain && !key.mods.shift => select(cx, selected + 1),
            "arrowup" if plain && !key.mods.shift => select(cx, selected.saturating_sub(1)),
            "pagedown" if plain => select(cx, selected + completion::ROWS),
            "pageup" if plain => select(cx, selected.saturating_sub(completion::ROWS)),
            "enter" if plain && !key.mods.shift => {
                send(cx, q, Msg::Ext(ExtMsg::ApplyCodeAction(selected)));
            }
            _ => {
                send(cx, q, Msg::Ext(ExtMsg::CloseCodeActions));
                return false;
            }
        }
        return true;
    }
    // A signature card closes on Escape, after a completion list over it; typing the call keeps it open.
    let completing = cx.read(&ext, |s| s.completion.is_some());
    match cx.read(&ext, |s| s.hover.as_ref().map(|h| h.signature)) {
        Some(true) if key.key == "escape" && !completing => {
            send(cx, q, Msg::Ext(ExtMsg::CloseHover));
            return true;
        }
        Some(true) => {}
        Some(false) => send(cx, q, Msg::Ext(ExtMsg::CloseHover)),
        None => {}
    }
    let Some(count) = cx.read(&ext, |s| s.completion.as_ref().map(|c| c.filtered.len())) else { return false };
    let step = |cx: &mut Cx, by: isize| {
        cx.update(&ext, |s, _| {
            if let Some(c) = s.completion.as_mut() {
                c.selected = (c.selected as isize + by).clamp(0, count.saturating_sub(1) as isize) as usize;
            }
        });
    };
    match key.key.as_str() {
        "arrowdown" if plain && !key.mods.shift => step(cx, 1),
        "arrowup" if plain && !key.mods.shift => step(cx, -1),
        "pagedown" if plain => step(cx, completion::ROWS as isize),
        "pageup" if plain => step(cx, -(completion::ROWS as isize)),
        "enter" | "tab" if plain && !key.mods.shift => send(cx, q, Msg::Ext(ExtMsg::AcceptCompletion(None))),
        "escape" => send(cx, q, Msg::Ext(ExtMsg::CloseCompletion)),
        _ => return false,
    }
    true
}

/// Mouse events on the text: Ctrl+click goes to the definition; any press closes the cards.
fn before_pointer(
    cx: &mut Cx,
    ext: Entity<EditorExt>,
    q: Entity<Queue>,
    editor: Entity<taco_ui::RustacoEditor>,
    p: &taco_ui::Pointer,
) -> bool {
    match p.phase {
        PointerPhase::Up if cx.read(&ext, |s| s.swallow_up) => {
            cx.update(&ext, |s, _| s.swallow_up = false);
            true
        }
        PointerPhase::Down if p.button == taco_ui::Button::Primary && p.mods.ctrl && !p.touch => {
            let at = cx.read(&editor, |e| e.char_at(p.local_x, p.local_y));
            if at.is_none() {
                return false;
            }
            cx.update(&ext, |s, _| s.swallow_up = true);
            send(cx, q, Msg::Ext(ExtMsg::Definition(at)));
            true
        }
        PointerPhase::Down => {
            if cx.read(&ext, |s| s.completion.is_some()) {
                send(cx, q, Msg::Ext(ExtMsg::CloseCompletion));
            }
            if cx.read(&ext, |s| s.hover.is_some()) {
                send(cx, q, Msg::Ext(ExtMsg::CloseHover));
            }
            if cx.read(&ext, |s| s.quick_fixes.is_some()) {
                send(cx, q, Msg::Ext(ExtMsg::CloseCodeActions));
            }
            false
        }
        _ => false,
    }
}

/// Gives the entities of the features back when a workspace is deactivated.
pub(crate) fn release(cx: &mut Cx, ext: Entity<EditorExt>) {
    let mut state = cx.update(&ext, |s, _| std::mem::take(s));
    if let Some(r) = state.refs.take() {
        cx.remove(r.list);
    }
    if let Some(r) = state.rename.take() {
        cx.remove(r.input);
    }
    state.quick_fixes = None;
    diff::release_all(cx, &mut state);
    cx.remove(ext);
}
