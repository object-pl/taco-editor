//! JSON-RPC 2.0 as ACP uses it: one JSON object per line on the agent's stdin and stdout.
//!
//! [`Connection`] owns the writing side and a reader thread. Everything the agent sends arrives
//! on one channel, so the owner handles messages in one place and in order.

use std::collections::VecDeque;
use std::io::{BufRead, Read, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::error::{AgentError, Result};

/// A line longer than this ends the connection. A hostile or broken agent cannot make Taco
/// buffer without limit.
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: Value,
        result: std::result::Result<Value, RpcError>,
    },
    /// The agent closed its stdout or sent a line that cannot be read at all.
    Closed(String),
}

/// Reads one line into `buf`. `Ok(false)` on end of input.
fn read_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> std::io::Result<bool> {
    buf.clear();
    let n = reader.take(MAX_LINE_BYTES as u64 + 1).read_until(b'\n', buf)?;
    if n == 0 {
        return Ok(false);
    }
    if buf.len() > MAX_LINE_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "line too long"));
    }
    Ok(true)
}

/// Decodes one line. Returns `None` for an empty line and `Err` for something that is not a
/// JSON-RPC message.
pub fn decode(line: &str) -> std::result::Result<Option<Message>, String> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let value: Value = serde_json::from_str(line).map_err(|e| format!("not JSON: {e}"))?;
    let obj = value.as_object().ok_or("not an object")?;
    let method = obj.get("method").and_then(Value::as_str);
    let id = obj.get("id").filter(|v| !v.is_null()).cloned();
    let params = obj.get("params").cloned().unwrap_or(Value::Null);
    match (method, id) {
        (Some(m), Some(id)) => Ok(Some(Message::Request { id, method: m.to_owned(), params })),
        (Some(m), None) => Ok(Some(Message::Notification { method: m.to_owned(), params })),
        (None, Some(id)) => {
            if let Some(err) = obj.get("error") {
                let code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
                let message = err.get("message").and_then(Value::as_str).unwrap_or("").to_owned();
                Ok(Some(Message::Response { id, result: Err(RpcError { code, message }) }))
            } else {
                Ok(Some(Message::Response { id, result: Ok(obj.get("result").cloned().unwrap_or(Value::Null)) }))
            }
        }
        (None, None) => Err("neither a method nor an id".into()),
    }
}

pub struct Connection {
    writer: Box<dyn Write + Send>,
    incoming: Receiver<Message>,
    stash: VecDeque<Message>,
    next_id: u64,
    closed: bool,
}

