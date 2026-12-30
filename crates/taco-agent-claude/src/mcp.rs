//! A minimal MCP server over HTTP on 127.0.0.1 that serves one tool, `approve`, the target of
//! `claude --permission-prompt-tool mcp__taco__approve`.
//!
//! The CLI is given `{"mcpServers": {"taco": {"type": "http", "url": "http://127.0.0.1:PORT/mcp/TOKEN"}}}`
//! with `--mcp-config`. Every session has its own random token in the path, so a call is tied to its session and
//! a stranger on the machine cannot ask for approvals. Only the Streamable HTTP transport's plain
//! `application/json` answer is used; no event stream, no sessions, no batches.
//!
//! The handler of a `tools/call` blocks until the user has decided, which can take minutes; every connection
//! has its own thread.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;

use serde_json::{Value, json};

/// Largest request body: a `Write` of a big file passes through here as the tool input.
const MAX_BODY: usize = 16 * 1024 * 1024;

pub const SERVER_NAME: &str = "taco";
pub const TOOL_NAME: &str = "approve";

/// The full tool name to give `--permission-prompt-tool`.
pub fn tool_ref() -> String {
    format!("mcp__{SERVER_NAME}__{TOOL_NAME}")
}

/// Called with the session token and the arguments of an `approve` call (`tool_name`, `input`, and `tool_use_id` when the CLI
/// sends it); returns the text the tool answers with (the JSON the CLI expects).
pub type Handler = dyn Fn(&str, &Value) -> String + Send + Sync;

pub struct McpServer {
    pub port: u16,
}

impl McpServer {
    pub fn url(&self, token: &str) -> String {
        format!("http://127.0.0.1:{}/mcp/{token}", self.port)
    }
}

pub fn start(handler: Arc<Handler>) -> std::io::Result<McpServer> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let handler = handler.clone();
            thread::spawn(move || {
                let _ = serve(stream, &*handler);
            });
        }
    });
    Ok(McpServer { port })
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
            // The trailer ends with an empty line.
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

fn serve(mut stream: TcpStream, handler: &Handler) -> std::io::Result<()> {
    let Some(request) = read_request(&stream)? else { return Ok(()) };
    // The permission hook of the CLI: the body is the hook input, the answer is the hook output.
    if let Some(token) = request.path.strip_prefix("/hook/") {
        if request.method != "POST" {
            return respond(&mut stream, "405 Method Not Allowed", "{}");
        }
        let input: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        return respond(&mut stream, "200 OK", &hook_answer(&input, token, handler).to_string());
    }
    let Some(token) = request.path.strip_prefix("/mcp/").map(|t| t.split('?').next().unwrap_or("")) else {
        return respond(&mut stream, "404 Not Found", "{}");
    };
    match request.method.as_str() {
        "POST" => {}
        // No server-initiated event stream.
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
    match answer(&message, token, handler) {
        Some(reply) => respond(&mut stream, "200 OK", &reply.to_string()),
        // A notification has no answer.
        None => write!(stream, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
    }
}

/// The output of a `PermissionRequest` hook for a hook input. The handler gets the same arguments as an `approve`
/// call (`tool_name`, `input`) and answers with the same decision text; the hook wraps it.
pub fn hook_answer(input: &Value, token: &str, handler: &Handler) -> Value {
    let arguments = json!({"tool_name": input.get("tool_name"), "input": input.get("tool_input")});
    let decision: Value = serde_json::from_str(&handler(token, &arguments))
        .unwrap_or_else(|_| json!({"behavior": "deny", "message": "the editor sent an unreadable decision"}));
    json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": decision}})
}

/// What `taco-agent-claude hook URL` does: gives the hook input on stdin to the adapter's server and prints its
/// answer. Without an answer the request is denied.
pub fn run_hook(url: &str, mut input: impl Read, mut output: impl Write) -> std::io::Result<()> {
    let mut body = Vec::new();
    input.read_to_end(&mut body)?;
    let answer = post_local(url, &body).unwrap_or_else(|why| {
        json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {
            "behavior": "deny", "message": format!("the editor cannot be reached: {why}")}}})
        .to_string()
    });
    writeln!(output, "{answer}")
}

