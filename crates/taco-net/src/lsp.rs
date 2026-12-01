//! A language server on a node, for a device that cannot run one (spec 7.3, the tablet and the
//! browser): the service [`LSP_ALPN`] and the client side of it.
//!
//! The service carries the raw byte stream of the protocol, not single LSP messages, so the
//! client can hand a pair of `Read` and `Write` to any LSP client (`rustaco_lsp::Connection`
//! takes exactly that) and the node keeps full control of the messages (path rewriting,
//! answering `initialize` again for a server that is already running). The exchange is request
//! and response like every other service of the node, which makes reconnection simple:
//!
//! - `Open` names the project, the program and the client's workspace root, and answers with a
//!   session. Opening again with the same names attaches to the server that is already running.
//! - `Send` carries the bytes the client wrote, with the offset of the first byte in the
//!   client's stream. A repeated call (the answer was lost) is recognised by its offset.
//! - `Poll` asks for the bytes the server wrote after the offset the client has acknowledged,
//!   waiting up to `wait_ms` for some. The node drops what is acknowledged; asking again from
//!   the same offset gets the same bytes, so a lost answer loses nothing.
//! - `Close` ends the attachment; the node may keep the server for a while.
//!
//! The node side lives in `apps/taco-node` (`lsp_host`), because it needs worktrees and child
//! processes. [`RemoteLsp`] is the calling side.

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use taco_exec::SnapshotSource;
use tokio::runtime::Handle;
use tokio::sync::mpsc as async_mpsc;

use crate::error::{NetError, Result};
use crate::peers::PeerAddr;
use crate::transport::Transport;

/// The ALPN of this service.
pub const LSP_ALPN: &[u8] = b"taco/lsp/1";

/// What a client says when it opens a server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenSpec {
    /// The project's name, the key of the warm worktree on the node.
    pub project: String,
    /// The server to run, as the client's setting names it (`rust-analyzer`).
    pub program: String,
    pub args: Vec<String>,
    /// The client's workspace root as a `file://` URI and as its own path.
    pub client_uri: String,
    pub client_path: String,
    /// The snapshot (a commit id) the server should see, and where to fetch it from. Without
    /// one the node uses the worktree it has for the project, as it is.
    pub snapshot: Option<String>,
    pub source: Option<SnapshotSource>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum LspRequest {
    Open(OpenSpec),
    Send { session: u64, offset: u64, bytes: Vec<u8> },
    Poll { session: u64, acked: u64, wait_ms: u32 },
    Close { session: u64 },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum LspResponse {
    Opened {
        session: u64,
        /// The server was already running and this client attached to it.
        resumed: bool,
        /// The node's root of the project, as a URI (for the log).
        node_root: String,
    },
    /// The node has the client's bytes up to this offset.
    Received(u64),
    /// Bytes of the server's output starting at `offset`; `ended` says why the server is gone.
    Data {
        offset: u64,
        bytes: Vec<u8>,
        ended: Option<String>,
    },
    Closed,
}

pub fn encode_request(request: &LspRequest) -> Result<Vec<u8>> {
    postcard::to_stdvec(request).map_err(|_| NetError::Frame("lsp request does not encode"))
}

pub fn decode_request(bytes: &[u8]) -> Result<LspRequest> {
    postcard::from_bytes(bytes).map_err(|_| NetError::Frame("lsp request"))
}

pub fn encode_response(response: &LspResponse) -> Result<Vec<u8>> {
    postcard::to_stdvec(response).map_err(|_| NetError::Frame("lsp response does not encode"))
}

pub fn decode_response(bytes: &[u8]) -> Result<LspResponse> {
    postcard::from_bytes(bytes).map_err(|_| NetError::Frame("lsp response"))
}

/// The text of an error for the user. The node's own message arrives wrapped once by the
/// answer encoding and once more by `NetError::Remote`; the second wrapper says nothing.
fn plain(e: &NetError) -> String {
    const WRAPPER: &str = "the peer answered with an error: ";
    match e {
        NetError::Remote(message) => message.strip_prefix(WRAPPER).unwrap_or(message).to_owned(),
        other => other.to_string(),
    }
}

/// How long a `Poll` waits for output on the node before it answers with nothing.
const POLL_WAIT: Duration = Duration::from_millis(1500);

/// A client gives up on the session when the node has been unreachable this long.
const GIVE_UP: Duration = Duration::from_secs(45);

/// Largest piece of the client's stream sent in one call.
const SEND_CHUNK: usize = 256 * 1024;

/// What `RemoteLsp::open` came to: the ends of the byte stream and what the node said.
pub struct Opened {
    pub reader: RemoteReader,
    pub writer: RemoteWriter,
    pub resumed: bool,
    pub node_root: String,
}

/// Opens a server on a node and returns the two ends of its stream.
pub struct RemoteLsp;

impl RemoteLsp {
    /// Calls the node through `transport` (the service must be wrapped the same way on the
    /// node: compression and so on) and starts the two pumps on `runtime`. Blocks the calling
    /// thread until the node has answered `Open`, so call it from a thread that is not a
    /// worker of `runtime`.
    pub fn open<T: Transport + 'static>(
        runtime: Handle,
        transport: Arc<T>,
        peer: PeerAddr,
        spec: OpenSpec,
    ) -> io::Result<Opened> {
        let (opened_tx, opened_rx) = mpsc::channel();
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let (out_tx, out_rx) = async_mpsc::unbounded_channel::<Vec<u8>>();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let pump = Pump { transport, peer, stop: stop_rx };
        runtime.spawn(pump.run(spec, opened_tx, in_tx, out_rx));
        let (_, resumed, node_root) = opened_rx
            .recv_timeout(Duration::from_secs(60))
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the node did not open the language server"))?
            .map_err(io::Error::other)?;
        Ok(Opened {
            reader: RemoteReader { rx: in_rx, pending: Vec::new() },
            writer: RemoteWriter { tx: out_tx, _guard: Guard { stop: stop_tx } },
            resumed,
            node_root,
        })
    }
}

