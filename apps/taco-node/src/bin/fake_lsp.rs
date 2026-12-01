//! A scripted language server for the tests of the node's language server service. It is not
//! part of the product: it speaks just enough of the protocol to show what the node does to
//! the paths and to the lifetime of a server.
//!
//! - `initialize` answers with its pid and the `rootUri` it was given.
//! - `textDocument/didOpen` and `didChange` publish one error diagnostic, whose message holds the
//!   first line of the file as the server reads it from disk (the snapshot) and the first line of
//!   the text the editor sent (the unsaved buffer), with a related location in another file.
//! - `taco/pid` answers with the pid; `shutdown` and `exit` end it.
//!
//! It appends one line per message received to `fake-lsp.log` beside its working directory, so a test
//! sees what the server saw.

use std::io::{BufRead, BufReader, Write};

use serde_json::{Value, json};

fn read_message(input: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let mut body = vec![0; length?];
    input.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn write_message(out: &mut impl Write, message: &Value) {
    let body = serde_json::to_vec(message).expect("json");
    let _ = write!(out, "Content-Length: {}\r\n\r\n", body.len());
    let _ = out.write_all(&body);
    let _ = out.flush();
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").to_owned()
}

/// The path a `file://` URI names on this system.
fn path_of(uri: &str) -> String {
    let rest = uri.strip_prefix("file://").unwrap_or(uri);
    let rest =
        if rest.len() > 2 && rest.as_bytes()[0] == b'/' && rest.as_bytes()[2] == b':' { &rest[1..] } else { rest };
    rest.replace("%20", " ")
}

fn main() {
    // The node starts the server in its worktree and a client may give no arguments, so the log
    // sits next to the worktree: `<worktree>/../fake-lsp.log`.
    let log_path = std::env::current_dir().ok().and_then(|d| d.parent().map(|p| p.join("fake-lsp.log")));
    let mut log = log_path.and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
    let mut note = |line: String| {
        if let Some(f) = log.as_mut() {
            let _ = writeln!(f, "{line}");
        }
    };
    let mut input = BufReader::new(std::io::stdin().lock());
    let mut out = std::io::stdout().lock();
    let pid = std::process::id();
    note(format!(
        "start pid={pid} cwd={}",
        std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default()
    ));
    while let Some(message) = read_message(&mut input) {
        let method = message["method"].as_str().unwrap_or("").to_owned();
        note(format!("recv {method} {}", serde_json::to_string(&message["params"]).unwrap_or_default()));
        match method.as_str() {
            "initialize" => {
                let result = json!({
                    "capabilities": { "textDocumentSync": 1 },
                    "serverInfo": { "name": "taco-fake-lsp", "version": pid.to_string() },
                    "root": message["params"]["rootUri"],
                    "processId": message["params"]["processId"],
                });
                write_message(&mut out, &json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }));
            }
            "taco/pid" => {
                write_message(&mut out, &json!({ "jsonrpc": "2.0", "id": message["id"], "result": pid }));
            }
            "textDocument/didOpen" | "textDocument/didChange" => {
                let doc = &message["params"]["textDocument"];
                let uri = doc["uri"].as_str().unwrap_or("").to_owned();
                let sent = message["params"]["textDocument"]["text"]
                    .as_str()
                    .or_else(|| message["params"]["contentChanges"][0]["text"].as_str())
                    .unwrap_or("");
                let disk = std::fs::read_to_string(path_of(&uri)).unwrap_or_else(|e| format!("unreadable: {e}"));
                let sibling = uri.rsplit_once('/').map(|(dir, _)| format!("{dir}/lib.rs")).unwrap_or_default();
                let published = json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {
                        "uri": uri,
                        "diagnostics": [{
                            "range": { "start": { "line": 0, "character": 3 }, "end": { "line": 0, "character": 7 } },
                            "severity": 1,
                            "message": format!("disk: {}; buffer: {}", first_line(&disk), first_line(sent)),
                            "relatedInformation": [{
                                "location": { "uri": sibling, "range": {
                                    "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } } },
                                "message": "defined here"
                            }]
                        }]
                    }
                });
                write_message(&mut out, &published);
            }
            "shutdown" => {
                write_message(&mut out, &json!({ "jsonrpc": "2.0", "id": message["id"], "result": null }));
            }
            "exit" => break,
            _ => {}
        }
    }
    note(format!("end pid={pid}"));
}