impl Connection {
    pub fn new(reader: impl Read + Send + 'static, writer: impl Write + Send + 'static) -> Self {
        let (tx, incoming) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = std::io::BufReader::new(reader);
            let mut buf = Vec::new();
            loop {
                match read_line(&mut reader, &mut buf) {
                    Ok(true) => match decode(&String::from_utf8_lossy(&buf)) {
                        Ok(Some(message)) => {
                            if tx.send(message).is_err() {
                                return;
                            }
                        }
                        Ok(None) => {}
                        // Some agents print a banner on stdout. One bad line is not the end.
                        Err(why) => tracing::warn!("ignoring a line from the agent: {why}"),
                    },
                    Ok(false) => {
                        let _ = tx.send(Message::Closed("agent closed its output".into()));
                        return;
                    }
                    Err(e) => {
                        let _ = tx.send(Message::Closed(e.to_string()));
                        return;
                    }
                }
            }
        });
        Self { writer: Box::new(writer), incoming, stash: VecDeque::new(), next_id: 1, closed: false }
    }

    fn send(&mut self, value: &Value) -> Result<()> {
        let mut line = serde_json::to_vec(value).map_err(|e| AgentError::Protocol(e.to_string()))?;
        line.push(b'\n');
        self.writer.write_all(&line)?;
        self.writer.flush()?;
        Ok(())
    }

    /// Sends a request and returns its id. The response arrives as [`Message::Response`].
    pub fn request(&mut self, method: &str, params: Value) -> Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        Ok(id)
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    /// Closes the agent's input, which a well-behaved agent takes as the end of the session.
    pub fn close_writer(&mut self) {
        self.writer = Box::new(std::io::sink());
    }

    pub fn respond(&mut self, id: &Value, result: Value) -> Result<()> {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    pub fn respond_error(&mut self, id: &Value, code: i64, message: &str) -> Result<()> {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
    }

    fn recv_channel(&mut self, timeout: Duration) -> Option<Message> {
        if self.closed {
            return Some(Message::Closed("connection closed".into()));
        }
        match self.incoming.recv_timeout(timeout) {
            Ok(m) => {
                if matches!(m, Message::Closed(_)) {
                    self.closed = true;
                }
                Some(m)
            }
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                self.closed = true;
                Some(Message::Closed("reader stopped".into()))
            }
        }
    }

    /// The next message, waiting up to `timeout`. After [`Message::Closed`] it keeps answering
    /// with `Closed`.
    /// The notifications with `method` that arrived during a [`Connection::call`] and wait for `recv`.
    pub fn stashed_notifications(&self, method: &str) -> usize {
        self.stash.iter().filter(|m| matches!(m, Message::Notification { method: got, .. } if got == method)).count()
    }

    pub fn recv(&mut self, timeout: Duration) -> Option<Message> {
        match self.stash.pop_front() {
            Some(m) => Some(m),
            None => self.recv_channel(timeout),
        }
    }

    /// Drops stashed notifications with `method` (used when `session/load` replays history that the
    /// host already restored from disk).
    pub fn discard_stashed_notifications(&mut self, method: &str) {
        self.stash.retain(|m| !matches!(m, Message::Notification { method: got, .. } if got == method));
    }

    /// Sends a request and waits for its answer. Other messages that arrive meanwhile are kept
    /// and returned by later calls to [`recv`](Self::recv), in order.
    pub fn call(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = Value::from(self.request(method, params)?);
        let deadline = Instant::now() + timeout;
        let mut kept = Vec::new();
        let outcome = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Err(AgentError::Timeout(method.to_owned()));
            }
            match self.recv_channel(left) {
                None => break Err(AgentError::Timeout(method.to_owned())),
                Some(Message::Response { id: got, result }) if got == id => {
                    break result.map_err(|e| AgentError::Rpc {
                        method: method.to_owned(),
                        code: e.code,
                        message: e.message,
                    });
                }
                Some(Message::Closed(why)) => break Err(AgentError::Exited(why)),
                Some(other) => kept.push(other),
            }
        };
        self.stash.extend(kept);
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn connection(input: &str) -> Connection {
        Connection::new(Cursor::new(input.as_bytes().to_vec()), Sink::default())
    }

    #[test]
    fn the_four_kinds_decode() {
        assert!(matches!(
            decode(r#"{"jsonrpc":"2.0","id":3,"method":"a","params":{}}"#),
            Ok(Some(Message::Request { .. }))
        ));
        assert!(matches!(decode(r#"{"method":"a"}"#), Ok(Some(Message::Notification { .. }))));
        assert_eq!(
            decode(r#"{"id":"x","result":{"k":1}}"#).unwrap(),
            Some(Message::Response { id: json!("x"), result: Ok(json!({"k": 1})) })
        );
        assert_eq!(
            decode(r#"{"id":1,"error":{"code":-32601,"message":"no"}}"#).unwrap(),
            Some(Message::Response { id: json!(1), result: Err(RpcError { code: -32601, message: "no".into() }) })
        );
        assert_eq!(decode("  ").unwrap(), None);
        assert!(decode("hello").is_err());
        assert!(decode("[1]").is_err());
        assert!(decode(r#"{"x":1}"#).is_err());
    }

    #[test]
    fn requests_are_numbered_and_written_as_lines() {
        let sink = Sink::default();
        let mut c = Connection::new(Cursor::new(Vec::new()), sink.clone());
        assert_eq!(c.request("a", json!({})).unwrap(), 1);
        assert_eq!(c.request("b", json!(null)).unwrap(), 2);
        c.notify("n", json!({"x": 1})).unwrap();
        let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[1].contains("\"id\":2"));
        assert!(!lines[2].contains("\"id\""));
    }

    #[test]
    fn garbage_lines_are_skipped_and_the_end_is_reported() {
        let mut c = connection("banner\n{\"method\":\"a\"}\n\n{\"method\":\"b\"}\n");
        let t = Duration::from_secs(5);
        assert!(matches!(c.recv(t), Some(Message::Notification { method, .. }) if method == "a"));
        assert!(matches!(c.recv(t), Some(Message::Notification { method, .. }) if method == "b"));
        assert!(matches!(c.recv(t), Some(Message::Closed(_))));
        assert!(matches!(c.recv(t), Some(Message::Closed(_))));
    }

    #[test]
    fn call_keeps_other_messages_in_order() {
        let mut c =
            connection("{\"method\":\"first\"}\n{\"method\":\"second\"}\n{\"id\":1,\"result\":{\"ok\":true}}\n");
        let result = c.call("ask", json!({}), Duration::from_secs(5)).unwrap();
        assert_eq!(result, json!({"ok": true}));
        let t = Duration::from_secs(5);
        assert!(matches!(c.recv(t), Some(Message::Notification { method, .. }) if method == "first"));
        assert!(matches!(c.recv(t), Some(Message::Notification { method, .. }) if method == "second"));
    }

    #[test]
    fn two_calls_keep_stashed_messages_in_arrival_order() {
        let input = concat!(
            "{\"method\":\"first\"}\n",
            "{\"method\":\"second\"}\n",
            "{\"id\":1,\"result\":{\"step\":1}}\n",
            "{\"method\":\"third\"}\n",
            "{\"method\":\"fourth\"}\n",
            "{\"id\":2,\"result\":{\"step\":2}}\n",
        );
        let mut c = connection(input);
        let t = Duration::from_secs(5);
        assert_eq!(c.call("one", json!({}), t).unwrap(), json!({"step": 1}));
        assert_eq!(c.call("two", json!({}), t).unwrap(), json!({"step": 2}));
        for expected in ["first", "second", "third", "fourth"] {
            assert!(matches!(c.recv(t), Some(Message::Notification { method, .. }) if method == expected));
        }
    }

    #[test]
    fn call_reports_an_error_response_and_a_closed_agent() {
        let mut c = connection("{\"id\":1,\"error\":{\"code\":-32000,\"message\":\"boom\"}}\n");
        let err = c.call("ask", json!({}), Duration::from_secs(5)).unwrap_err();
        assert!(matches!(err, AgentError::Rpc { code: -32000, .. }));
        let err = c.call("again", json!({}), Duration::from_secs(5)).unwrap_err();
        assert!(matches!(err, AgentError::Exited(_)));
    }

    #[test]
    fn an_endless_line_ends_the_connection() {
        let mut big = vec![b'x'; MAX_LINE_BYTES + 10];
        big.push(b'\n');
        let mut c = Connection::new(Cursor::new(big), Sink::default());
        assert!(matches!(c.recv(Duration::from_secs(10)), Some(Message::Closed(why)) if why.contains("too long")));
    }
}