/// Held by the writer: when the client drops its end the pumps stop and say `Close` to the node.
/// The reader cannot be the holder, because the client's reader thread sits in `read` until the
/// pumps end it.
struct Guard {
    stop: tokio::sync::watch::Sender<bool>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

/// What the server wrote. `read` blocks until there are bytes and returns 0 when the session
/// has ended (the server exited, or the node stayed unreachable too long).
pub struct RemoteReader {
    rx: mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
}

impl Read for RemoteReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pending.is_empty() {
            match self.rx.recv() {
                Ok(bytes) => self.pending = bytes,
                Err(_) => return Ok(0),
            }
        }
        let n = buf.len().min(self.pending.len());
        buf[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }
}

/// What the client writes to the server. Writing never blocks on the network.
pub struct RemoteWriter {
    tx: async_mpsc::UnboundedSender<Vec<u8>>,
    _guard: Guard,
}

impl Write for RemoteWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tx
            .send(buf.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the language server session has ended"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Pump<T> {
    transport: Arc<T>,
    peer: PeerAddr,
    stop: tokio::sync::watch::Receiver<bool>,
}

impl<T: Transport + 'static> Pump<T> {
    async fn call(&self, request: &LspRequest) -> Result<LspResponse> {
        decode_response(&self.transport.call(&self.peer, encode_request(request)?).await?)
    }

    /// Repeats a call until it works, the node says no (an answer is final), the stop flag is
    /// set or the node has been unreachable for [`GIVE_UP`].
    async fn call_patiently(&self, request: &LspRequest) -> Result<LspResponse> {
        let started = Instant::now();
        let mut delay = Duration::from_millis(200);
        loop {
            match self.call(request).await {
                Ok(r) => return Ok(r),
                Err(e) if !e.is_retryable() => return Err(e),
                Err(e) if started.elapsed() > GIVE_UP => return Err(e),
                Err(_) => {
                    let mut stop = self.stop.clone();
                    tokio::select! {
                        () = tokio::time::sleep(delay) => {}
                        _ = stop.changed() => return Err(NetError::Io("stopped".into())),
                    }
                    delay = (delay * 2).min(Duration::from_secs(3));
                }
            }
        }
    }

    async fn run(
        self,
        spec: OpenSpec,
        opened: mpsc::Sender<std::result::Result<(u64, bool, String), String>>,
        input: mpsc::Sender<Vec<u8>>,
        mut output: async_mpsc::UnboundedReceiver<Vec<u8>>,
    ) {
        let session = match self.call_patiently(&LspRequest::Open(spec)).await {
            Ok(LspResponse::Opened { session, resumed, node_root }) => {
                let _ = opened.send(Ok((session, resumed, node_root)));
                session
            }
            Ok(_) => return drop(opened.send(Err("the node answered Open with something else".into()))),
            Err(e) => return drop(opened.send(Err(plain(&e)))),
        };
        let this = Arc::new(self);
        let polling = {
            let this = this.clone();
            tokio::spawn(async move {
                let mut acked = 0u64;
                loop {
                    let request = LspRequest::Poll { session, acked, wait_ms: POLL_WAIT.as_millis() as u32 };
                    match this.call_patiently(&request).await {
                        Ok(LspResponse::Data { offset, bytes, ended }) => {
                            // A repeated answer starts before what is already handed on.
                            let skip = acked.saturating_sub(offset) as usize;
                            if offset <= acked && skip < bytes.len() {
                                acked += (bytes.len() - skip) as u64;
                                if input.send(bytes[skip..].to_vec()).is_err() {
                                    break;
                                }
                            }
                            if ended.is_some() {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
                // Dropping `input` ends the reader.
            })
        };
        let mut offset = 0u64;
        let mut stop = this.stop.clone();
        loop {
            tokio::select! {
                chunk = output.recv() => {
                    // The writer is gone: the client has let go of the session.
                    let Some(mut bytes) = chunk else { break };
                    while bytes.len() < SEND_CHUNK
                        && let Ok(more) = output.try_recv()
                    {
                        bytes.extend_from_slice(&more);
                    }
                    for piece in bytes.chunks(SEND_CHUNK) {
                        let request = LspRequest::Send { session, offset, bytes: piece.to_vec() };
                        match this.call_patiently(&request).await {
                            Ok(LspResponse::Received(_)) => offset += piece.len() as u64,
                            _ => {
                                polling.abort();
                                return;
                            }
                        }
                    }
                }
                _ = stop.changed() => break,
            }
        }
        polling.abort();
        let _ = tokio::time::timeout(Duration::from_secs(2), this.call(&LspRequest::Close { session })).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nodes_message_is_shown_once() {
        let wrapped = NetError::Remote("the peer answered with an error: cannot start `x`".into());
        assert_eq!(plain(&wrapped), "cannot start `x`");
        assert_eq!(plain(&NetError::Io("link".into())), "connection failed: link");
    }

    #[test]
    fn requests_and_responses_round_trip() {
        let spec = OpenSpec {
            project: "p".into(),
            program: "rust-analyzer".into(),
            args: vec![],
            client_uri: "file:///C:/p".into(),
            client_path: "C:\\p".into(),
            snapshot: Some("abc1234".into()),
            source: None,
        };
        for r in [
            LspRequest::Open(spec),
            LspRequest::Send { session: 3, offset: 9, bytes: vec![1, 2] },
            LspRequest::Poll { session: 3, acked: 5, wait_ms: 100 },
            LspRequest::Close { session: 3 },
        ] {
            let again = decode_request(&encode_request(&r).unwrap()).unwrap();
            assert_eq!(format!("{r:?}"), format!("{again:?}"));
        }
        let data = LspResponse::Data { offset: 4, bytes: vec![7], ended: Some("exit 1".into()) };
        assert_eq!(format!("{data:?}"), format!("{:?}", decode_response(&encode_response(&data).unwrap()).unwrap()));
        assert!(decode_request(&[0xff, 0xff, 0xff]).is_err());
    }
}
