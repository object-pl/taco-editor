//! A blocking client of the endpoint, for the remote driver of the acceptance tests and the MCP
//! bridge.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

use base64::Engine;

use crate::protocol::{ActionKind, Envelope, Hello, Request, Response, Screenshot, StatusLog, Target, TreeSnapshot};

#[derive(Debug)]
pub struct ClientError(pub String);

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ClientError {}

impl From<std::io::Error> for ClientError {
    fn from(e: std::io::Error) -> Self {
        ClientError(e.to_string())
    }
}

impl From<serde_json::Error> for ClientError {
    fn from(e: serde_json::Error) -> Self {
        ClientError(e.to_string())
    }
}

pub struct Client {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    token: String,
    next_id: u64,
}

impl Client {
    pub fn connect(addr: &str, token: &str) -> Result<Client, ClientError> {
        let stream = TcpStream::connect(addr)?;
        stream.set_read_timeout(Some(Duration::from_secs(45)))?;
        stream.set_nodelay(true)?;
        Ok(Client { reader: BufReader::new(stream.try_clone()?), writer: stream, token: token.to_owned(), next_id: 1 })
    }

    /// Sends a request and reads its answer, ok or not.
    pub fn request(&mut self, request: &Request) -> Result<Response, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut line = serde_json::to_string(&Envelope { token: self.token.clone(), id, request: request.clone() })?;
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        let mut answer = String::new();
        if self.reader.read_line(&mut answer)? == 0 {
            return Err(ClientError("the app closed the connection".into()));
        }
        let response: Response = serde_json::from_str(&answer)?;
        if response.id != id {
            return Err(ClientError(format!("answer {} to request {id}", response.id)));
        }
        Ok(response)
    }

    /// Like [`Client::request`], with a failed answer as an error.
    pub fn call(&mut self, request: &Request) -> Result<serde_json::Value, ClientError> {
        let r = self.request(request)?;
        if r.ok { Ok(r.result) } else { Err(ClientError(r.error.unwrap_or_else(|| "request failed".into()))) }
    }

    pub fn hello(&mut self) -> Result<Hello, ClientError> {
        Ok(serde_json::from_value(self.call(&Request::Hello)?)?)
    }

    pub fn tree(&mut self) -> Result<TreeSnapshot, ClientError> {
        Ok(serde_json::from_value(self.call(&Request::Tree)?)?)
    }

    pub fn act(&mut self, target: Target, kind: ActionKind) -> Result<(), ClientError> {
        self.call(&Request::Action { target, kind }).map(|_| ())
    }

    /// One move of a screen reader through the focused text field; see [`crate::reader`].
    pub fn traverse(
        &mut self,
        unit: crate::protocol::Unit,
        forward: bool,
        extend: bool,
    ) -> Result<crate::protocol::Traversal, ClientError> {
        Ok(serde_json::from_value(self.call(&Request::Traverse { unit, forward, extend })?)?)
    }

    pub fn key(&mut self, keys: &str) -> Result<(), ClientError> {
        self.call(&Request::Key { keys: keys.to_owned() }).map(|_| ())
    }

    pub fn text(&mut self, text: &str) -> Result<(), ClientError> {
        self.call(&Request::Text { text: text.to_owned() }).map(|_| ())
    }

    pub fn status(&mut self, since: u64) -> Result<StatusLog, ClientError> {
        Ok(serde_json::from_value(self.call(&Request::Status { since })?)?)
    }

    /// The PNG bytes of the current frame.
    pub fn screenshot(&mut self) -> Result<Vec<u8>, ClientError> {
        let shot: Screenshot = serde_json::from_value(self.call(&Request::Screenshot)?)?;
        base64::engine::general_purpose::STANDARD.decode(shot.png_base64).map_err(|e| ClientError(e.to_string()))
    }
}
