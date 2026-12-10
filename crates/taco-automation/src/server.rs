//! The socket side of the endpoint: accepts connections on the loopback interface, checks the
//! token of every request and hands the requests to the host through a channel. The host (the
//! UI thread) answers each [`Job`]; the socket threads never touch the UI.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use rand::RngCore;

use crate::protocol::{Envelope, Request, Response};

/// How long a connection waits for the host to answer one request.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// Where to listen and which token to require. `token: None` makes a random one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub addr: String,
    pub token: Option<String>,
}

impl Config {
    /// `TACO_AUTOMATION=127.0.0.1:port` turns the endpoint on; `TACO_AUTOMATION_TOKEN` fixes the
    /// token for a launcher that cannot read stderr. Without the first variable: `None`.
    pub fn from_env() -> Option<Config> {
        let addr = std::env::var("TACO_AUTOMATION").ok().filter(|a| !a.trim().is_empty())?;
        Some(Config { addr, token: std::env::var("TACO_AUTOMATION_TOKEN").ok().filter(|t| !t.is_empty()) })
    }
}

/// One request waiting for an answer.
pub struct Job {
    pub request: Request,
    reply: Sender<Response>,
}

impl Job {
    pub fn respond(self, response: Response) {
        // The connection may have given up; the answer is then not wanted.
        let _ = self.reply.send(response);
    }
}

pub struct Server {
    addr: SocketAddr,
    token: String,
    /// Whether the token came with the configuration (`TACO_AUTOMATION_TOKEN`, an intent extra),
    /// so the launcher knows it and [`Server::announce`] must not print it.
    token_given: bool,
    inbox: Receiver<Job>,
    /// Requests sent into `inbox` and not taken yet. The host reads it between frames to decide
    /// whether a frame is needed, without building one.
    waiting: Arc<AtomicUsize>,
}

#[derive(Debug)]
pub enum BindError {
    /// Only loopback addresses are accepted.
    NotLoopback(SocketAddr),
    Io(std::io::Error),
}

impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BindError::NotLoopback(a) => {
                write!(f, "{a} is not a loopback address; the automation endpoint listens on localhost only")
            }
            BindError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BindError {}

impl From<std::io::Error> for BindError {
    fn from(e: std::io::Error) -> Self {
        BindError::Io(e)
    }
}

