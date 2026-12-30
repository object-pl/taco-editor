//! A scripted language server for tests and device runs.
//!
//! It answers from the words of the document, so a scenario can predict every answer with fake
//! data only. The demo project is a crate with `src/main.rs` and `src/util/mod.rs`; the server
//! knows one function there, `answer`.
//!
//! | Request | Answer |
//! |---------|--------|
//! | completion | after a `.`: `len`, `push`, `iter`; otherwise `println!` and `format!` (snippets), `print!`, `String::new`, `answer` (with an additional edit that adds a `use` line) and `main` |
//! | hover | markdown for `answer` and `main`, nothing for other words |
//! | definition | `fn NAME` in the same document, else `answer` in `src/util/mod.rs` |
//! | references | every occurrence of the word in the document, and for `answer` also its definition in `src/util/mod.rs` |
//! | diagnostics | a warning on every `TODO` word, an error on every `FIXME` word |
//! | rename | every occurrence of the word in the document, and for `answer` also its definition in `src/util/mod.rs` |
//! | formatting | the blanks at the end of every line are removed |
//! | code actions | on `TODO`: replace it with `DONE`, or remove it; on `FIXME`: ten numbered replacements, `fixed_1` to `fixed_10` |
//! | signature help | inside the brackets of a call: `NAME(left: u32, right: u32)`, with the second parameter active after a comma |
//!
//! [`serve_stdio`] is the program (`taco-fake-lsp`), [`in_process`] a client on a thread of this
//! process, for hosts that cannot start a program (the tablet).

use std::io;
use std::ops::Range;

use rustaco_core::TextModel;
use rustaco_lsp::{
    CodeAction, CompletionItem, Connection, Context, Diagnostic, Features, Hover, LanguageService, Location, LspClient,
    Severity, SignatureHelp, TextEdit, WorkspaceEdit, serve,
};

/// The path of the library file the server knows a function in.
const UTIL: &str = "src/util/mod.rs";

#[derive(Default)]
pub struct FakeService;

/// Words are runs of letters, digits and `_`, with their char ranges.
fn words(text: &str) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.chars().chain(std::iter::once(' ')).enumerate() {
        match (c.is_alphanumeric() || c == '_', start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push((s..i, text.chars().skip(s).take(i - s).collect()));
                start = None;
            }
            _ => {}
        }
    }
    out
}

fn word_at(model: &TextModel, at: usize) -> Option<(Range<usize>, String)> {
    words(&model.text()).into_iter().find(|(r, _)| r.start <= at && at <= r.end)
}

/// The URI of a project file next to the document `uri` (which is `<root>/src/...`).
fn sibling(uri: &str, path: &str) -> Option<String> {
    let at = uri.rfind("/src/")?;
    Some(format!("{}/{}", &uri[..at], path))
}

fn item(label: &str, kind: u64, detail: &str) -> CompletionItem {
    let mut i = CompletionItem::new(label);
    i.kind = Some(kind);
    i.detail = Some(detail.to_owned());
    i
}

fn snippet(label: &str, body: &str, detail: &str) -> CompletionItem {
    let mut i = item(label, 15, detail);
    i.insert_text = body.to_owned();
    i.is_snippet = true;
    i
}

impl LanguageService for FakeService {
    fn features(&self) -> Features {
        let mut f = Features::new("taco-fake-lsp");
        f.completion = Some(vec!['.', ':']);
        f.hover = true;
        f.definition = true;
        f.references = true;
        f.diagnostics = true;
        f.rename = true;
        f.formatting = true;
        f.code_actions = true;
        f.signature_help = Some(vec!['(', ',']);
        f
    }

    fn diagnostics(&mut self, cx: &Context) -> Vec<Diagnostic> {
        words(&cx.model.text())
            .into_iter()
            .filter_map(|(range, w)| match w.as_str() {
                "TODO" => Some(Diagnostic::new(range, Severity::Warning, "unfinished work: TODO")),
                "FIXME" => Some(Diagnostic::new(range, Severity::Error, "FIXME must be fixed before release")),
                _ => None,
            })
            .collect()
    }

