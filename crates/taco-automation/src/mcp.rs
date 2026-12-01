//! A thin MCP server over the endpoint: JSON-RPC 2.0, one message per line on stdio, the
//! operations of the protocol as tools. [`McpServer::handle`] takes one line and returns the
//! answer line, so the binary is a loop and the tests need no process.
//!
//! The editor to drive comes from `TACO_AUTOMATION_ADDR` and `TACO_AUTOMATION_TOKEN` in the
//! environment of the MCP server, or from the `taco_connect` tool.

use base64::Engine;
use serde_json::{Value, json};

use crate::client::{Client, ClientError};
use crate::protocol::{ActionKind, Screenshot, Target};

const PROTOCOL: &str = "2024-11-05";

#[derive(Default)]
pub struct McpServer {
    client: Option<Client>,
    addr: Option<String>,
    token: Option<String>,
}

impl McpServer {
    pub fn from_env() -> McpServer {
        McpServer {
            client: None,
            addr: std::env::var("TACO_AUTOMATION_ADDR").ok().filter(|v| !v.is_empty()),
            token: std::env::var("TACO_AUTOMATION_TOKEN").ok().filter(|v| !v.is_empty()),
        }
    }

    /// One incoming line; `None` when no answer is due (notifications, blank lines).
    pub fn handle(&mut self, line: &str) -> Option<String> {
        if line.trim().is_empty() {
            return None;
        }
        let msg: Value = match serde_json::from_str(line) {
            Ok(m) => m,
            Err(e) => return Some(error(Value::Null, -32700, &format!("parse error: {e}"))),
        };
        let id = msg.get("id").cloned()?;
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => {
                let version = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL);
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "taco-mcp", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": "Drives a running Taco editor through its accessibility tree. Call taco_tree first and act on node ids or role and label."
                })
            }
            "ping" => json!({}),
            "tools/list" => json!({ "tools": tools() }),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);
                match self.call(name, &args) {
                    Ok(content) => json!({ "content": content, "isError": false }),
                    Err(e) => json!({ "content": [{ "type": "text", "text": e.to_string() }], "isError": true }),
                }
            }
            other => return Some(error(id, -32601, &format!("method not found: {other}"))),
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string())
    }

    fn client(&mut self) -> Result<&mut Client, ClientError> {
        if self.client.is_none() {
            let addr = self
                .addr
                .clone()
                .ok_or_else(|| ClientError("not connected: call taco_connect or set TACO_AUTOMATION_ADDR".into()))?;
            let token = self.token.clone().unwrap_or_default();
            self.client = Some(Client::connect(&addr, &token)?);
        }
        Ok(self.client.as_mut().expect("connected above"))
    }

    fn call(&mut self, name: &str, args: &Value) -> Result<Vec<Value>, ClientError> {
        let text = |s: String| vec![json!({ "type": "text", "text": s })];
        let str_arg = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_owned);
        let target = || Target {
            id: str_arg("id"),
            role: str_arg("role"),
            label: str_arg("label"),
            nth: args.get("nth").and_then(Value::as_u64).map(|n| n as usize),
        };
        match name {
            "taco_connect" => {
                self.addr = Some(str_arg("addr").ok_or_else(|| ClientError("addr is required".into()))?);
                self.token = str_arg("token");
                self.client = None;
                let hello = self.client()?.hello()?;
                Ok(text(format!(
                    "connected to {} on {} ({}x{} px)",
                    hello.program, hello.platform, hello.width, hello.height
                )))
            }
            "taco_tree" => Ok(text(self.client()?.tree()?.dump())),
            "taco_click" => {
                self.client()?.act(target(), ActionKind::Click)?;
                Ok(text("clicked".into()))
            }
            "taco_focus" => {
                self.client()?.act(target(), ActionKind::Focus)?;
                Ok(text("focused".into()))
            }
            "taco_key" => {
                let keys = str_arg("keys").ok_or_else(|| ClientError("keys is required".into()))?;
                self.client()?.key(&keys)?;
                Ok(text(format!("pressed {keys}")))
            }
            "taco_type" => {
                let t = str_arg("text").ok_or_else(|| ClientError("text is required".into()))?;
                self.client()?.text(&t)?;
                Ok(text(format!("typed {} characters", t.chars().count())))
            }
            "taco_status" => {
                let since = args.get("since").and_then(Value::as_u64).unwrap_or(0);
                let log = self.client()?.status(since)?;
                let mut out = String::new();
                for e in &log.entries {
                    out.push_str(&format!("{}: {}\n", e.seq, e.text));
                }
                out.push_str(&format!("last={}", log.last));
                Ok(text(out))
            }
            "taco_screenshot" => {
                let value = self.client()?.call(&crate::Request::Screenshot)?;
                let shot: Screenshot = serde_json::from_value(value)?;
                // Check that it decodes before handing it on.
                base64::engine::general_purpose::STANDARD
                    .decode(&shot.png_base64)
                    .map_err(|e| ClientError(e.to_string()))?;
                Ok(vec![json!({ "type": "image", "data": shot.png_base64, "mimeType": "image/png" })])
            }
            other => Err(ClientError(format!("unknown tool {other}"))),
        }
    }
}