/// POST to `http://127.0.0.1:PORT/path`, the body of the response.
fn post_local(url: &str, body: &[u8]) -> std::io::Result<String> {
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, m.to_owned());
    let rest = url.strip_prefix("http://127.0.0.1:").ok_or_else(|| bad("only http://127.0.0.1 is served"))?;
    let (port, path) = rest.split_once('/').ok_or_else(|| bad("no path"))?;
    let mut stream = TcpStream::connect(("127.0.0.1", port.parse::<u16>().map_err(|_| bad("bad port"))?))?;
    write!(
        stream,
        "POST /{path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    response.split_once("\r\n\r\n").map(|(_, b)| b.trim().to_owned()).ok_or_else(|| bad("no response body"))
}

/// The JSON-RPC answer to one MCP message, `None` for a notification.
pub fn answer(message: &Value, token: &str, handler: &Handler) -> Option<Value> {
    let id = message.get("id").filter(|v| !v.is_null())?.clone();
    let params = &message["params"];
    let result = match message.get("method").and_then(Value::as_str) {
        Some("initialize") => json!({
            "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION")},
        }),
        Some("ping") => json!({}),
        Some("tools/list") => json!({"tools": [{
            "name": TOOL_NAME,
            "description": "Asks the user of the editor whether Claude Code may run a tool.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool_name": {"type": "string"},
                    "input": {"type": "object"},
                    "tool_use_id": {"type": "string"},
                },
                "required": ["tool_name", "input"],
            },
        }]}),
        Some("tools/call") => {
            if params.get("name").and_then(Value::as_str) != Some(TOOL_NAME) {
                return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": "unknown tool"}}));
            }
            let text = handler(token, &params["arguments"]);
            json!({"content": [{"type": "text", "text": text}]})
        }
        _ => {
            return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}}));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn post(port: u16, path: &str, body: &Value) -> (String, String) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let body = body.to_string();
        write!(
            s,
            "POST {path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        (head.lines().next().unwrap().to_owned(), body.to_owned())
    }

    #[test]
    fn the_approve_tool_is_listed_and_called_with_its_session_token() {
        let server = start(Arc::new(|token: &str, args: &Value| {
            format!("{{\"behavior\":\"allow\",\"token\":\"{token}\",\"tool\":{}}}", args["tool_name"])
        }))
        .unwrap();
        let path = "/mcp/abc";
        let (status, body) = post(
            server.port,
            path,
            &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}),
        );
        assert!(status.contains("200"));
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["result"]["protocolVersion"], "2025-03-26");

        let (status, _) = post(server.port, path, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        assert!(status.contains("202"), "{status}");

        let (_, body) = post(server.port, path, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["result"]["tools"][0]["name"], "approve");

        let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "approve", "arguments": {"tool_name": "Edit", "input": {}}}});
        let (_, body) = post(server.port, path, &call);
        let v: Value = serde_json::from_str(&body).unwrap();
        let text: Value = serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            (text["behavior"].as_str(), text["token"].as_str(), text["tool"].as_str()),
            (Some("allow"), Some("abc"), Some("Edit"))
        );

        let (status, _) = post(server.port, "/other", &call);
        assert!(status.contains("404"));
    }

    #[test]
    fn a_hook_input_is_answered_through_the_hook_subcommand() {
        let server = start(Arc::new(|token: &str, args: &Value| {
            assert_eq!((token, args["tool_name"].as_str()), ("tok", Some("Bash")));
            json!({"behavior": "allow", "updatedInput": args["input"]}).to_string()
        }))
        .unwrap();
        let input =
            json!({"hook_event_name": "PermissionRequest", "tool_name": "Bash", "tool_input": {"command": "ls"}});
        let mut out = Vec::new();
        run_hook(&server.url("x").replace("/mcp/x", "/hook/tok"), input.to_string().as_bytes(), &mut out).unwrap();
        let v: Value = serde_json::from_slice(&out).unwrap();
        let d = &v["hookSpecificOutput"];
        assert_eq!(d["hookEventName"], "PermissionRequest");
        assert_eq!(
            (d["decision"]["behavior"].as_str(), d["decision"]["updatedInput"]["command"].as_str()),
            (Some("allow"), Some("ls"))
        );
    }

    #[test]
    fn an_unreachable_adapter_denies() {
        let mut out = Vec::new();
        run_hook("http://127.0.0.1:1/hook/x", &b"{}"[..], &mut out).unwrap();
        let v: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["hookSpecificOutput"]["decision"]["behavior"], "deny");
    }

    #[test]
    fn a_chunked_body_is_read() {
        let mut data: &[u8] = b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(read_chunked(&mut data).unwrap(), b"hello world");
    }
}
