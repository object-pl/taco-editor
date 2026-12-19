//! Requests of the features (completion, hover, definitions) to the language server, without
//! waiting for the answer on the UI thread.
//!
//! A request is sent through the connection and the answer comes back on a channel that the
//! application polls every frame (`features`). The answer is decoded against the buffer's
//! current text with the client's session, so offsets are the editor's char offsets.
//!
//! This is a child of `lsp` to reach the handle's private state; the transport underneath is
//! the client's connection, whatever it is attached to (a child process or a node).

use std::ops::Range;
use std::path::Path;
use std::sync::mpsc::Receiver;

use rustaco_core::TextModel;
use rustaco_lsp::{
    CodeAction, CompletionItem, Diagnostic, Hover, JsonValue, Location, PositionEncoding, RpcError, Session,
    SignatureHelp, TextEdit, WorkspaceEdit,
};
use serde_json::json;

use super::{LspHandle, State, file_uri};

/// The channel an answer arrives on.
pub(crate) type Answer = Receiver<Result<JsonValue, RpcError>>;

impl LspHandle {
    /// Sends `method` about the char offset `at` of the open document `path`, after bringing
    /// the server up to date with `model`. `None` when the server is not ready or does not
    /// have the document.
    pub(crate) fn ask(
        &mut self,
        path: &str,
        model: &TextModel,
        at: usize,
        method: &str,
        extra: JsonValue,
    ) -> Option<Answer> {
        let State::Ready { client, .. } = &self.state else { return None };
        let doc = self.docs.get_mut(path)?;
        client.sync(doc, model).ok()?;
        let params = client.session().at_params(doc, model, at, extra);
        Some(client.connection().request_async(method, params))
    }

    /// `completion` with the context LSP wants for a typed trigger character or an invocation.
    pub(crate) fn ask_completion(
        &mut self,
        path: &str,
        model: &TextModel,
        at: usize,
        trigger: Option<char>,
    ) -> Option<Answer> {
        self.ask(path, model, at, "textDocument/completion", Session::completion_context(trigger))
    }

    /// Sends `method` about the whole open document `path`, after bringing the server up to
    /// date with `model`.
    pub(crate) fn ask_doc(&mut self, path: &str, model: &TextModel, method: &str, extra: JsonValue) -> Option<Answer> {
        let State::Ready { client, .. } = &self.state else { return None };
        let doc = self.docs.get_mut(path)?;
        client.sync(doc, model).ok()?;
        let params = client.session().doc_params(doc, extra);
        Some(client.connection().request_async(method, params))
    }

    pub(crate) fn ask_signature_help(&mut self, path: &str, model: &TextModel, at: usize) -> Option<Answer> {
        self.ask(path, model, at, "textDocument/signatureHelp", json!({}))
    }

    pub(crate) fn ask_rename(&mut self, path: &str, model: &TextModel, at: usize, new_name: &str) -> Option<Answer> {
        self.ask(path, model, at, "textDocument/rename", json!({ "newName": new_name }))
    }

    pub(crate) fn ask_formatting(&mut self, path: &str, model: &TextModel, tab_size: usize) -> Option<Answer> {
        let extra = json!({ "options": { "tabSize": tab_size, "insertSpaces": true } });
        self.ask_doc(path, model, "textDocument/formatting", extra)
    }

    pub(crate) fn ask_code_actions(&mut self, path: &str, model: &TextModel, range: Range<usize>) -> Option<Answer> {
        let State::Ready { client, .. } = &self.state else { return None };
        let doc = self.docs.get_mut(path)?;
        client.sync(doc, model).ok()?;
        let session = client.session();
        let extra = json!({
            "range": session.range(model, range),
            "context": { "diagnostics": [] },
        });
        let params = session.doc_params(doc, extra);
        Some(client.connection().request_async("textDocument/codeAction", params))
    }

    pub(crate) fn ask_execute_command(&mut self, command: &JsonValue) -> Option<Answer> {
        let State::Ready { client, .. } = &self.state else { return None };
        let params = Session::execute_command_params(command);
        Some(client.connection().request_async("workspace/executeCommand", params))
    }

    fn session(&self) -> Option<&Session> {
        match &self.state {
            State::Ready { client, .. } => Some(client.session()),
            _ => None,
        }
    }

    /// Whether the server offers `provider` (`"hoverProvider"`).
    pub(crate) fn offers(&self, provider: &str) -> bool {
        self.session().is_some_and(|s| s.supports(provider))
    }

    /// The characters after which the server wants completion asked for.
    pub(crate) fn trigger_characters(&self) -> Vec<char> {
        self.session()
            .map(|s| s.trigger_characters("completionProvider").iter().filter_map(|c| c.chars().next()).collect())
            .unwrap_or_default()
    }

