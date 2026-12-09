//! Per-session loopback HTTP MCP server for agent presentation tools (`docs/agent-present.md`).
//!
//! Serves `http://127.0.0.1:PORT/mcp/<token>` using the Streamable HTTP transport's plain
//! `application/json` responses, matching the pattern of `crates/taco-agent-claude/src/mcp.rs`.
//! Every agent session has its own 128-bit random token in the URL path; requests with an unknown
//! token receive `404 Not Found`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Value, json};

use crate::present::PresentHub;

/// Name under which the server is advertised in ACP `session/new` `mcpServers`.
pub const SERVER_NAME: &str = "taco-present";
/// Environment variable carrying the session's presentation MCP URL for agents that read env.
pub const ENV_VAR: &str = "TACO_PRESENT_MCP_URL";

/// Maximum HTTP request body accepted by the presentation MCP server (diff previews may pass
/// inline `old_text` / `new_text`).
const MAX_BODY: usize = 2 * 1024 * 1024;

pub struct PresentMcpServer {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PresentMcpServer {
    pub fn start(hub: Arc<PresentHub>) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let thread = thread::Builder::new().name("taco-present-mcp".into()).spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                        let hub = hub.clone();
                        thread::spawn(move || {
                            let _ = serve(stream, &hub);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(15));
                    }
                    Err(_) => break,
                }
            }
        })?;
        Ok(Self { port, stop, thread: Some(thread) })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn url(&self, token: &str) -> String {
        format!("http://127.0.0.1:{}/mcp/{token}", self.port)
    }
}

impl Drop for PresentMcpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// JSON Schema definitions for the seven presentation MCP tools.
pub fn tool_definitions() -> Value {
    let range_schema = json!({
        "type": "object",
        "properties": {
            "start_line": {"type": "integer", "minimum": 1, "description": "1-based inclusive start line"},
            "end_line": {"type": "integer", "minimum": 1, "description": "1-based inclusive end line"},
            "start_column": {"type": "integer", "minimum": 1, "description": "Optional 1-based start column"},
            "end_column": {"type": "integer", "minimum": 1, "description": "Optional 1-based end column"}
        },
        "required": ["start_line", "end_line"]
    });
    json!([
        {
            "name": "taco_ui_state",
            "description": "Inspect what the user currently sees in Taco: open editor tabs, active file, visible line range, cursor/selection, visible panels, and valid named UI elements.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "required": []
            }
        },
        {
            "name": "taco_open_file",
            "description": "Open a file from the agent's repository/worktree in the active editor and reveal a 1-based line and column, moving the cursor there. Display only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path relative to the repository/worktree"},
                    "line": {"type": "integer", "minimum": 1, "description": "1-based line number (default 1)"},
                    "column": {"type": "integer", "minimum": 1, "description": "1-based column number (default 1)"}
                },
                "required": ["path"]
            }
        },
        {
            "name": "taco_highlight",
            "description": "Highlight text ranges in an editor file using anchored decorations that move with edits. Display only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path relative to the repository/worktree"},
                    "ranges": {
                        "type": "array",
                        "minItems": 1,
                        "items": range_schema
                    },
                    "style": {"type": "string", "enum": ["underline", "background", "box"], "description": "Visual style"},
                    "tone": {"type": "string", "enum": ["note", "cue", "warning"], "description": "Theme tone"},
                    "label": {"type": "string", "description": "Optional short accessible label"}
                },
                "required": ["path", "ranges", "style", "tone"]
            }
        },
        {
            "name": "taco_mark",
            "description": "Draw a labeled rectangle above panels around either a text range in a file or a named UI element (panel, tab, tree item, or button). Never accepts pixel coordinates. Display only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "description": "Either {type:'range', path, start_line, end_line, start_column?, end_column?}, {type:'element', kind?:'panel'|'tab'|'tree_item'|'button', name}, or a shorthand string like 'panel:Explorer' or 'button:Review changes'."
                    },
                    "tone": {"type": "string", "enum": ["note", "cue", "warning"], "description": "Theme tone (default cue)"},
                    "label": {"type": "string", "description": "Optional short label shown on the mark and read by screen readers"}
                },
                "required": ["target"]
            }
        },
        {
            "name": "taco_show_diff",
            "description": "Open Taco's read-only diff view for a file of the agent's branch (compared against base, HEAD, or explicit old_text/new_text). Display only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path relative to the repository/worktree"},
                    "base": {"type": "string", "description": "Optional git base ref such as 'HEAD' or a branch name"},
                    "old_text": {"type": "string", "description": "Optional explicit old side text"},
                    "new_text": {"type": "string", "description": "Optional explicit new side text"}
                },
                "required": ["path"]
            }
        },
        {
            "name": "taco_propose_url",
            "description": "Propose an http:// or https:// web page or video (such as documentation, a live preview, or a YouTube video) for the user to inspect in Taco's Web panel. The user's device setting (ask, auto, or never) decides whether it opens automatically, waits for a click, or offers an external browser link. Display only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "An http:// or https:// URL to propose"},
                    "title": {"type": "string", "description": "Optional short title for the proposal card"},
                    "reason": {"type": "string", "description": "Optional short explanation of why this page is relevant"}
                },
                "required": ["url"]
            }
        },
        {
            "name": "taco_clear",
            "description": "Remove one highlight/mark/diff by id, or remove all presentation items created by this agent when id is omitted.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Optional id returned by taco_highlight, taco_mark, or taco_show_diff"}
                },
                "required": []
            }
        }
    ])
}