/// 128 random bits as hex.
pub fn random_token() -> String {
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Compares without stopping at the first difference.
fn same_token(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().min(b.len()) {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

impl Server {
    /// Binds and starts accepting. Every resolved address must be a loopback one.
    pub fn bind(config: &Config) -> Result<Server, BindError> {
        let addrs: Vec<SocketAddr> = config.addr.to_socket_addrs()?.collect();
        let addr = *addrs.first().ok_or_else(|| BindError::Io(std::io::ErrorKind::AddrNotAvailable.into()))?;
        if let Some(bad) = addrs.iter().find(|a| !a.ip().is_loopback()) {
            return Err(BindError::NotLoopback(*bad));
        }
        let listener = TcpListener::bind(addr)?;
        let addr = listener.local_addr()?;
        let token_given = config.token.is_some();
        let token = config.token.clone().unwrap_or_else(random_token);
        let (tx, inbox) = mpsc::channel();
        let waiting = Arc::new(AtomicUsize::new(0));
        let accept_token = token.clone();
        let accept_waiting = waiting.clone();
        std::thread::Builder::new().name("taco-automation-accept".into()).spawn(move || {
            for stream in listener.incoming().flatten() {
                // Only the loopback interface reaches this socket, but check the peer anyway.
                if !stream.peer_addr().map(|p| p.ip().is_loopback()).unwrap_or(false) {
                    continue;
                }
                let (tx, token, waiting) = (tx.clone(), accept_token.clone(), accept_waiting.clone());
                let _ = std::thread::Builder::new()
                    .name("taco-automation-conn".into())
                    .spawn(move || serve(stream, &token, tx, &waiting));
            }
        })?;
        Ok(Server { addr, token, token_given, inbox, waiting })
    }

    /// The address actually bound (the port is known when 0 was asked for).
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// The next request, if one is waiting.
    pub fn try_next(&self) -> Option<Job> {
        let job = self.inbox.try_recv().ok()?;
        self.waiting.fetch_sub(1, Ordering::AcqRel);
        Some(job)
    }

    /// Whether a request is waiting, for the host loop to decide on a frame. Cheap: one atomic
    /// load, no frame and no channel access.
    pub fn has_waiting(&self) -> bool {
        self.waiting.load(Ordering::Acquire) > 0
    }

    /// The line the program writes to stderr and the log so a launcher can find the endpoint.
    /// It carries the token only when the endpoint made it: a token the launcher set
    /// (`TACO_AUTOMATION_TOKEN`) is known to it already and must not end up in a log.
    pub fn announce(&self) -> String {
        if self.token_given {
            format!("taco automation: listening on {} token=(from TACO_AUTOMATION_TOKEN)", self.addr)
        } else {
            format!("taco automation: listening on {} token={}", self.addr, self.token)
        }
    }
}

fn serve(stream: TcpStream, token: &str, jobs: Sender<Job>, waiting: &AtomicUsize) {
    let Ok(mut out) = stream.try_clone() else { return };
    let reader = BufReader::new(stream);
    for line in reader.lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let (id, response, close) = match serde_json::from_str::<Envelope>(&line) {
            Err(e) => (0, Response::err(format!("bad request: {e}")), false),
            Ok(env) if !same_token(&env.token, token) => (env.id, Response::err("bad token"), true),
            Ok(env) => {
                let (reply, wait) = mpsc::channel();
                // Counted before the send, so the host never sees a job in the channel with the
                // count still at zero.
                waiting.fetch_add(1, Ordering::AcqRel);
                if jobs.send(Job { request: env.request, reply }).is_err() {
                    waiting.fetch_sub(1, Ordering::AcqRel);
                    return;
                }
                let response = wait
                    .recv_timeout(ANSWER_TIMEOUT)
                    .unwrap_or_else(|_| Response::err("the app did not answer in time"));
                (env.id, response, false)
            }
        };
        let mut response = response;
        response.id = id;
        let Ok(mut text) = serde_json::to_string(&response) else { return };
        text.push('\n');
        if out.write_all(text.as_bytes()).is_err() || close {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Client;

    fn serve_in_background(server: Server) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while std::time::Instant::now() < deadline {
                if let Some(job) = server.try_next() {
                    let answer = match &job.request {
                        Request::Key { keys } => Response::ok(serde_json::json!({ "echo": keys })),
                        _ => Response::err("unsupported"),
                    };
                    job.respond(answer);
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        })
    }

    #[test]
    fn a_request_with_the_token_is_answered_and_one_without_is_not() {
        let server = Server::bind(&Config { addr: "127.0.0.1:0".into(), token: Some("secret".into()) }).unwrap();
        let addr = server.addr();
        let _host = serve_in_background(server);

        let mut good = Client::connect(&addr.to_string(), "secret").unwrap();
        let answer = good.request(&Request::Key { keys: "enter".into() }).unwrap();
        assert!(answer.ok);
        assert_eq!(answer.result["echo"], "enter");

        let mut bad = Client::connect(&addr.to_string(), "wrong").unwrap();
        let answer = bad.request(&Request::Key { keys: "enter".into() }).unwrap();
        assert!(!answer.ok);
        assert_eq!(answer.error.as_deref(), Some("bad token"));
        // The connection is closed after a bad token.
        assert!(bad.request(&Request::Key { keys: "enter".into() }).is_err());
    }

    #[test]
    fn the_announcement_prints_only_a_token_the_launcher_does_not_know() {
        let given =
            Server::bind(&Config { addr: "127.0.0.1:0".into(), token: Some("fake-launcher-token".into()) }).unwrap();
        let line = given.announce();
        assert!(!line.contains("fake-launcher-token"), "{line}");
        assert_eq!(line, format!("taco automation: listening on {} token=(from TACO_AUTOMATION_TOKEN)", given.addr()));

        let made = Server::bind(&Config { addr: "127.0.0.1:0".into(), token: None }).unwrap();
        assert_eq!(made.announce(), format!("taco automation: listening on {} token={}", made.addr(), made.token()));
    }

    #[test]
    fn only_loopback_addresses_bind() {
        let err = Server::bind(&Config { addr: "0.0.0.0:0".into(), token: None }).err().expect("refused");
        assert!(matches!(err, BindError::NotLoopback(_)), "{err}");
        assert!(Server::bind(&Config { addr: "127.0.0.1:0".into(), token: None }).is_ok());
    }

    #[test]
    fn tokens_are_random_and_compared_whole() {
        assert_ne!(random_token(), random_token());
        assert_eq!(random_token().len(), 32);
        assert!(same_token("abc", "abc"));
        assert!(!same_token("abc", "abd"));
        assert!(!same_token("abc", "abcd"));
    }
}
