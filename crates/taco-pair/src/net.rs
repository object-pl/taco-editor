//! The pairing exchange over iroh: through a relay, or directly when the network lets the two
//! devices see each other. It carries the same sealed frames as the TCP path of [`crate::pair`],
//! so the introducer answers both with one [`Exchange`](crate::pair) and the checks are the same.
//!
//! The introducer's endpoint lives only while the code is shown. It has a key of its own, made for
//! this one code, and not the device key: the device's node may be running on the same relay, and a
//! relay keeps one client per key. The code names this key (`node=`), the relay (`relay=`) and the
//! IP addresses of the endpoint (`addr=`). The joining device dials it from an endpoint with a
//! throwaway key as well; who it is is said by the join request it signs, inside the sealed frame.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use iroh::endpoint::QuicTransportConfig;
use taco_identity::{DeviceId, DeviceKey, PairingOffer};
use taco_net::{
    Auto, Handler, Membership, NetConfig, NetError, Node, Paths, PeerAddr, RelayChoice, RelayOnly, Transport,
};

use crate::pair::{Exchange, NetPaths};

/// The ALPN of the sealed pairing exchange. `taco/pair/1` is the unsealed exchange of
/// `taco_net::join`, which `taco-node` serves to browsers.
pub const SEALED_PAIR_ALPN: &[u8] = b"taco/pair-sealed/1";

/// The hint that names the endpoint of the code.
pub const NODE_HINT: &str = "node=";

/// How long the introducer waits for its IP addresses before it writes the code.
const ADDR_WAIT: Duration = Duration::from_secs(1);
/// How long the endpoint stays up after a device joined, so that the answer reaches it.
const FLUSH_WAIT: Duration = Duration::from_secs(3);
/// How long closing an endpoint may take.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// At most this many IP addresses go into the code; the relay is the path that has to work.
const MAX_ADDRS: usize = 4;
/// Keep-alive of a pairing connection: well under the idle limit of QUIC (30 s by default), so the
/// wait for the person at the introducer (up to `REPLACE_WAIT`, 60 s) does not end the connection.
pub const KEEP_ALIVE: Duration = Duration::from_secs(1);

impl NetPaths {
    /// The relay choice of the setting; `None` is the default, `public`.
    fn choice(&self) -> io::Result<RelayChoice> {
        match &self.relay {
            Some(text) => RelayChoice::parse(text).map_err(|e| io::Error::other(format!("relay setting: {e}"))),
            None => Ok(RelayChoice::Public),
        }
    }

    fn config(&self, relay: RelayChoice) -> NetConfig {
        let paths = if self.relay_only { Paths::RelayOnly } else { Paths::Auto };
        NetConfig::default().with_relay(relay).with_paths(paths)
    }

    async fn bind(&self, key: &DeviceKey, config: &NetConfig) -> Result<Node, NetError> {
        let customize = self.endpoint;
        // The introducer may wait for a person (replace an earlier device?) with nothing else on
        // the connection; keep-alives every second keep it open whatever the idle limit.
        let mut quic =
            QuicTransportConfig::builder().keep_alive_interval(KEEP_ALIVE).default_path_keep_alive_interval(KEEP_ALIVE);
        if let Some(idle) = self.idle_timeout {
            quic = quic.max_idle_timeout(idle.try_into().ok());
        }
        let quic = quic.build();
        Node::bind_with(key, config, move |b| {
            let b = b.transport_config(quic);
            match customize {
                Some(change) => change(b),
                None => b,
            }
        })
        .await
    }
}

fn runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()
}

/// Introducer endpoints that run now (bound and not yet closed), in this process.
static LIVE: AtomicUsize = AtomicUsize::new(0);

/// How many introducer endpoints run in this process: a closed pairing window leaves none behind.
pub fn live_endpoints() -> usize {
    LIVE.load(Ordering::SeqCst)
}

/// Counts one running endpoint while it lives.
struct Live;