fn error(id: Value, code: i32, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

fn tools() -> Value {
    let target = json!({
        "id": { "type": "string", "description": "node id from taco_tree, in the square brackets" },
        "role": { "type": "string", "description": "role such as button, tab, tree item, multiline text input" },
        "label": { "type": "string" },
        "nth": { "type": "integer", "description": "which match, from 0, when several nodes share role and label" }
    });
    json!([
        { "name": "taco_connect", "description": "Connect to a running Taco with its automation address and token.",
          "inputSchema": { "type": "object", "properties": { "addr": { "type": "string" }, "token": { "type": "string" } }, "required": ["addr"] } },
        { "name": "taco_tree", "description": "The accessibility tree of the window as an outline with node ids, roles, labels and values.",
          "inputSchema": { "type": "object", "properties": {} } },
        { "name": "taco_click", "description": "Click the centre of a node, by id or by role and label.",
          "inputSchema": { "type": "object", "properties": target } },
        { "name": "taco_focus", "description": "Move keyboard focus to a node.",
          "inputSchema": { "type": "object", "properties": target } },
        { "name": "taco_key", "description": "Press a key or chord: enter, escape, ctrl-s, ctrl-shift-p.",
          "inputSchema": { "type": "object", "properties": { "keys": { "type": "string" } }, "required": ["keys"] } },
        { "name": "taco_type", "description": "Type text into the focused element.",
          "inputSchema": { "type": "object", "properties": { "text": { "type": "string" } }, "required": ["text"] } },
        { "name": "taco_status", "description": "Status line messages after a sequence number.",
          "inputSchema": { "type": "object", "properties": { "since": { "type": "integer" } } } },
        { "name": "taco_screenshot", "description": "A PNG of the current frame.",
          "inputSchema": { "type": "object", "properties": {} } }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Request, Response};
    use crate::server::{Config, Server};
    use std::time::Duration;

    fn rpc(server: &mut McpServer, method: &str, params: Value) -> Value {
        let line = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
        serde_json::from_str(&server.handle(&line).expect("an answer")).unwrap()
    }

    #[test]
    fn it_lists_the_tools_and_ignores_notifications() {
        let mut s = McpServer::default();
        let init = rpc(&mut s, "initialize", json!({ "protocolVersion": "2025-03-26" }));
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(s.handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        let list = rpc(&mut s, "tools/list", Value::Null);
        let names: Vec<&str> =
            list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"taco_tree") && names.contains(&"taco_key") && names.contains(&"taco_screenshot"));
        assert_eq!(rpc(&mut s, "nope", Value::Null)["error"]["code"], -32601);
    }

    #[test]
    fn a_tool_call_without_a_connection_is_an_error_result() {
        let mut s = McpServer::default();
        let r = rpc(&mut s, "tools/call", json!({ "name": "taco_tree", "arguments": {} }));
        assert_eq!(r["result"]["isError"], true);
    }

    #[test]
    fn tools_reach_the_endpoint() {
        let server = Server::bind(&Config { addr: "127.0.0.1:0".into(), token: Some("tok".into()) }).unwrap();
        let addr = server.addr().to_string();
        std::thread::spawn(move || {
            let end = std::time::Instant::now() + Duration::from_secs(10);
            while std::time::Instant::now() < end {
                match server.try_next() {
                    Some(job) => {
                        let answer = match &job.request {
                            Request::Hello => Response::ok(
                                json!({ "program": "fake", "platform": "test", "width": 10, "height": 10 }),
                            ),
                            Request::Key { keys } => Response::ok(json!({ "keys": keys })),
                            _ => Response::err("unsupported"),
                        };
                        job.respond(answer);
                    }
                    None => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        let mut s = McpServer::default();
        let r =
            rpc(&mut s, "tools/call", json!({ "name": "taco_connect", "arguments": { "addr": addr, "token": "tok" } }));
        assert_eq!(r["result"]["isError"], false, "{r}");
        let r = rpc(&mut s, "tools/call", json!({ "name": "taco_key", "arguments": { "keys": "ctrl-s" } }));
        assert_eq!(r["result"]["content"][0]["text"], "pressed ctrl-s");
    }
}
