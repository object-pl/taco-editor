//! Per-session loopback HTTP MCP server for agent presentation tools (`docs/agent-present.md`).
//!
//! Serves `http://127.0.0.1:PORT/mcp/<token>` using the Streamable HTTP transport's plain
//! `application/json` responses, matching the pattern of `crates/taco-agent-claude/src/mcp.rs`.
//! Every agent session has its own 128-bit random token in the URL path; requests with an unknown
//! token receive `404 Not Found`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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

/// Tracks in-flight MCP `tools/call` JSON-RPC requests so `notifications/cancelled` can abort them.
type InFlightMap = Arc<Mutex<HashMap<(String, String), Arc<AtomicBool>>>>;

pub struct PresentMcpServer {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PresentMcpServer {
    pub fn start(hub: Arc<PresentHub>) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let inflight: InFlightMap = Arc::new(Mutex::new(HashMap::new()));
        let thread = thread::Builder::new().name("taco-present-mcp".into()).spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    // The connection `Drop` makes to wake the wait.
                    Ok(_) if stop_flag.load(Ordering::Relaxed) => break,
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(660)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(660)));
                        let hub = hub.clone();
                        let inflight = inflight.clone();
                        thread::spawn(move || {
                            let _ = serve(stream, &hub, &inflight);
                        });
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
            // The listener waits in `accept`: one connection wakes it to see the stop.
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], self.port));
            if std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok() {
                let _ = t.join();
            }
        }
    }
}

/// The `path` of the display and read tools.
const PATH_IN_SESSION: &str = "Path relative to this session's git worktree, or an absolute path inside it; an absolute path inside the editor's open workspace targets the workspace's file";

/// The `path` of the editing tools, which change the editor's workspace.
const PATH_IN_WORKSPACE: &str = "Path relative to the editor's open workspace, or an absolute path inside it; a path in this session's git worktree is refused";