impl Live {
    fn new() -> Self {
        LIVE.fetch_add(1, Ordering::SeqCst);
        Live
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The introducer's endpoint for one code.
pub(crate) struct HostNet {
    hints: Vec<String>,
    exchange: Arc<OnceLock<Arc<Exchange>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl HostNet {
    /// Starts the endpoint and returns once its address is known. It answers nothing until
    /// [`serve`](Self::serve) gives it the exchange, and closes when `stop` is set, when the code
    /// expired or after a device joined.
    pub(crate) fn bind(paths: &NetPaths, stop: Arc<AtomicBool>) -> io::Result<HostNet> {
        let choice = paths.choice()?;
        let config = paths.config(choice.clone());
        let paths = paths.clone();
        let exchange: Arc<OnceLock<Arc<Exchange>>> = Arc::new(OnceLock::new());
        let (tx, rx) = mpsc::channel::<io::Result<Vec<String>>>();
        let thread = {
            let (exchange, stop) = (exchange.clone(), stop.clone());
            std::thread::Builder::new().name("taco-pair-net".into()).spawn(move || {
                let rt = match runtime() {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                rt.block_on(async move {
                    let key = DeviceKey::generate();
                    let node = match paths.bind(&key, &config).await {
                        Ok(node) => node,
                        Err(e) => {
                            let _ = tx.send(Err(io::Error::other(e.to_string())));
                            return;
                        }
                    };
                    let live = Live::new();
                    let _ = tx.send(Ok(code_hints(&node, &choice, paths.relay_only).await));
                    serve_until_done(&node, &exchange, &stop).await;
                    let _ = tokio::time::timeout(CLOSE_WAIT, node.close()).await;
                    drop(live);
                });
            })?
        };
        let mut host = HostNet { hints: Vec::new(), exchange, stop, thread: Some(thread) };
        // Dropping `host` on an error stops the thread and waits for it.
        host.hints = rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| io::Error::other("the endpoint did not start in time"))??;
        Ok(host)
    }

    /// What the code says about the endpoint.
    pub(crate) fn hints(&self) -> &[String] {
        &self.hints
    }

    /// Starts answering with `exchange`.
    pub(crate) fn serve(&self, exchange: Arc<Exchange>) {
        let _ = self.exchange.set(exchange);
    }
}

impl Drop for HostNet {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// `node=`, the relay and some IP addresses of the endpoint.
async fn code_hints(node: &Node, choice: &RelayChoice, relay_only: bool) -> Vec<String> {
    let mut addr = match choice.known_url() {
        // The relay is known: the code does not wait until the endpoint is attached to it.
        Some(url) => {
            let started = tokio::time::Instant::now();
            let mut now = node.current_addr(&PeerAddr::new(node.id()));
            while !relay_only && now.direct.is_empty() && started.elapsed() < ADDR_WAIT {
                tokio::time::sleep(Duration::from_millis(50)).await;
                now = node.current_addr(&PeerAddr::new(node.id()));
            }
            now.relay = Some(url);
            now
        }
        None => node.addr().await,
    };
    // Addresses of this network first; a code is read by a person's camera, so it stays short.
    addr.direct.sort_by_key(|a| (!a.is_ipv4(), a.ip().is_loopback()));
    addr.direct.truncate(MAX_ADDRS);
    let mut hints = vec![format!("{NODE_HINT}{}", node.id())];
    hints.extend(addr.to_hints());
    hints
}

async fn serve_until_done(node: &Node, slot: &OnceLock<Arc<Exchange>>, stop: &AtomicBool) {
    let exchange = loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if let Some(e) = slot.get() {
            break e.clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let membership = Membership::new(exchange.state_snapshot());
    let server = node.serve(membership).open_service(SEALED_PAIR_ALPN, Service(exchange.clone())).spawn();
    while exchange.open() {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if exchange.joined_here() {
        let started = tokio::time::Instant::now();
        while started.elapsed() < FLUSH_WAIT && !stop.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    drop(server);
}

struct Service(Arc<Exchange>);

impl Handler for Service {
    async fn handle(&self, _from: DeviceId, request: Vec<u8>) -> Result<Vec<u8>, NetError> {
        let exchange = self.0.clone();
        // `answer` may wait for the person at the introducer (replace an earlier entry?).
        let answer = tokio::task::spawn_blocking(move || exchange.open().then(|| exchange.answer(&request)).flatten())
            .await
            .ok()
            .flatten();
        answer.ok_or_else(|| NetError::Refused("not an answer to this pairing code".into()))
    }
}

/// The endpoint named by the code, if it names one.
pub(crate) fn endpoint_of(offer: &PairingOffer) -> Option<io::Result<PeerAddr>> {
    let hex = offer.hints.iter().find_map(|h| h.strip_prefix(NODE_HINT))?;
    Some(
        hex.parse::<DeviceId>()
            .map(|id| PeerAddr::from_hints(id, &offer.hints))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("the code names no valid endpoint: {e}"))),
    )
}

/// Sends `frame` to the endpoint `peer` and returns the sealed answer. The relay is the one in the
/// code, else the one of `paths`.
pub(crate) fn call(peer: &PeerAddr, paths: &NetPaths, frame: Vec<u8>, deadline: Duration) -> io::Result<Vec<u8>> {
    let relay = match &peer.relay {
        Some(url) => RelayChoice::Own(vec![url.clone()]),
        None => paths.choice()?,
    };
    let config = paths.config(relay);
    runtime()?.block_on(async {
        let node = paths.bind(&DeviceKey::generate(), &config).await.map_err(|e| io::Error::other(e.to_string()))?;
        let answer = if paths.relay_only {
            tokio::time::timeout(deadline, node.transport(SEALED_PAIR_ALPN, RelayOnly).call(peer, frame)).await
        } else {
            tokio::time::timeout(deadline, node.transport(SEALED_PAIR_ALPN, Auto).call(peer, frame)).await
        };
        let _ = tokio::time::timeout(CLOSE_WAIT, node.close()).await;
        match answer {
            Ok(Ok(bytes)) => Ok(bytes),
            Ok(Err(e)) => Err(io::Error::other(e.to_string())),
            Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "no answer in time")),
        }
    })
}