struct Request {
    method: String,
    path: String,
    body: Vec<u8>,
}

fn read_request(stream: &TcpStream) -> std::io::Result<Option<Request>> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let (Some(method), Some(path)) = (parts.next(), parts.next()) else { return Ok(None) };
    let (method, path) = (method.to_owned(), path.to_owned());
    let mut length = 0usize;
    let mut chunked = false;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let header = line.trim();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse().unwrap_or(0),
                "transfer-encoding" => chunked = value.to_ascii_lowercase().contains("chunked"),
                _ => {}
            }
        }
    }
    let body = if chunked {
        read_chunked(&mut reader)?
    } else {
        if length > MAX_BODY {
            return Ok(None);
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        body
    };
    Ok(Some(Request { method, path, body }))
}

fn read_chunked(reader: &mut impl BufRead) -> std::io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let mut size_line = String::new();
        reader.read_line(&mut size_line)?;
        let size = usize::from_str_radix(size_line.trim().split(';').next().unwrap_or("0"), 16).unwrap_or(0);
        if size == 0 {
            loop {
                let mut t = String::new();
                if reader.read_line(&mut t)? == 0 || t.trim().is_empty() {
                    break;
                }
            }
            return Ok(body);
        }
        if body.len() + size > MAX_BODY {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "body too large"));
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..])?;
        let mut crlf = [0; 2];
        reader.read_exact(&mut crlf)?;
    }
}

fn respond(stream: &mut TcpStream, status: &str, body: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

fn serve(mut stream: TcpStream, hub: &PresentHub) -> std::io::Result<()> {
    let Some(request) = read_request(&stream)? else { return Ok(()) };
    let Some(token) = request.path.strip_prefix("/mcp/").map(|t| t.split('?').next().unwrap_or("")) else {
        return respond(&mut stream, "404 Not Found", "{}");
    };
    if !hub.has_token(token) {
        return respond(&mut stream, "404 Not Found", r#"{"error":"unknown session token"}"#);
    }
    match request.method.as_str() {
        "POST" => {}
        "GET" => return respond(&mut stream, "405 Method Not Allowed", "{}"),
        _ => return respond(&mut stream, "200 OK", "{}"),
    }
    let Ok(message) = serde_json::from_slice::<Value>(&request.body) else {
        return respond(
            &mut stream,
            "400 Bad Request",
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}"#,
        );
    };
    match answer(&message, token, hub) {
        Some(reply) => respond(&mut stream, "200 OK", &reply.to_string()),
        None => write!(stream, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
    }
}

/// Handles one MCP JSON-RPC message; returns `None` for notifications.
pub fn answer(message: &Value, token: &str, hub: &PresentHub) -> Option<Value> {
    let id = message.get("id").filter(|v| !v.is_null())?.clone();
    let params = &message["params"];
    let result = match message.get("method").and_then(Value::as_str) {
        Some("initialize") => {
            hub.mark_mcp_connected(token);
            json!({
                "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION")},
            })
        }
        Some("ping") => json!({}),
        Some("tools/list") => {
            hub.mark_mcp_connected(token);
            json!({"tools": tool_definitions()})
        }
        Some("tools/call") => {
            hub.mark_mcp_connected(token);
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32602, "message": "missing tool name"}
                }));
            };
            let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match hub.call_tool(token, name, &arguments) {
                Ok(value) => json!({
                    "content": [{"type": "text", "text": value.to_string()}]
                }),
                Err(why) => json!({
                    "content": [{"type": "text", "text": why}],
                    "isError": true
                }),
            }
        }
        _ => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": "method not found"}
            }));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// Calls a tool on a loopback presentation MCP server (`http://127.0.0.1:PORT/mcp/TOKEN`).
