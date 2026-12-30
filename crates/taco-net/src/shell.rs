//! An interactive shell on another node, for a device that has no PTY of its own (the tablet, the
//! browser) or that wants a terminal on another machine: the service [`SHELL_ALPN`] and the
//! calling side of it.
//!
//! The exchange is request and response like every other service of the node, and it follows the
//! language server service (`crate::lsp`) so that a lost answer loses nothing:
//!
//! - `Open` carries the size of the terminal and the name of the project the shell is for. The
//!   client names no program and no folder: the node starts the user's shell of that machine in
//!   the worktree it keeps for the project, or in the home folder, and answers with a session.
//! - `Send` carries the bytes the person typed, with the offset of the first byte in the stream
//!   of the client. A repeated call is recognised by its offset.
//! - `Poll` asks for the bytes the shell wrote after the offset the client has acknowledged,
//!   waiting up to `wait_ms` for some, and says how the shell ended.
//! - `Resize` tells the PTY the size of the panel.
//! - `Close` ends the shell.
//!
//! The node side lives in `apps/taco-node` (`shell_host`). [`RemoteShell`] is the calling side.

use std::io;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::sync::mpsc as async_mpsc;

use crate::error::{NetError, Result};
use crate::peers::PeerAddr;
use crate::transport::Transport;

/// The ALPN of this service.
pub const SHELL_ALPN: &[u8] = b"taco/shell/1";

/// What a client says when it opens a shell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenSpec {
    /// The project the shell is for; empty for none. The node starts in its worktree of the
    /// project when it has one, else in the home folder.
    pub project: String,
    pub rows: u16,
    pub cols: u16,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ShellRequest {
    Open(OpenSpec),
    Send { session: u64, offset: u64, bytes: Vec<u8> },
    Poll { session: u64, acked: u64, wait_ms: u32 },
    Resize { session: u64, rows: u16, cols: u16 },
    Close { session: u64 },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ShellResponse {
    Opened {
        session: u64,
        /// The folder the shell started in, as the node names it.
        cwd: String,
        /// The program the node started.
        shell: String,
    },
    /// The node has the client's bytes up to this offset.
    Received(u64),
    /// Bytes of the shell's output starting at `offset`; `exit` is the exit code once the shell
    /// has ended and everything it wrote was delivered.
    Data {
        offset: u64,
        bytes: Vec<u8>,
        exit: Option<i32>,
    },
    Resized,
    Closed,
}

pub fn encode_request(request: &ShellRequest) -> Result<Vec<u8>> {
    postcard::to_stdvec(request).map_err(|_| NetError::Frame("shell request does not encode"))
}

pub fn decode_request(bytes: &[u8]) -> Result<ShellRequest> {
    postcard::from_bytes(bytes).map_err(|_| NetError::Frame("shell request"))
}

pub fn encode_response(response: &ShellResponse) -> Result<Vec<u8>> {
    postcard::to_stdvec(response).map_err(|_| NetError::Frame("shell response does not encode"))
}

pub fn decode_response(bytes: &[u8]) -> Result<ShellResponse> {
    postcard::from_bytes(bytes).map_err(|_| NetError::Frame("shell response"))
}

/// The node's own message arrives wrapped once by the answer encoding and once more by
/// `NetError::Remote`; the second wrapper says nothing.
fn plain(e: &NetError) -> String {
    const WRAPPER: &str = "the peer answered with an error: ";
    match e {
        NetError::Remote(message) => message.strip_prefix(WRAPPER).unwrap_or(message).to_owned(),
        other => other.to_string(),
    }
}

/// How long a `Poll` waits for output on the node before it answers with nothing. A poll answers
/// at once when there is output, so this only bounds the idle round trips.
const POLL_WAIT: Duration = Duration::from_millis(1500);

/// A client gives up on the shell when the node has been unreachable this long.
const GIVE_UP: Duration = Duration::from_secs(45);

/// Largest piece of the client's stream sent in one call.
const SEND_CHUNK: usize = 64 * 1024;

/// What the remote shell tells the client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellEvent {
    /// Terminal output as the shell wrote it.
    Output(Vec<u8>),
    /// The shell ended with this exit code. Always the last event of a shell that ended.
    Exit(i32),
    /// The link to the node was lost for good. Always the last event.
    Lost(String),
}