    fn completion(&mut self, cx: &Context, at: usize, trigger: Option<char>) -> Vec<CompletionItem> {
        let rope = cx.model.rope();
        // A word being typed starts at the first char after a non-word char.
        let mut start = at;
        while start > 0 && (rope.char(start - 1).is_alphanumeric() || rope.char(start - 1) == '_') {
            start -= 1;
        }
        let after_dot = trigger == Some('.') || (start > 0 && rope.char(start - 1) == '.');
        if after_dot {
            return vec![
                item("len", 2, "fn len(&self) -> usize"),
                item("push", 2, "fn push(&mut self, value: u8)"),
                item("iter", 2, "fn iter(&self) -> Iter"),
            ];
        }
        let mut answer = item("answer", 3, "fn answer() -> u32");
        if !cx.model.text().contains("use crate::util::answer;") {
            answer.additional_edits = vec![TextEdit::new(0..0, "use crate::util::answer;\n")];
        }
        let mut items = vec![
            snippet("println!", "println!(\"${1:text}\")$0", "macro"),
            item("print!", 3, "macro"),
            snippet("format!", "format!(\"$1\")$0", "macro"),
            item("String::new", 3, "fn new() -> String"),
            answer,
            item("main", 3, "fn main()"),
        ];
        // The order of the list is the order here until the typed word says otherwise.
        for (i, it) in items.iter_mut().enumerate() {
            it.sort_text = Some(format!("{i:02}"));
        }
        items
    }

    fn hover(&mut self, cx: &Context, at: usize) -> Option<Hover> {
        let (range, w) = word_at(cx.model, at)?;
        let text = match w.as_str() {
            "answer" => {
                "```rust\nfn answer() -> u32\n```\n\n---\n\nReturns the **demo** answer, see [the docs](https://example.com/docs) and `main`."
            }
            "main" => "```rust\nfn main()\n```\n\nThe entry point of the demo.",
            _ => return None,
        };
        let mut hover = Hover::new(vec![text.to_owned()]);
        hover.range = Some(range);
        Some(hover)
    }

    fn definition(&mut self, cx: &Context, at: usize) -> Vec<Location> {
        let Some((_, w)) = word_at(cx.model, at) else { return Vec::new() };
        let list = words(&cx.model.text());
        if let Some(p) = list.windows(2).find(|p| p[0].1 == "fn" && p[1].1 == w) {
            return vec![Location::local(cx.uri, p[1].0.clone())];
        }
        if w == "answer"
            && let Some(uri) = sibling(cx.uri, UTIL)
        {
            // `pub fn answer`: line 0, characters 7 to 13.
            let range = serde_json_range(0, 7, 13);
            return vec![Location::remote(uri, range)];
        }
        Vec::new()
    }

    fn references(&mut self, cx: &Context, at: usize) -> Vec<Location> {
        let Some((_, w)) = word_at(cx.model, at) else { return Vec::new() };
        let mut out: Vec<Location> = words(&cx.model.text())
            .into_iter()
            .filter(|(_, x)| *x == w)
            .map(|(r, _)| Location::local(cx.uri, r))
            .collect();
        if w == "answer"
            && !cx.uri.ends_with(UTIL)
            && let Some(uri) = sibling(cx.uri, UTIL)
        {
            out.push(Location::remote(uri, serde_json_range(0, 7, 13)));
        }
        out
    }

    fn rename(&mut self, cx: &Context, at: usize, new_name: &str) -> Option<WorkspaceEdit> {
        let (_, w) = word_at(cx.model, at)?;
        let here = words(&cx.model.text()).into_iter().filter(|(_, x)| *x == w);
        let mut edit = WorkspaceEdit::local(here.map(|(r, _)| TextEdit::new(r, new_name)).collect());
        if w == "answer"
            && !cx.uri.ends_with(UTIL)
            && let Some(uri) = sibling(cx.uri, UTIL)
        {
            let there = serde_json::json!({ "range": serde_json_range(0, 7, 13), "newText": new_name });
            edit.other.push((uri, vec![there]));
        }
        Some(edit)
    }

    fn formatting(&mut self, cx: &Context, _tab_size: usize, _insert_spaces: bool) -> Vec<TextEdit> {
        let mut out = Vec::new();
        let mut start = 0;
        for line in cx.model.text().split('\n') {
            let (all, kept) = (line.chars().count(), line.trim_end_matches([' ', '\t']).chars().count());
            if kept < all {
                out.push(TextEdit::new(start + kept..start + all, ""));
            }
            start += all + 1;
        }
        out
    }