/// Returns `Ok((text, is_error))`.
pub fn call_local_mcp(url: &str, tool: &str, arguments: &Value) -> std::io::Result<(String, bool)> {
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, m.to_owned());
    let rest = url.strip_prefix("http://127.0.0.1:").ok_or_else(|| bad("only http://127.0.0.1 is served"))?;
    let (port, path) = rest.split_once('/').ok_or_else(|| bad("no path"))?;
    let port: u16 = port.parse().map_err(|_| bad("bad port"))?;
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": tool, "arguments": arguments}
    })
    .to_string();
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    write!(
        stream,
        "POST /{path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    let (_, raw_body) = response.split_once("\r\n\r\n").ok_or_else(|| bad("no response body"))?;
    let parsed: Value = serde_json::from_str(raw_body.trim()).map_err(|e| bad(&format!("bad JSON: {e}")))?;
    if let Some(err) = parsed.get("error") {
        let msg = err.get("message").and_then(Value::as_str).unwrap_or("MCP error").to_owned();
        return Ok((msg, true));
    }
    let result = &parsed["result"];
    let is_error = result.get("isError").and_then(Value::as_bool).unwrap_or(false);
    let text = result["content"][0]["text"].as_str().unwrap_or("").to_owned();
    Ok((text, is_error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;

    use crate::present::{EditorViewInfo, ElementKind, NamedElement, PresentCommand, UiSnapshot};

    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "taco-present-mcp-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("src/lib.rs"), "pub fn answer() -> u32 {\n    42\n}\n").unwrap();
            Self(dir)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn post(port: u16, path: &str, body: &Value) -> (String, String) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let body = body.to_string();
        write!(
            s,
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        (head.lines().next().unwrap().to_owned(), body.to_owned())
    }

    #[test]
    fn mcp_round_trip_lists_tools_validates_tokens_and_queues_commands() {
        let tmp = Tmp::new();
        let hub = Arc::new(PresentHub::new());
        let token = hub.register("presenter", tmp.0.clone(), tmp.0.clone(), "agent/presenter".into());
        let server = PresentMcpServer::start(hub.clone()).unwrap();
        let path = format!("/mcp/{token}");

        // Unknown token is rejected with 404.
        let (status, _) =
            post(server.port(), "/mcp/wrong-token", &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
        assert!(status.contains("404"), "{status}");

        // Initialize + initialized notification.
        assert!(!hub.is_mcp_connected("presenter"));
        let (status, body) = post(
            server.port(),
            &path,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
        );
        assert!(status.contains("200"), "{status}");
        assert!(hub.is_mcp_connected("presenter"));
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["result"]["serverInfo"]["name"], SERVER_NAME);

        let (status, _) = post(server.port(), &path, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        assert!(status.contains("202"), "{status}");

        // List all seven presentation tools.
        let (_, body) = post(server.port(), &path, &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
        let v: Value = serde_json::from_str(&body).unwrap();
        let names: Vec<&str> =
            v["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(
            names,
            [
                "taco_ui_state",
                "taco_open_file",
                "taco_highlight",
                "taco_mark",
                "taco_show_diff",
                "taco_propose_url",
                "taco_clear"
            ]
        );

        // Device sync reports UI snapshot.
        let snapshot = UiSnapshot {
            active_pane: Some("editor".into()),
            active_file: Some("src/lib.rs".into()),
            editors: vec![EditorViewInfo {
                pane: "editor".into(),
                tabs: vec!["src/lib.rs".into()],
                active_file: Some("src/lib.rs".into()),
                visible_lines: Some((1, 3)),
                cursor: Some((2, 5)),
                selection: None,
            }],
            visible_panels: vec!["Explorer".into(), "Editor".into()],
            elements: vec![
                NamedElement { kind: ElementKind::Panel, name: "Explorer".into() },
                NamedElement { kind: ElementKind::Panel, name: "Editor".into() },
            ],
            off_screen_ids: Vec::new(),
        };
        let (cmds, seq) = hub.sync("presenter", 0, Some(snapshot)).unwrap();
        assert!(cmds.is_empty() && seq == 0);

        // Call taco_ui_state, taco_highlight, taco_mark, taco_show_diff, and taco_clear over HTTP.
        let url = server.url(&token);
        let (text, is_err) = call_local_mcp(&url, "taco_ui_state", &json!({})).unwrap();
        assert!(!is_err, "{text}");
        let state: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(state["ui"]["active_file"], "src/lib.rs");

        let (text, is_err) = call_local_mcp(
            &url,
            "taco_highlight",
            &json!({
                "path": "src/lib.rs",
                "ranges": [{"start_line": 1, "end_line": 2}],
                "style": "underline",
                "tone": "cue",
                "label": "key function"
            }),
        )
        .unwrap();
        assert!(!is_err, "{text}");
        let hl: Value = serde_json::from_str(&text).unwrap();
        let hl_id = hl["ids"][0].as_str().unwrap().to_owned();

        let (text, is_err) = call_local_mcp(
            &url,
            "taco_mark",
            &json!({"target": {"type": "element", "kind": "panel", "name": "Explorer"}, "label": "files here"}),
        )
        .unwrap();
        assert!(!is_err, "{text}");
        let mk: Value = serde_json::from_str(&text).unwrap();
        assert!(mk["ids"][0].as_str().unwrap().starts_with("m-"));

        // Unknown element produces isError=true with valid element names.
        let (err_text, is_err) =
            call_local_mcp(&url, "taco_mark", &json!({"target": {"type": "element", "name": "GhostPanel"}})).unwrap();
        assert!(is_err);
        assert!(err_text.contains("Explorer"), "{err_text}");

        // Explicit diff round-trip.
        let (text, is_err) = call_local_mcp(
            &url,
            "taco_show_diff",
            &json!({"path": "src/lib.rs", "old_text": "a\n", "new_text": "b\n"}),
        )
        .unwrap();
        assert!(!is_err, "{text}");

        // Clear the highlight.
        let (text, is_err) = call_local_mcp(&url, "taco_clear", &json!({"id": hl_id})).unwrap();
        assert!(!is_err, "{text}");

        let (cmds, next) = hub.sync("presenter", 0, None).unwrap();
        assert_eq!(cmds.len(), 4);
        assert_eq!(next, 4);
        assert!(matches!(cmds[0].command, PresentCommand::Highlight { .. }));
        assert!(matches!(cmds[1].command, PresentCommand::Mark { .. }));
        assert!(matches!(cmds[2].command, PresentCommand::ShowDiff { .. }));
        assert!(matches!(cmds[3].command, PresentCommand::Clear { id: Some(_) }));
    }

    #[test]
    fn mcp_propose_url_round_trip_validates_schemes_and_queues_proposal() {
        let tmp = Tmp::new();
        let hub = Arc::new(PresentHub::new());
        let token = hub.register("presenter", tmp.0.clone(), tmp.0.clone(), "agent/presenter".into());
        let server = PresentMcpServer::start(hub.clone()).unwrap();
        let url = server.url(&token);

        // Rejected schemes return isError=true with a clear message.
        for bad in ["file:///etc/hosts", "javascript:alert(1)", "data:text/html,hi", "chrome://version", "intent://x"] {
            let (err_text, is_err) = call_local_mcp(&url, "taco_propose_url", &json!({"url": bad})).unwrap();
            assert!(is_err, "expected error for {bad}");
            assert!(err_text.contains("http://") && err_text.contains("https://"), "{err_text}");
        }

        // Valid https proposal queues PresentCommand::ProposeUrl.
        let (text, is_err) = call_local_mcp(
            &url,
            "taco_propose_url",
            &json!({
                "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "title": "Design walkthrough",
                "reason": "Explains the rendering pipeline"
            }),
        )
        .unwrap();
        assert!(!is_err, "{text}");
        let res: Value = serde_json::from_str(&text).unwrap();
        let pid = res["ids"][0].as_str().unwrap().to_owned();
        assert!(pid.starts_with("p-"), "{pid}");
        assert_eq!(res["url"], "https://www.youtube.com/watch?v=dQw4w9WgXcQ");

        // Clear the proposal by its returned id.
        let (clear_text, is_err) = call_local_mcp(&url, "taco_clear", &json!({"id": pid})).unwrap();
        assert!(!is_err, "{clear_text}");

        let (cmds, next) = hub.sync("presenter", 0, None).unwrap();
        assert_eq!(next, 2);
        assert_eq!(cmds.len(), 2);
        assert_eq!(
            cmds[0].command,
            PresentCommand::ProposeUrl {
                id: pid.clone(),
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
                title: Some("Design walkthrough".into()),
                reason: Some("Explains the rendering pipeline".into()),
            }
        );
        assert_eq!(cmds[1].command, PresentCommand::Clear { id: Some(pid) });
    }
}