/// JSON Schema definitions for all `taco-present` MCP tools (Phases 1–3).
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
    let edit_item_schema = json!({
        "type": "object",
        "properties": {
            "range": range_schema,
            "old_text": {"type": "string", "description": "Exact unique text to replace (alternative to range)"},
            "new_text": {"type": "string", "description": "Replacement text"}
        },
        "required": ["new_text"]
    });
    json!([
        {
            "name": "taco_ui_state",
            "description": "Inspect the current Taco UI as structured data: panels (docked side, visibility, maximized), editor groups and tabs (path, dirty, pinned, active), active theme and layout, focused element, open dialogs, non-default settings, and valid named UI elements. No pixel coordinates.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "required": []
            }
        },
        {
            "name": "taco_open_file",
            "description": "Show the person a file and reveal a 1-based line and column. A path in this session's git worktree (relative, or absolute inside it) opens the session's version of the file in a read-only tab marked as the session's, so the person sees it before accepting the changes; opening it again shows the current text. An absolute path inside the editor's open workspace (ui.workspace_root of taco_ui_state) opens the workspace's file. Other paths are refused. Display only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": PATH_IN_SESSION},
                    "line": {"type": "integer", "minimum": 1, "description": "1-based line number (default 1)"},
                    "column": {"type": "integer", "minimum": 1, "description": "1-based column number (default 1)"}
                },
                "required": ["path"]
            }
        },
        {
            "name": "taco_highlight",
            "description": "Highlight text ranges in a file using anchored decorations that move with edits. A path in this session's git worktree highlights the session's tab (open it with taco_open_file); an absolute path inside the editor's open workspace highlights the workspace's file. Display only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": PATH_IN_SESSION},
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
                        "description": "Either {type:'range', path, start_line, end_line, start_column?, end_column?} (path as in taco_highlight: the session's worktree, or an absolute path in the editor's workspace), {type:'element', kind?:'panel'|'tab'|'tree_item'|'button', name}, or a shorthand string like 'panel:Explorer' or 'button:Review changes'."
                    },
                    "tone": {"type": "string", "enum": ["note", "cue", "warning"], "description": "Theme tone (default cue)"},
                    "label": {"type": "string", "description": "Optional short label shown on the mark and read by screen readers"}
                },
                "required": ["target"]
            }
        },
        {
            "name": "taco_show_diff",
            "description": "Open Taco's read-only diff view for a file of this session's worktree (compared against base, HEAD, or explicit old_text/new_text). A path in the editor's workspace needs old_text/new_text. Display only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": PATH_IN_SESSION},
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
        },
        {
            "name": "taco_list_commands",
            "description": "List every command known to Taco's command palette, including id, title, category, accepted arguments, whether it is currently enabled, and whether it is destructive. Read-only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Optional substring filter matching command id or title"},
                    "category": {"type": "string", "description": "Optional category filter (e.g. 'View', 'File', 'Theme')"}
                },
                "required": []
            }
        },
        {
            "name": "taco_run_command",
            "description": "Run a Taco command palette command through the same code path as the user (panels, layout presets, splits, closing/pinning tabs, themes, toggles, undo/redo). Governed by agents.ui_control; destructive commands always ask.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Command id from taco_list_commands (e.g. 'panel.hide', 'view.split_right', 'theme.set')"},
                    "args": {"type": "object", "description": "Optional command arguments object (e.g. {panel: 'terminal'} or {theme: 'light'})"}
                },
                "required": ["id"]
            }
        },
        {
            "name": "taco_get_setting",
            "description": "Read one Taco setting by key (value, default, origin layer, schema type) or list all settings and non-default overrides when key is omitted. Read-only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "key": {"type": "string", "description": "Optional dotted setting key (e.g. 'theme', 'editor.tab_size', 'agents.ui_control')"}
                },
                "required": []
            }
        },
        {
            "name": "taco_set_setting",
            "description": "Change a Taco setting in machine (default), group, or project settings, validated by the same schema the settings UI uses. Governed by agents.ui_control; security and group settings always ask.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "key": {"type": "string", "description": "Dotted setting key (e.g. 'theme', 'editor.tab_size', 'auto_save')"},
                    "value": {"description": "New value matching the setting's schema"},
                    "layer": {"type": "string", "enum": ["machine", "group", "project"], "description": "Target settings layer (default 'machine')"}
                },
                "required": ["key", "value"]
            }
        },
        {
            "name": "taco_edit_file",
            "description": "Edit a file inside the editor's open workspace (NOT the agent's git worktree) through Taco's open editor buffer as a single undoable transaction (opening the tab if needed). The buffer stays unsaved (exempt from auto-save) until the user saves or taco_save_file is called; use taco_read_buffer to verify the buffer text. Governed by agents.ui_control.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": PATH_IN_WORKSPACE},
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "items": edit_item_schema,
                        "description": "Ordered list of edits (each with either 1-based range or unique non-empty old_text, plus new_text; to append at EOF pass range with start_line = line_count + 1, end_line = line_count + 1)"
                    }
                },
                "required": ["path", "edits"]
            }
        },
        {
            "name": "taco_save_file",
            "description": "Save an open editor buffer to disk inside the editor's open workspace (NOT the agent's git worktree) through Taco's normal save path (Ctrl+S). Fails, and leaves the text in the editor, when the file was changed or deleted outside the editor or cannot be written. Saves the active buffer when path is omitted. Governed by agents.ui_control.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": PATH_IN_WORKSPACE}
                },
                "required": []
            }
        },
        {
            "name": "taco_create_file",
            "description": "Create a new file inside the editor's open workspace (NOT the agent's git worktree), refresh Explorer, and open it in an editor tab. Fails if the file already exists. Governed by agents.ui_control.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": PATH_IN_WORKSPACE},
                    "content": {"type": "string", "description": "Initial file content (default empty)"}
                },
                "required": ["path"]
            }
        },
        {
            "name": "taco_rename_path",
            "description": "Rename a file or folder inside the editor's open workspace (NOT the agent's git worktree), updating open tabs and Explorer. Governed by agents.ui_control.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": {"type": "string", "description": PATH_IN_WORKSPACE},
                    "to": {"type": "string", "description": PATH_IN_WORKSPACE}
                },
                "required": ["from", "to"]
            }
        },
        {
            "name": "taco_delete_path",
            "description": "Delete a file or folder inside the editor's open workspace (NOT the agent's git worktree) through the same trash/delete logic as Explorer. Always asks for approval (refused when agents.ui_control is 'never').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": PATH_IN_WORKSPACE}
                },
                "required": ["path"]
            }
        },
        {
            "name": "taco_ui_events",
            "description": "Inspect recent user actions in Taco (opened/saved/closed files, commands run, panels toggled, settings changed) so the agent can follow what the user is doing. Read-only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "since": {"type": "integer", "minimum": 0, "description": "Return events with seq > since (default 0)"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Maximum events to return (default 50)"}
                },
                "required": []
            }
        },
        {
            "name": "taco_read_buffer",
            "description": "Read a file. A path in this session's git worktree (relative, or absolute inside it) is read from the worktree on the node, as your own tools see it; no device has to follow the session. An absolute path inside the editor's open workspace (ui.workspace_root of taco_ui_state) reads the editor's in-memory buffer, including unsaved edits, or the workspace file if no tab has it open. Other paths are refused. Without start_line/end_line, returns at most 200 lines plus total_lines and instructions to request further ranges. Read-only (DisplayOnly class).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": PATH_IN_SESSION},
                    "start_line": {"type": "integer", "minimum": 1, "description": "Optional 1-based inclusive start line (omit for lines 1..=200)"},
                    "end_line": {"type": "integer", "minimum": 1, "description": "Optional 1-based inclusive end line"}
                },
                "required": ["path"]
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