    fn code_actions(&mut self, cx: &Context, range: Range<usize>) -> Vec<CodeAction> {
        let Some((at, w)) = word_at(cx.model, range.start) else { return Vec::new() };
        let replace = |title: String, text: &str| {
            let mut action = CodeAction::new(title);
            action.edit = Some(WorkspaceEdit::local(vec![TextEdit::new(at.clone(), text)]));
            action
        };
        match w.as_str() {
            "TODO" => {
                vec![replace("Replace TODO with DONE".to_owned(), "DONE"), replace("Remove the TODO".to_owned(), "")]
            }
            "FIXME" => (1..=10).map(|n| replace(format!("Fix number {n}"), &format!("fixed_{n}"))).collect(),
            _ => Vec::new(),
        }
    }

    fn signature_help(&mut self, cx: &Context, at: usize) -> Option<SignatureHelp> {
        let before: Vec<char> = cx.model.text().chars().take(at).collect();
        let (mut depth, mut commas, mut open) = (0, 0, None);
        for (i, c) in before.iter().enumerate().rev() {
            match c {
                '\n' => break,
                ')' => depth += 1,
                '(' if depth == 0 => {
                    open = Some(i);
                    break;
                }
                '(' => depth -= 1,
                ',' if depth == 0 => commas += 1,
                _ => {}
            }
        }
        let (_, name) = word_at(cx.model, open?)?;
        let params = vec!["left: u32".to_owned(), "right: u32".to_owned()];
        let mut help = SignatureHelp::new(vec![(format!("{name}(left: u32, right: u32)"), None, params)]);
        help.active_parameter = commas.min(1);
        Some(help)
    }
}

/// An LSP range on one line, as the JSON the protocol carries.
fn serde_json_range(line: u64, from: u64, to: u64) -> rustaco_lsp::JsonValue {
    serde_json::json!({ "start": { "line": line, "character": from }, "end": { "line": line, "character": to } })
}

/// The program: serves on stdin and stdout until the client exits.
pub fn serve_stdio() -> io::Result<()> {
    rustaco_lsp::serve_stdio(FakeService)
}

/// A client with the handshake not done yet, connected to a server on a thread of this process.
/// Call `initialize` on it, or hand it to the application, which does.
pub fn in_process() -> io::Result<LspClient> {
    let (client_in, to_client) = io::pipe()?;
    let (server_in, client_out) = io::pipe()?;
    std::thread::Builder::new().name("taco-fake-lsp".into()).spawn(move || {
        let _ = serve(FakeService, server_in, to_client);
    })?;
    Ok(LspClient::new(Connection::new(client_in, client_out)))
}

#[cfg(test)]
mod tests {
    use rustaco_core::Document;
    use rustaco_lsp::ServerMessage;
    use std::time::Duration;

    use super::*;

    const TEXT: &str = "mod util;\n\npub fn run() -> u32 {\n    util::answer() // TODO\n}\n";

    fn ready() -> LspClient {
        let mut client = in_process().unwrap();
        client.initialize(Some("file:///demo")).unwrap();
        client
    }

    #[test]
    fn it_answers_the_scripted_requests() {
        let client = ready();
        assert!(client.supports("hoverProvider") && client.supports("definitionProvider"));
        let doc = Document::new(TEXT);
        let mut open = client.open("file:///demo/src/lib.rs", "rust", doc.model()).unwrap();
        let at = TEXT.find("answer").unwrap() + 2;

        let hover = client.hover(&mut open, doc.model(), at).unwrap().unwrap();
        assert!(hover.contents[0].contains("fn answer() -> u32"));
        assert_eq!(hover.range, Some(at - 2..at + 4));
        assert!(client.hover(&mut open, doc.model(), 1).unwrap().is_none());

        let def = client.definition(&mut open, doc.model(), at).unwrap();
        assert_eq!(def[0].uri, "file:///demo/src/util/mod.rs");
        assert_eq!(def[0].lsp_range["start"]["character"], 7);

        let refs = client.references(&mut open, doc.model(), at).unwrap();
        assert_eq!(refs.len(), 2);

        let items = client.completion(&mut open, doc.model(), at, None).unwrap();
        let answer = items.iter().find(|i| i.label == "answer").unwrap();
        assert_eq!(answer.additional_edits.len(), 1);
        let dot = client.completion(&mut open, doc.model(), at, Some('.')).unwrap();
        assert_eq!(dot.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["len", "push", "iter"]);

        // The warning on TODO arrives as a notification.
        let published = loop {
            match client.connection().messages().recv_timeout(Duration::from_secs(5)).unwrap() {
                ServerMessage::Notification { method, params } if method == "textDocument/publishDiagnostics" => {
                    break params;
                }
                _ => {}
            }
        };
        assert_eq!(published["diagnostics"][0]["severity"], 2);
    }
}