enum Input {
    Bytes(Vec<u8>),
    Resize(u16, u16),
}

/// Held by the client: when it is dropped the pumps stop and say `Close` to the node, which
/// ends the shell.
struct Guard {
    stop: tokio::sync::watch::Sender<bool>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

/// A shell on another node, as the calling side sees it. Every method returns at once.
pub struct RemoteShell {
    events: mpsc::Receiver<ShellEvent>,
    input: async_mpsc::UnboundedSender<Input>,
    _guard: Guard,
    /// The folder the shell started in, as the node names it.
    pub cwd: String,
    /// The program the node started.
    pub shell: String,
}

impl RemoteShell {
    /// Calls the node through `transport` (the service must be wrapped the same way on the node)
    /// and starts the pumps on `runtime`. Blocks the calling thread until the node has answered
    /// `Open`, so call it from a thread that is not a worker of `runtime`. A node that refuses
    /// gives its reason as the error.
    pub fn open<T: Transport + 'static>(
        runtime: Handle,
        transport: Arc<T>,
        peer: PeerAddr,
        spec: OpenSpec,
    ) -> io::Result<RemoteShell> {
        let (opened_tx, opened_rx) = mpsc::channel();
        let (events_tx, events_rx) = mpsc::channel::<ShellEvent>();
        let (input_tx, input_rx) = async_mpsc::unbounded_channel::<Input>();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let pump = Pump { transport, peer, stop: stop_rx };
        runtime.spawn(pump.run(spec, opened_tx, events_tx, input_rx));
        let (cwd, shell) = opened_rx
            .recv_timeout(Duration::from_secs(60))
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the node did not open the shell"))?
            .map_err(io::Error::other)?;
        Ok(RemoteShell { events: events_rx, input: input_tx, _guard: Guard { stop: stop_tx }, cwd, shell })
    }

    /// Sends what the person typed.
    pub fn write(&self, bytes: &[u8]) -> io::Result<()> {
        self.input
            .send(Input::Bytes(bytes.to_vec()))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the shell has ended"))
    }

    /// Tells the node the new size of the terminal.
    pub fn resize(&self, rows: u16, cols: u16) -> io::Result<()> {
        self.input
            .send(Input::Resize(rows, cols))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the shell has ended"))
    }

    /// The next event, waiting at most `timeout`. When the pumps are gone without a word (the node of
    /// this device stopped), the event is `Lost`.
    pub fn poll(&self, timeout: Duration) -> Option<ShellEvent> {
        let next = if timeout.is_zero() {
            self.events.try_recv().map_err(|e| matches!(e, mpsc::TryRecvError::Disconnected))
        } else {
            self.events.recv_timeout(timeout).map_err(|e| matches!(e, mpsc::RecvTimeoutError::Disconnected))
        };
        match next {
            Ok(event) => Some(event),
            Err(false) => None,
            Err(true) => Some(ShellEvent::Lost("the node of this device stopped".to_owned())),
        }
    }
}

struct Pump<T> {
    transport: Arc<T>,
    peer: PeerAddr,
    stop: tokio::sync::watch::Receiver<bool>,
}

