//! One WebSocket to a browser, speaking the JSON of both protocols: Chrome DevTools Protocol
//! (`{"id","method","params","sessionId"}` answered by `{"id","result"}` or `{"id","error":{..}}`)
//! and WebDriver BiDi (`{"id","method","params"}` answered by `{"type":"success","id","result"}` or
//! `{"type":"error","id","error","message"}`). Messages without an `id` are events and are kept
//! until somebody asks for them.

use std::net::TcpStream;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

pub struct Conn {
    ws: WebSocket<TcpStream>,
    next: u64,
    /// Events that arrived while waiting for something else, oldest first.
    pub events: Vec<Value>,
}

impl Conn {
    /// Connects to `ws://127.0.0.1:<port><path>`.
    pub fn connect(port: u16, path: &str) -> Result<Conn, String> {
        let stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
        stream.set_nodelay(true).ok();
        let request = format!("ws://127.0.0.1:{port}{path}").into_client_request().map_err(|e| e.to_string())?;
        let (ws, _) = tungstenite::client(request, stream).map_err(|e| e.to_string())?;
        Ok(Conn { ws, next: 1, events: Vec::new() })
    }

    /// Reads one message, waiting at most `timeout`. `Ok(None)` when nothing came.
    fn read_one(&mut self, timeout: Duration) -> Result<Option<Value>, String> {
        self.ws.get_ref().set_read_timeout(Some(timeout.max(Duration::from_millis(1)))).map_err(|e| e.to_string())?;
        match self.ws.read() {
            Ok(Message::Text(text)) => {
                serde_json::from_str(text.as_str()).map(Some).map_err(|e| format!("not JSON from the browser: {e}"))
            }
            Ok(Message::Close(_)) => Err("the browser closed the connection".into()),
            Ok(_) => Ok(None),
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
            {
                Ok(None)
            }
            Err(e) => Err(format!("the connection to the browser failed: {e}")),
        }
    }

    /// Sends a command and waits for its answer; events that come first are kept.
    pub fn call(&mut self, method: &str, params: Value, session: Option<&str>) -> Result<Value, String> {
        let id = self.next;
        self.next += 1;
        let mut request = json!({"id": id, "method": method, "params": params});
        if let Some(s) = session {
            request["sessionId"] = json!(s);
        }
        self.ws.send(Message::text(request.to_string())).map_err(|e| format!("{method}: {e}"))?;
        let end = Instant::now() + Duration::from_secs(120);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("{method}: no answer within 120 s"));
            }
            let Some(message) = self.read_one(left.min(Duration::from_secs(1)))? else { continue };
            if message["id"].as_u64() == Some(id) {
                if let Some(error) = message.get("error") {
                    let text = error["message"].as_str().or_else(|| message["message"].as_str()).unwrap_or("");
                    return Err(format!("{method}: {error} {text}"));
                }
                return Ok(message["result"].clone());
            }
            if message.get("id").is_none() {
                self.events.push(message);
            }
        }
    }

    /// Takes the first event for which `pick` returns something; reads for at most `timeout`.
    pub fn wait_event<T>(&mut self, timeout: Duration, mut pick: impl FnMut(&Value) -> Option<T>) -> Option<T> {
        let end = Instant::now() + timeout;
        let mut seen = 0;
        loop {
            while seen < self.events.len() {
                if let Some(found) = pick(&self.events[seen]) {
                    self.events.remove(seen);
                    return Some(found);
                }
                seen += 1;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            match self.read_one(left.min(Duration::from_millis(200))) {
                Ok(Some(m)) if m.get("id").is_none() => self.events.push(m),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
    }

    /// Reads what the browser has sent already, so `events` is current.
    pub fn drain(&mut self) {
        while let Ok(Some(m)) = self.read_one(Duration::from_millis(5)) {
            if m.get("id").is_none() {
                self.events.push(m);
            }
        }
    }
}