    pub(crate) fn completion_items(&self, model: &TextModel, v: &JsonValue) -> Vec<CompletionItem> {
        self.session().map(|s| s.completion(model, v)).unwrap_or_default()
    }

    pub(crate) fn hover_of(&self, model: &TextModel, v: &JsonValue) -> Option<Hover> {
        self.session().and_then(|s| s.hover(model, v))
    }

    /// Locations as the client decodes them for the document `path`.
    pub(crate) fn locations_of(&self, path: &str, model: &TextModel, v: &JsonValue) -> Vec<Location> {
        match (self.session(), self.docs.get(path)) {
            (Some(s), Some(doc)) => s.locations(doc, model, v),
            _ => Vec::new(),
        }
    }

    pub(crate) fn diagnostics_of(&self, model: &TextModel, params: &JsonValue) -> Vec<Diagnostic> {
        self.session().map(|s| s.diagnostics(model, params)).unwrap_or_default()
    }

    pub(crate) fn signature_help_of(&self, v: &JsonValue) -> Option<SignatureHelp> {
        self.session().and_then(|s| s.signature_help(v))
    }

    pub(crate) fn text_edits_of(&self, model: &TextModel, v: &JsonValue) -> Vec<TextEdit> {
        self.session().map(|s| s.text_edits(model, v)).unwrap_or_default()
    }

    /// A `WorkspaceEdit` from a rename or a code action, with the edits for `path` in char
    /// offsets and the other documents as the server sent them.
    pub(crate) fn workspace_edit_of(&self, path: &str, model: &TextModel, v: &JsonValue) -> WorkspaceEdit {
        match (self.session(), self.docs.get(path)) {
            (Some(s), Some(doc)) => s.workspace_edit(doc, model, v),
            _ => WorkspaceEdit::default(),
        }
    }

    pub(crate) fn code_actions_of(&self, path: &str, model: &TextModel, v: &JsonValue) -> Vec<CodeAction> {
        match (self.session(), self.docs.get(path)) {
            (Some(s), Some(doc)) => s.code_actions(doc, model, v),
            _ => Vec::new(),
        }
    }

    /// A raw LSP range as char offsets of `model`.
    pub(crate) fn char_range_of(&self, model: &TextModel, range: &JsonValue) -> Option<Range<usize>> {
        self.session().map(|s| s.char_range(model, range))
    }

    pub(crate) fn encoding(&self) -> PositionEncoding {
        self.session().map(Session::encoding).unwrap_or_default()
    }

    /// The path of `uri` inside the workspace, with `/`, or `None` for a file elsewhere.
    pub(crate) fn relative_path(&self, uri: &str) -> Option<String> {
        relative_path(&self.root, uri)
    }
}

/// `file:///C:/work/a%20b/src/x.rs` as a path relative to `root`, comparing the way the system
/// does (drive letters and case on Windows, which servers write differently: `file:///c%3A/`).
pub(crate) fn relative_path(root: &Path, uri: &str) -> Option<String> {
    let root = fold(&spelled(&file_uri(root)));
    let tail = spelled(uri);
    let rest = fold(&tail).strip_prefix(&root)?.strip_prefix('/')?.len();
    tail.get(tail.len().checked_sub(rest)?..).map(str::to_owned)
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A URI as a path with `/`, decoded; `/C:/x` and `C:/x` become the same string.
fn spelled(uri: &str) -> String {
    let rest = uri.strip_prefix("file://").unwrap_or(uri);
    let mut s = decode(rest).replace('\\', "/");
    if s.len() > 2 && s.starts_with('/') && s.as_bytes()[2] == b':' {
        s.remove(0);
    }
    s
}

/// Case folded where the file system is.
fn fold(s: &str) -> String {
    if cfg!(windows) { s.to_lowercase() } else { s.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uri_inside_the_root_becomes_a_relative_path() {
        let root = Path::new("/work/demo project");
        assert_eq!(relative_path(root, "file:///work/demo%20project/src/lib.rs").as_deref(), Some("src/lib.rs"));
        assert_eq!(relative_path(root, "file:///work/other/src/lib.rs"), None);
        assert_eq!(relative_path(root, "file:///work/demo%20project"), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_drive_spellings_match() {
        let root = Path::new("C:/Work/Demo");
        assert_eq!(relative_path(root, "file:///c%3A/Work/Demo/src/Lib.rs").as_deref(), Some("src/Lib.rs"));
        assert_eq!(relative_path(root, "file:///C:/work/demo/a.rs").as_deref(), Some("a.rs"));
    }
}