impl<T: Transport + 'static> Pump<T> {
    async fn call(&self, request: &ShellRequest) -> Result<ShellResponse> {
        decode_response(&self.transport.call(&self.peer, encode_request(request)?).await?)
    }

    /// Repeats a call until it works, the node says no (an answer is final), the stop flag is set
    /// or the node has been unreachable for [`GIVE_UP`].
    async fn call_patiently(&self, request: &ShellRequest) -> Result<ShellResponse> {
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
        opened: mpsc::Sender<std::result::Result<(String, String), String>>,
        events: mpsc::Sender<ShellEvent>,
        mut input: async_mpsc::UnboundedReceiver<Input>,
    ) {
        let session = match self.call_patiently(&ShellRequest::Open(spec)).await {
            Ok(ShellResponse::Opened { session, cwd, shell }) => {
                let _ = opened.send(Ok((cwd, shell)));
                session
            }
            Ok(_) => return drop(opened.send(Err("the node answered Open with something else".into()))),
            Err(e) => return drop(opened.send(Err(plain(&e)))),
        };
        let this = Arc::new(self);
        let polling = {
            let this = this.clone();
            let events = events.clone();
            tokio::spawn(async move {
                let mut acked = 0u64;
                loop {
                    let request = ShellRequest::Poll { session, acked, wait_ms: POLL_WAIT.as_millis() as u32 };
                    match this.call_patiently(&request).await {
                        Ok(ShellResponse::Data { offset, bytes, exit }) => {
                            // A repeated answer starts before what is already handed on.
                            let skip = acked.saturating_sub(offset) as usize;
                            if offset <= acked && skip < bytes.len() {
                                acked += (bytes.len() - skip) as u64;
                                if events.send(ShellEvent::Output(bytes[skip..].to_vec())).is_err() {
                                    break;
                                }
                            }
                            if let Some(code) = exit {
                                let _ = events.send(ShellEvent::Exit(code));
                                break;
                            }
                        }
                        Ok(_) => break,
                        Err(e) => {
                            let _ = events.send(ShellEvent::Lost(plain(&e)));
                            break;
                        }
                    }
                }
            })
        };
        let mut offset = 0u64;
        let mut stop = this.stop.clone();
        'pump: loop {
            tokio::select! {
                next = input.recv() => {
                    // The client let go of the shell.
                    let Some(next) = next else { break };
                    match next {
                        Input::Resize(rows, cols) => {
                            let _ = this.call_patiently(&ShellRequest::Resize { session, rows, cols }).await;
                        }
                        Input::Bytes(mut bytes) => {
                            // Typed bytes that wait behind a slow call go in the next one.
                            while bytes.len() < SEND_CHUNK
                                && let Ok(more) = input.try_recv()
                            {
                                match more {
                                    Input::Bytes(b) => bytes.extend_from_slice(&b),
                                    Input::Resize(rows, cols) => {
                                        // Bytes typed before the resize go first.
                                        if !send_bytes(&this, session, &mut offset, &bytes).await {
                                            break 'pump;
                                        }
                                        bytes.clear();
                                        let _ = this.call_patiently(&ShellRequest::Resize { session, rows, cols }).await;
                                    }
                                }
                            }
                            if !bytes.is_empty() && !send_bytes(&this, session, &mut offset, &bytes).await {
                                break 'pump;
                            }
                        }
                    }
                }
                _ = stop.changed() => break,
            }
        }
        polling.abort();
        let _ = tokio::time::timeout(Duration::from_secs(2), this.call(&ShellRequest::Close { session })).await;
    }
}

/// Sends bytes in pieces; false when the node did not take them.
async fn send_bytes<T: Transport + 'static>(pump: &Pump<T>, session: u64, offset: &mut u64, bytes: &[u8]) -> bool {
    for piece in bytes.chunks(SEND_CHUNK) {
        let request = ShellRequest::Send { session, offset: *offset, bytes: piece.to_vec() };
        match pump.call_patiently(&request).await {
            Ok(ShellResponse::Received(_)) => *offset += piece.len() as u64,
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_responses_round_trip() {
        for r in [
            ShellRequest::Open(OpenSpec { project: "demo".into(), rows: 24, cols: 80 }),
            ShellRequest::Send { session: 3, offset: 9, bytes: vec![1, 2] },
            ShellRequest::Poll { session: 3, acked: 5, wait_ms: 100 },
            ShellRequest::Resize { session: 3, rows: 30, cols: 100 },
            ShellRequest::Close { session: 3 },
        ] {
            let again = decode_request(&encode_request(&r).unwrap()).unwrap();
            assert_eq!(format!("{r:?}"), format!("{again:?}"));
        }
        let data = ShellResponse::Data { offset: 4, bytes: vec![7], exit: Some(3) };
        assert_eq!(format!("{data:?}"), format!("{:?}", decode_response(&encode_response(&data).unwrap()).unwrap()));
        assert!(decode_request(&[0xff, 0xff, 0xff]).is_err());
    }

    #[test]
    fn the_nodes_refusal_is_shown_once() {
        let wrapped = NetError::Remote("the peer answered with an error: this machine refuses shells".into());
        assert_eq!(plain(&wrapped), "this machine refuses shells");
    }
}