fn is_peer_disconnected_peek(res: &std::io::Result<usize>) -> bool {
    match res {
        Ok(0) => true,
        Ok(_) => false,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted | std::io::ErrorKind::TimedOut
            ) =>
        {
            false
        }
        Err(_) => true,
    }
}

fn peer_disconnected(stream: &TcpStream) -> bool {
    let mut byte = [0u8; 1];
    is_peer_disconnected_peek(&stream.peek(&mut byte))
}

fn serve(mut stream: TcpStream, hub: &PresentHub, inflight: &InFlightMap) -> std::io::Result<()> {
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

    // Handle MCP `notifications/cancelled` by flipping the cancellation flag of the matching request.
    if message.get("method").and_then(Value::as_str) == Some("notifications/cancelled") {
        if let Some(req_id) = message.get("params").and_then(|p| p.get("requestId")) {
            let key = (token.to_owned(), req_id.to_string());
            if let Some(flag) = inflight.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
                flag.store(true, Ordering::Relaxed);
            }
        }
        return write!(stream, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let inflight_key = message.get("id").filter(|v| !v.is_null()).map(|id| (token.to_owned(), id.to_string()));
    if let Some(ref key) = inflight_key {
        inflight.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone(), cancel_flag.clone());
    }

    // Put the socket into non-blocking mode while awaiting a potentially long UI approval so we
    // can detect peer TCP close immediately and withdraw the pending approval card. Only peek if
    // non-blocking mode actually succeeded so we never block on `peek` for the 660s read timeout.
    let nonblocking = stream.set_nonblocking(true).is_ok();
    let reply = answer_cancellable(&message, token, hub, &|| {
        cancel_flag.load(Ordering::Relaxed) || (nonblocking && peer_disconnected(&stream))
    });
    if nonblocking {
        let _ = stream.set_nonblocking(false);
    }

    if let Some(key) = inflight_key {
        inflight.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
    }

    match reply {
        Some(reply) => respond(&mut stream, "200 OK", &reply.to_string()),
        None => write!(stream, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
    }
}

/// Handles one MCP JSON-RPC message; returns `None` for notifications.
pub fn answer(message: &Value, token: &str, hub: &PresentHub) -> Option<Value> {
    answer_cancellable(message, token, hub, &|| false)
}

fn answer_cancellable(
    message: &Value,
    token: &str,
    hub: &PresentHub,
    is_cancelled: &dyn Fn() -> bool,
) -> Option<Value> {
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
            match hub.call_tool_cancellable(token, name, &arguments, is_cancelled) {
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

        // List all 18 presentation and UI-control tools.
        let (_, body) = post(server.port(), &path, &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
        let v: Value = serde_json::from_str(&body).unwrap();
        let names: Vec<&str> =
            v["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(names, crate::present::PRESENT_TOOL_NAMES);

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
            ..UiSnapshot::default()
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

    #[test]
    fn mcp_ui_control_round_trip_over_http() {
        let tmp = Tmp::new();
        let hub = Arc::new(PresentHub::with_action_timeout(std::time::Duration::from_secs(3)));
        let token = hub.register("driver", tmp.0.clone(), tmp.0.clone(), "agent/driver".into());
        hub.sync(
            "driver",
            0,
            Some(crate::present::UiSnapshot {
                ui_control: crate::present::UiControlMode::Ask,
                commands: vec![crate::present::CommandInfo {
                    id: "theme.set".into(),
                    title: "Theme: Set theme by name".into(),
                    category: Some("Theme".into()),
                    args: vec![],
                    enabled: true,
                    destructive: false,
                }],
                ..crate::present::UiSnapshot::default()
            }),
        )
        .unwrap();
        let server = PresentMcpServer::start(hub.clone()).unwrap();
        let url = server.url(&token);

        let (list_text, is_err) = call_local_mcp(&url, "taco_list_commands", &json!({"query": "theme"})).unwrap();
        assert!(!is_err, "{list_text}");
        let list_val: Value = serde_json::from_str(&list_text).unwrap();
        assert_eq!(list_val["commands"][0]["id"], "theme.set");

        let hub_bg = hub.clone();
        let bg = std::thread::spawn(move || {
            for _ in 0..80 {
                let (cmds, _) = hub_bg.sync("driver", 0, None).unwrap();
                if let Some(PresentCommand::UiAction { id, .. }) = cmds.last().map(|e| &e.command) {
                    let reply = crate::present::UiActionReply {
                        id: id.clone(),
                        ok: true,
                        summary: "Switched theme to Light".into(),
                        data_json: Some(json!({"theme": "light"}).to_string()),
                    };
                    hub_bg
                        .sync(
                            "driver",
                            cmds.len() as u64,
                            Some(crate::present::UiSnapshot {
                                action_replies: vec![reply],
                                ..crate::present::UiSnapshot::default()
                            }),
                        )
                        .unwrap();
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });

        let (run_text, is_err) =
            call_local_mcp(&url, "taco_run_command", &json!({"id": "theme.set", "args": {"theme": "light"}})).unwrap();
        bg.join().unwrap();
        assert!(!is_err, "{run_text}");
        let run_val: Value = serde_json::from_str(&run_text).unwrap();
        assert_eq!(run_val["ok"], true);
        assert_eq!(run_val["theme"], "light");
    }

    #[test]
    fn mcp_read_buffer_and_file_tool_workspace_descriptions() {
        let tmp = Tmp::new();
        let hub = Arc::new(PresentHub::with_action_timeout(std::time::Duration::from_secs(3)));
        let token = hub.register("reader", tmp.0.clone(), tmp.0.clone(), "agent/reader".into());
        // Even under UiControlMode::Never, read-only taco_read_buffer must succeed.
        hub.sync(
            "reader",
            0,
            Some(crate::present::UiSnapshot {
                ui_control: crate::present::UiControlMode::Never,
                workspace_root: Some("/workspace".into()),
                ..crate::present::UiSnapshot::default()
            }),
        )
        .unwrap();
        let server = PresentMcpServer::start(hub.clone()).unwrap();
        let url = server.url(&token);

        // 1. Tool list includes taco_read_buffer and workspace-vs-worktree descriptions on all file tools.
        let list = tool_definitions();
        let tools = list.as_array().unwrap();
        assert_eq!(tools.len(), crate::present::PRESENT_TOOL_NAMES.len());
        for name in [
            "taco_read_buffer",
            "taco_edit_file",
            "taco_save_file",
            "taco_create_file",
            "taco_rename_path",
            "taco_delete_path",
        ] {
            let def =
                tools.iter().find(|t| t["name"] == name).unwrap_or_else(|| panic!("missing tool definition {name}"));
            let desc = def["description"].as_str().unwrap().to_lowercase();
            assert!(
                desc.contains("workspace") && desc.contains("worktree"),
                "{name} description must distinguish editor workspace from agent worktree: {desc}"
            );
        }

        // 2. Rejects path traversal and invalid line bounds before touching the UI.
        let (err, is_err) = call_local_mcp(&url, "taco_read_buffer", &json!({"path": "../secret.txt"})).unwrap();
        assert!(is_err, "{err}");
        let (err, is_err) =
            call_local_mcp(&url, "taco_read_buffer", &json!({"path": "README.md", "start_line": 0})).unwrap();
        assert!(is_err, "{err}");
        let (err, is_err) =
            call_local_mcp(&url, "taco_read_buffer", &json!({"path": "README.md", "start_line": 10, "end_line": 5}))
                .unwrap();
        assert!(is_err, "{err}");

        // 3. A relative path reads the session's worktree on the node, without the device.
        let (text, is_err) = call_local_mcp(&url, "taco_read_buffer", &json!({"path": "src/lib.rs"})).unwrap();
        assert!(!is_err, "{text}");
        let res: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(res["target"], "session_worktree");
        assert_eq!(res["text"], "pub fn answer() -> u32 {\n    42\n}\n");

        // 4. A path in the editor's workspace round-trips over HTTP MCP even when ui_control == Never.
        let hub_bg = hub.clone();
        let bg = std::thread::spawn(move || {
            for _ in 0..80 {
                let (cmds, _) = hub_bg.sync("reader", 0, None).unwrap();
                if let Some(PresentCommand::UiAction { id, action }) = cmds.last().map(|e| &e.command) {
                    assert!(matches!(
                        action,
                        crate::present::UiAction::ReadBuffer {
                            path,
                            start_line: Some(1),
                            end_line: Some(2),
                        } if path == "README.md"
                    ));
                    let reply = crate::present::UiActionReply {
                        id: id.clone(),
                        ok: true,
                        summary: "Read README.md".into(),
                        data_json: Some(
                            json!({
                                "path": "README.md",
                                "absolute_path": "/workspace/README.md",
                                "target": "editor_workspace",
                                "open_in_editor": true,
                                "dirty": true,
                                "total_lines": 2,
                                "text": "# Demo\n<!-- test -->\n"
                            })
                            .to_string(),
                        ),
                    };
                    hub_bg
                        .sync(
                            "reader",
                            cmds.len() as u64,
                            Some(crate::present::UiSnapshot {
                                ui_control: crate::present::UiControlMode::Never,
                                action_replies: vec![reply],
                                ..crate::present::UiSnapshot::default()
                            }),
                        )
                        .unwrap();
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            panic!("never observed ReadBuffer action");
        });

        let (text, is_err) = call_local_mcp(
            &url,
            "taco_read_buffer",
            &json!({"path": "/workspace/README.md", "start_line": 1, "end_line": 2}),
        )
        .unwrap();
        bg.join().unwrap();
        assert!(!is_err, "{text}");
        let res: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["dirty"], true);
        assert_eq!(res["text"], "# Demo\n<!-- test -->\n");
    }

    #[test]
    fn mcp_client_disconnect_and_cancelled_notification_withdraw_pending_ui_action() {
        let tmp = Tmp::new();
        let hub = Arc::new(PresentHub::with_action_timeout(std::time::Duration::from_secs(30)));
        let token = hub.register("waiter", tmp.0.clone(), tmp.0.clone(), "agent/waiter".into());
        hub.sync(
            "waiter",
            0,
            Some(crate::present::UiSnapshot {
                ui_control: crate::present::UiControlMode::Ask,
                ..crate::present::UiSnapshot::default()
            }),
        )
        .unwrap();
        let server = PresentMcpServer::start(hub.clone()).unwrap();
        let port = server.port();

        // 1. Open raw TCP connection, send a blocking `taco_run_command`, then close the socket.
        let body = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {"name": "taco_run_command", "arguments": {"id": "theme.set", "args": {"theme": "dark"}}}
        })
        .to_string();
        let mut sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            sock,
            "POST /mcp/{token} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        sock.flush().unwrap();

        let mut action_id = None;
        let mut cursor = 0;
        for _ in 0..80 {
            let (cmds, next) = hub.sync("waiter", cursor, None).unwrap();
            cursor = next;
            for env in cmds {
                if let PresentCommand::UiAction { id, .. } = env.command {
                    action_id = Some(id);
                }
            }
            if action_id.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let action_id = action_id.expect("expected UiAction to be queued");

        // Simulate client timing out and closing its HTTP connection.
        drop(sock);

        let mut withdrawn = false;
        for _ in 0..80 {
            let (cmds, next) = hub.sync("waiter", cursor, None).unwrap();
            cursor = next;
            if cmds.iter().any(|e| matches!(&e.command, PresentCommand::WithdrawUiAction { id } if id == &action_id)) {
                withdrawn = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(withdrawn, "closing the HTTP socket must enqueue WithdrawUiAction for `{action_id}`");

        // 2. Send a second request and cancel it via MCP `notifications/cancelled`.
        let body2 = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "tools/call",
            "params": {"name": "taco_run_command", "arguments": {"id": "theme.set", "args": {"theme": "light"}}}
        })
        .to_string();
        let token_bg = token.clone();
        let req2 = std::thread::spawn(move || {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(
                s,
                "POST /mcp/{token_bg} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body2}",
                body2.len()
            )
            .unwrap();
            s.flush().unwrap();
            let mut resp = String::new();
            let _ = s.read_to_string(&mut resp);
            resp
        });

        let mut action_id2 = None;
        for _ in 0..80 {
            let (cmds, next) = hub.sync("waiter", cursor, None).unwrap();
            cursor = next;
            for env in cmds {
                if let PresentCommand::UiAction { id, .. } = env.command {
                    action_id2 = Some(id);
                }
            }
            if action_id2.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let action_id2 = action_id2.expect("expected second UiAction");

        let cancel_body = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": 42, "reason": "client cancelled"}
        })
        .to_string();
        let mut cancel_sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            cancel_sock,
            "POST /mcp/{token} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{cancel_body}",
            cancel_body.len()
        )
        .unwrap();
        cancel_sock.flush().unwrap();

        let resp2 = req2.join().unwrap();
        assert!(resp2.contains("withdrawn"), "expected withdrawal error in reply: {resp2}");
        let (cmds, _) = hub.sync("waiter", cursor, None).unwrap();
        assert!(
            cmds.iter().any(|e| matches!(&e.command, PresentCommand::WithdrawUiAction { id } if id == &action_id2)),
            "notifications/cancelled must enqueue WithdrawUiAction"
        );
    }

    #[test]
    fn peek_disconnect_classification_handles_windows_and_posix_error_kinds() {
        use std::io::{Error, ErrorKind};

        assert!(is_peer_disconnected_peek(&Ok(0)), "EOF (0 bytes) means peer closed");
        assert!(!is_peer_disconnected_peek(&Ok(1)), "buffered byte means peer is still connected");
        for alive in [ErrorKind::WouldBlock, ErrorKind::Interrupted, ErrorKind::TimedOut] {
            assert!(
                !is_peer_disconnected_peek(&Err(Error::new(alive, "transient"))),
                "{alive:?} must not be treated as peer disconnect"
            );
        }
        for dead in [ErrorKind::ConnectionReset, ErrorKind::ConnectionAborted, ErrorKind::BrokenPipe] {
            assert!(
                is_peer_disconnected_peek(&Err(Error::new(dead, "closed"))),
                "{dead:?} must be treated as peer disconnect"
            );
        }
    }

    #[test]
    fn slow_approval_over_http_mcp_succeeds_across_multiple_peek_cycles() {
        let tmp = Tmp::new();
        let hub = Arc::new(PresentHub::with_action_timeout(std::time::Duration::from_secs(10)));
        let token = hub.register("slow", tmp.0.clone(), tmp.0.clone(), "agent/slow".into());
        hub.sync(
            "slow",
            0,
            Some(crate::present::UiSnapshot {
                ui_control: crate::present::UiControlMode::Ask,
                ..crate::present::UiSnapshot::default()
            }),
        )
        .unwrap();
        let server = PresentMcpServer::start(hub.clone()).unwrap();
        let url = server.url(&token);

        let hub_bg = hub.clone();
        let bg = std::thread::spawn(move || {
            let mut action_id = None;
            let mut cursor = 0;
            for _ in 0..80 {
                let (cmds, next) = hub_bg.sync("slow", cursor, None).unwrap();
                cursor = next;
                for env in cmds {
                    if let PresentCommand::UiAction { id, .. } = env.command {
                        action_id = Some(id);
                    }
                }
                if action_id.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            let id = action_id.expect("expected UiAction to be queued");
            // Wait across several 100 ms non-blocking peek cycles before answering, simulating a
            // person taking time to approve while the HTTP socket sits open.
            std::thread::sleep(std::time::Duration::from_millis(450));
            let reply = crate::present::UiActionReply {
                id,
                ok: true,
                summary: "Edited README.md".into(),
                data_json: Some(json!({"path": "README.md", "dirty": true}).to_string()),
            };
            hub_bg
                .sync(
                    "slow",
                    cursor,
                    Some(crate::present::UiSnapshot {
                        ui_control: crate::present::UiControlMode::Ask,
                        action_replies: vec![reply],
                        ..crate::present::UiSnapshot::default()
                    }),
                )
                .unwrap();
        });

        let (text, is_err) = call_local_mcp(
            &url,
            "taco_edit_file",
            &json!({"path": "README.md", "edits": [{"old_text": "# Demo", "new_text": "# Agent Demo"}]}),
        )
        .unwrap();
        bg.join().unwrap();
        assert!(!is_err, "slow approval must still deliver reply: {text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["dirty"], true);
    }
}
