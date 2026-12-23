//! The iroh side: an endpoint addressed by device key, the calling transport and the server.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{Builder, Connection, ConnectionError, presets};
use iroh::{Endpoint, SecretKey};
use taco_identity::{DeviceId, DeviceKey};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::access::Membership;
use crate::config::{NetConfig, RelayChoice};
use crate::error::{BACKGROUND_REASON, CLOSE_BACKGROUND, CLOSE_REFUSED, NetError, Result};
use crate::peers::PeerAddr;
use crate::presence::{Away, Dials, IDLE_CLOSE};
use crate::strategy::{PathStrategy, Paths};
use crate::transport::{DynHandler, Handler, MAX_MESSAGE, Transport, decode_answer, encode_answer};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Shorter connect deadline when dialing a strictly loopback peer with no relay.
const LOOPBACK_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REAP_EVERY: Duration = Duration::from_secs(5);
/// What a call says when this node closed its endpoint for the background.
const CLOSED_FOR_BACKGROUND: &str = "the network was closed while the app was in the background";
const CLOSE_NO_SERVICE: u32 = 404;
const CLOSE_BAD_FRAME: u32 = 400;
/// The reason of a connection closed because its device was removed from the group. It is the
/// text of the refusal at admission, so the removed device reads the same reason whether its
/// connection was open at the removal or not.
const REVOKED_REASON: &[u8] = b"not a member of the group";

/// An open connection, the device at the other end, and whether only a member may hold it.
#[derive(Clone)]
struct Tracked {
    conn: Connection,
    remote: DeviceId,
    guarded: bool,
}

/// One device's network endpoint. The device key is the iroh secret key, so the device id is
/// the address other nodes dial. No discovery service is configured: addresses come from the
/// peer list or the pairing code.
#[derive(Clone)]
pub struct Node {
    endpoint: Endpoint,
    id: DeviceId,
    relay_enabled: bool,
    dials: Arc<Dials>,
    away: Arc<Away>,
    conns: Arc<Conns>,
}

/// A node with a relay configured did not attach to it within the wait of [`Node::addr_within`].
#[derive(Debug, Clone, thiserror::Error)]
#[error("{device} has no relay connection after {limit:?}")]
pub struct RelayNotReady {
    pub device: String,
    pub limit: Duration,
    /// The address at the end of the wait: the IP addresses known by then, and the relay URL when the
    /// node has selected its relay but the connection to it is not up.
    pub addr: PeerAddr,
}

/// The connections that are open, so that closing for the background can name the reason on each
/// (closing the endpoint alone closes them with code 0 and no reason), and the watch for the
/// reason on the connections that others close.
struct Conns {
    open: std::sync::Mutex<HashMap<usize, Tracked>>,
    away: Arc<Away>,
    /// The node closed its endpoint for the background: calls that fail after that say so.
    closed_for_background: Arc<std::sync::atomic::AtomicBool>,
}

impl Conns {
    fn new(away: Arc<Away>) -> Arc<Self> {
        Arc::new(Self { open: Default::default(), away, closed_for_background: Default::default() })
    }

    /// Follows a connection until it closes. A peer that closes it with the reason `background` is marked away.
    /// A `guarded` connection is one that only a member of the group may hold: every call this node
    /// makes, and a served connection of a service that is not open to strangers.
    fn track(self: &Arc<Self>, conn: Connection, remote: DeviceId, guarded: bool) {
        let tracked = Tracked { conn: conn.clone(), remote, guarded };
        self.open.lock().unwrap_or_else(|e| e.into_inner()).insert(conn.stable_id(), tracked);
        let this = self.clone();
        n0_future::task::spawn(async move {
            let reason = conn.closed().await;
            this.open.lock().unwrap_or_else(|e| e.into_inner()).remove(&conn.stable_id());
            if let ConnectionError::ApplicationClosed(close) = reason
                && u64::from(close.error_code) == u64::from(CLOSE_BACKGROUND)
                && &close.reason[..] == BACKGROUND_REASON
            {
                this.away.mark(remote);
            }
        });
    }

    fn close_all(&self, code: u32, reason: &[u8]) {
        let open: Vec<Connection> =
            self.open.lock().unwrap_or_else(|e| e.into_inner()).values().map(|t| t.conn.clone()).collect();
        for conn in open {
            conn.close(code.into(), reason);
        }
    }

    /// Closes the guarded connections of every device `membership` no longer admits (it was
    /// removed from the group), with the code [`CLOSE_REFUSED`]. Returns the devices cut off.
    fn close_not_admitted(&self, membership: &Membership) -> Vec<DeviceId> {
        let out: Vec<Tracked> = self
            .open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|t| t.guarded && !membership.admits(&t.remote))
            .cloned()
            .collect();
        let mut cut = Vec::new();
        for t in out {
            t.conn.close(CLOSE_REFUSED.into(), REVOKED_REASON);
            if !cut.contains(&t.remote) {
                cut.push(t.remote);
            }
        }
        cut
    }

    fn background_closed(&self) -> bool {
        self.closed_for_background.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Node {
    pub async fn bind(key: &DeviceKey, config: &NetConfig) -> Result<Self> {
        Self::bind_with(key, config, |builder| builder).await
    }

    /// Like [`bind`](Self::bind), with a last chance to change the iroh endpoint builder, for
    /// example to trust the certificate of a relay with a private CA.
    pub async fn bind_with(
        key: &DeviceKey,
        config: &NetConfig,
        customize: impl FnOnce(Builder) -> Builder,
    ) -> Result<Self> {
        let secret = SecretKey::from_bytes(&key.secret_bytes());
        let builder = Endpoint::builder(presets::Minimal).secret_key(secret).relay_mode(config.relay_mode()?);
        // A page cannot choose its local address.
        #[cfg(not(target_arch = "wasm32"))]
        let builder = match config.bind {
            Some(addr) => builder.bind_addr(addr).map_err(|e| NetError::Config(e.to_string()))?,
            None => builder,
        };
        if config.paths == Paths::RelayOnly && config.relay == RelayChoice::None {
            return Err(NetError::Config("relay-only paths need a relay".into()));
        }
        // Relay only: no UDP socket, so no direct path can exist, whatever the other side offers.
        #[cfg(not(target_arch = "wasm32"))]
        let builder = if config.paths == Paths::RelayOnly { builder.clear_ip_transports() } else { builder };
        let endpoint = customize(builder).bind().await.map_err(|e| NetError::Bind(e.to_string()))?;
        let away = Away::new();
        Ok(Self {
            endpoint,
            id: key.id(),
            relay_enabled: config.relay != RelayChoice::None,
            dials: Dials::new(),
            conns: Conns::new(away.clone()),
            away,
        })
    }

    pub fn id(&self) -> DeviceId {
        self.id
    }

    /// The dials in progress of every transport made by this node (see [`Dials`]).
    pub fn dials(&self) -> Arc<Dials> {
        self.dials.clone()
    }

    /// The devices that closed a connection to this node with the reason `background`, for the gossip
    /// cache (`GossipCache::with_away`).
    pub fn away(&self) -> Arc<Away> {
        self.away.clone()
    }

    /// Set when this node closed its endpoint for the background. It outlives the node: a terminal or a
    /// stream that was open on it reads the flag to say why it ended, without holding the endpoint.
    pub fn closed_for_background_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.conns.closed_for_background.clone()
    }

    /// The address others can use to reach this node. With a relay configured it waits up to
    /// five seconds for the connection to the relay, so that the relay URL is included.
    pub async fn addr(&self) -> PeerAddr {
        match self.addr_within(Duration::from_secs(5)).await {
            Ok(addr) | Err(RelayNotReady { addr, .. }) => addr,
        }
    }

    /// [`addr`](Self::addr) with the limit of the wait given, and with its outcome kept: `Err` when
    /// a relay is configured and the connection to it did not come up within `limit`, carrying the
    /// address as the node knows it then. A relay URL in it only says which relay the node selected.
    /// A caller that needs the relay, such as a test that waits for both nodes before the first dial, tells this failure
    /// from a failed connection.
    pub async fn addr_within(&self, limit: Duration) -> std::result::Result<PeerAddr, RelayNotReady> {
        let mut waited_out = false;
        if self.relay_enabled {
            waited_out = n0_future::time::timeout(limit, self.endpoint.online()).await.is_err();
        }
        let addr = self.endpoint.addr();
        let mut peer = PeerAddr::new(self.id);
        peer.direct = addr.ip_addrs().copied().collect();
        peer.relay = addr.relay_urls().next().map(|url| url.to_string());
        if waited_out {
            tracing::debug!(device = %self.id.short(), ?limit, "the relay was not reachable within the wait");
            return Err(RelayNotReady { device: self.id.short(), limit, addr: peer });
        }
        Ok(peer)
    }

    /// The address as the endpoint knows it now, without waiting: the relay it is attached to and
    /// its IP addresses. [`addr`](Self::addr) is this after a wait at the start; a node that says
    /// its address later asks for this one, since the relay can come up after the wait ended and
    /// the IP addresses change with the network. A part that is missing now is taken from `last`
    /// (an address that has the relay, for example the one from the start).
    pub fn current_addr(&self, last: &PeerAddr) -> PeerAddr {
        let addr = self.endpoint.addr();
        let mut peer = PeerAddr::new(self.id);
        peer.direct = addr.ip_addrs().copied().collect();
        peer.relay = addr.relay_urls().next().map(|url| url.to_string());
        peer.keep_relay_of(last);
        if peer.direct.is_empty() {
            peer.direct = last.direct.clone();
        }
        peer
    }

    /// A calling transport for one service (ALPN) with the given path strategy.
    pub fn transport<S: PathStrategy>(&self, alpn: &'static [u8], strategy: S) -> IrohTransport<S> {
        IrohTransport {
            endpoint: self.endpoint.clone(),
            alpn,
            strategy,
            slots: Arc::new(Slots::default()),
            dials: self.dials.clone(),
            conns: self.conns.clone(),
        }
    }

    /// Starts describing the services this node offers. Devices outside `membership` are
    /// refused on every service unless it is added with [`ServerBuilder::open_service`].
    pub fn serve(&self, membership: Membership) -> ServerBuilder {
        ServerBuilder { endpoint: self.endpoint.clone(), membership, routes: Vec::new(), conns: self.conns.clone() }
    }

    pub async fn close(&self) {
        self.endpoint.close().await;
    }

    /// Closes every connection with the reason `background` (code [`CLOSE_BACKGROUND`]) and then the
    /// endpoint: the peers see at once that this device went to sleep and is not gone (the close
    /// frames are waited for), and the relay link ends with the endpoint. The node has to be built
    /// again to be reachable: a new endpoint with the same key has new ports.
    pub async fn close_for_background(&self) {
        self.conns.closed_for_background.store(true, std::sync::atomic::Ordering::SeqCst);
        self.conns.close_all(CLOSE_BACKGROUND, BACKGROUND_REASON);
        self.endpoint.close().await;
    }
}

/// Calls peers over iroh. It keeps one connection per peer and opens a new one when the old
/// one fails, so a [`Reconnecting`](crate::layers::Reconnecting) layer on top gives
/// reconnection.
///
/// The connections sleep: one that carried nothing for [`IDLE_CLOSE`] is closed, and the next
/// call dials it again. A call to a peer that cannot be reached waits for its own dial only: the
/// connection of a peer is behind a lock of its own, so a dial that hangs for seconds does not
/// hold up the calls to the other peers.
pub struct IrohTransport<S> {
    endpoint: Endpoint,
    alpn: &'static [u8],
    strategy: S,
    slots: Arc<Slots>,
    dials: Arc<Dials>,
    conns: Arc<Conns>,
}

/// The connection of each peer, and what is needed to close the idle ones.
#[derive(Default)]
struct Slots {
    by_peer: std::sync::Mutex<HashMap<DeviceId, Arc<Slot>>>,
    reaper: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct Slot {
    conn: Mutex<Option<Connection>>,
    /// Calls on the connection now (a long exchange keeps it open).
    busy: std::sync::atomic::AtomicUsize,
    last_used: std::sync::Mutex<Option<std::time::Instant>>,
}

/// Counts a call on a slot while it runs.
struct Busy(Arc<Slot>);

impl Busy {
    fn new(slot: &Arc<Slot>) -> Self {
        slot.busy.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Busy(slot.clone())
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        *self.0.last_used.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        self.0.busy.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Slot {
    /// Closes the connection if nothing used it for `idle` and no call is on it. Returns whether it closed one.
    fn close_if_idle(&self, idle: Duration) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        if self.busy.load(SeqCst) > 0 {
            return false;
        }
        let quiet = self.last_used.lock().unwrap_or_else(|e| e.into_inner()).is_none_or(|t| t.elapsed() >= idle);
        if !quiet {
            return false;
        }
        // A slot that is being dialed or used is locked: leave it.
        let Ok(mut conn) = self.conn.try_lock() else { return false };
        match conn.take() {
            Some(c) => {
                c.close(0u32.into(), b"idle");
                true
            }
            None => false,
        }
    }
}

impl Slots {
    fn slot(&self, device: DeviceId) -> Arc<Slot> {
        self.by_peer.lock().unwrap_or_else(|e| e.into_inner()).entry(device).or_default().clone()
    }

    fn all(&self) -> Vec<Arc<Slot>> {
        self.by_peer.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect()
    }
}

/// Closes the idle connections of `slots` until the transport is dropped.
async fn reap(slots: std::sync::Weak<Slots>) {
    loop {
        n0_future::time::sleep(REAP_EVERY).await;
        let Some(slots) = slots.upgrade() else { return };
        for slot in slots.all() {
            slot.close_if_idle(IDLE_CLOSE);
        }
    }
}

impl<S: PathStrategy> IrohTransport<S> {
    async fn connection(&self, slot: &Slot, peer: &PeerAddr) -> Result<Connection> {
        let mut held = slot.conn.lock().await;
        if let Some(conn) = held.as_ref() {
            if conn.close_reason().is_none() {
                return Ok(conn.clone());
            }
            *held = None;
        }
        let mut addr = self.strategy.plan(peer)?;
        // The relay of this node is always among the addresses tried. A relay only delivers to clients
        // attached to it, and the one recorded for the peer can be stale (the peer switched its home
        // relay, or the record came without one) while the IP addresses are blocked or stale too.
        // Devices of one group share a relay by default and always with a configured one, so the
        // relay of this node is where the peer is.
        if self.strategy.may_use_home_relay()
            && let Some(home) = self.endpoint.addr().relay_urls().next().cloned()
        {
            addr.addrs.insert(iroh::TransportAddr::Relay(home));
        }
        // While the dial is going on the peer shows as "connecting" (after a moment, see `Dials`).
        let _dialing = self.dials.begin(peer.device);
        let timeout = connect_timeout(&addr);
        let connecting = self.endpoint.connect(addr, self.alpn);
        let conn = n0_future::time::timeout(timeout, connecting)
            .await
            .map_err(|_| NetError::Connect { peer: peer.device.short(), reason: "timed out".into() })?
            .map_err(|e| NetError::Connect { peer: peer.device.short(), reason: e.to_string() })?;
        watch_paths(conn.clone(), peer.device, "to");
        self.conns.track(conn.clone(), peer.device, true);
        *held = Some(conn.clone());
        if !self.slots.reaper.swap(true, std::sync::atomic::Ordering::SeqCst) {
            n0_future::task::spawn(reap(Arc::downgrade(&self.slots)));
        }
        Ok(conn)
    }

    /// Drops `failed` from the slot, unless a newer connection took its place meanwhile.
    async fn forget(&self, slot: &Slot, failed: &Connection) {
        let mut held = slot.conn.lock().await;
        if held.as_ref().is_some_and(|c| c.stable_id() == failed.stable_id()) {
            *held = None;
        }
    }
}

fn refused_by_peer(conn: &Connection) -> Option<NetError> {
    match conn.close_reason() {
        Some(ConnectionError::ApplicationClosed(close)) if u64::from(close.error_code) == u64::from(CLOSE_REFUSED) => {
            Some(NetError::Refused(String::from_utf8_lossy(&close.reason).into_owned()))
        }
        _ => None,
    }
}

impl<S: PathStrategy> Transport for IrohTransport<S> {
    fn sleep(&self) {
        for slot in self.slots.all() {
            slot.close_if_idle(Duration::ZERO);
        }
    }

    async fn call(&self, peer: &PeerAddr, request: Vec<u8>) -> Result<Vec<u8>> {
        if request.len() > MAX_MESSAGE {
            return Err(NetError::TooLarge(MAX_MESSAGE));
        }
        let slot = self.slots.slot(peer.device);
        let _busy = Busy::new(&slot);
        let conn = match self.connection(&slot, peer).await {
            Ok(conn) => conn,
            Err(_) if self.conns.background_closed() => return Err(NetError::Io(CLOSED_FOR_BACKGROUND.into())),
            Err(e) => return Err(e),
        };
        let exchange = async {
            let (mut send, mut recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
            send.write_all(&request).await.map_err(|e| e.to_string())?;
            send.finish().map_err(|e| e.to_string())?;
            recv.read_to_end(MAX_MESSAGE + 1).await.map_err(|e| e.to_string())
        };
        match exchange.await {
            Ok(answer) => decode_answer(answer),
            Err(reason) => {
                self.forget(&slot, &conn).await;
                // A refusal arrives as a closed connection. Give the close frame a moment.
                if conn.close_reason().is_none() {
                    let _ = n0_future::time::timeout(Duration::from_millis(200), conn.closed()).await;
                }
                if self.conns.background_closed() {
                    return Err(NetError::Io(CLOSED_FOR_BACKGROUND.into()));
                }
                Err(refused_by_peer(&conn).unwrap_or(NetError::Io(reason)))
            }
        }
    }
}

struct Route {
    alpn: Vec<u8>,
    /// Open routes answer devices that are not (yet) in the group, like pairing.
    open: bool,
    handler: Box<dyn DynHandler>,
}

pub struct ServerBuilder {
    endpoint: Endpoint,
    membership: Membership,
    routes: Vec<Route>,
    conns: Arc<Conns>,
}

impl ServerBuilder {
    /// A service that only admitted devices can call.
    pub fn service(mut self, alpn: &'static [u8], handler: impl Handler) -> Self {
        self.routes.push(Route { alpn: alpn.to_vec(), open: false, handler: Box::new(handler) });
        self
    }

    /// A service any device that knows this node's address can call. Used for pairing, where
    /// the caller is not a member yet and proves itself with the one-time token instead.
    pub fn open_service(mut self, alpn: &'static [u8], handler: impl Handler) -> Self {
        self.routes.push(Route { alpn: alpn.to_vec(), open: true, handler: Box::new(handler) });
        self
    }

    /// Starts accepting connections. The server stops when the handle is dropped.
    pub fn spawn(self) -> ServerHandle {
        self.endpoint.set_alpns(self.routes.iter().map(|r| r.alpn.clone()).collect());
        let routes = Arc::new(self.routes);
        let endpoint = self.endpoint;
        let membership = self.membership;
        let conns = self.conns;
        // A device removed from the group loses its open connections at once, not at its next request:
        // a request in progress (a shell, a language server, a running task's output) ends with them.
        let watcher = {
            let (membership, conns) = (membership.clone(), conns.clone());
            let mut changes = membership.changes();
            tokio::spawn(async move {
                while changes.changed().await.is_ok() {
                    for device in conns.close_not_admitted(&membership) {
                        tracing::info!(peer = %device.short(), "closed the connections of a device removed from the group");
                    }
                }
            })
        };
        let task = tokio::spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                let routes = routes.clone();
                let membership = membership.clone();
                let conns = conns.clone();
                tokio::spawn(async move {
                    match incoming.await {
                        Ok(conn) => serve_connection(conn, routes, membership, conns).await,
                        Err(e) => tracing::debug!(error = %e, "handshake failed"),
                    }
                });
            }
        });
        ServerHandle { task, watcher }
    }
}

/// Keeps the accept loop alive. Dropping it stops accepting new connections.
pub struct ServerHandle {
    task: JoinHandle<()>,
    /// Closes the connections of devices that leave the group.
    watcher: JoinHandle<()>,
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.watcher.abort();
        self.task.abort();
    }
}

async fn serve_connection(conn: Connection, routes: Arc<Vec<Route>>, membership: Membership, conns: Arc<Conns>) {
    let Ok(remote) = DeviceId::from_bytes(*conn.remote_id().as_bytes()) else {
        conn.close(CLOSE_BAD_FRAME.into(), b"bad device id");
        return;
    };
    let Some(index) = routes.iter().position(|r| r.alpn == conn.alpn()) else {
        conn.close(CLOSE_NO_SERVICE.into(), b"no such service");
        return;
    };
    watch_paths(conn.clone(), remote, "from");
    conns.track(conn.clone(), remote, !routes[index].open);
    let refuse = |conn: &Connection| {
        tracing::debug!(peer = %remote.short(), "refused: not a member of the group");
        conn.close(CLOSE_REFUSED.into(), b"not a member of the group");
    };
    if !routes[index].open && !membership.admits(&remote) {
        refuse(&conn);
        return;
    }
    while let Ok((mut send, mut recv)) = conn.accept_bi().await {
        // Checked again for every request, so a revocation also ends open connections.
        if !routes[index].open && !membership.admits(&remote) {
            refuse(&conn);
            return;
        }
        let routes = routes.clone();
        tokio::spawn(async move {
            let Ok(request) = recv.read_to_end(MAX_MESSAGE + 1).await else { return };
            let answer = if request.len() > MAX_MESSAGE {
                Err(NetError::TooLarge(MAX_MESSAGE))
            } else {
                routes[index].handler.handle_boxed(remote, request).await
            };
            let bytes = encode_answer(answer);
            if send.write_all(&bytes).await.is_ok() {
                let _ = send.finish();
            }
        });
    }
}

// ---------------------------------------------------------------------------------------------
// Which path a connection uses

static PATH_HOOK: std::sync::OnceLock<Box<dyn Fn(String) + Send + Sync>> = std::sync::OnceLock::new();

/// Registers a function that is told when the path a connection sends on changes: `path to
/// 1a2b3c4d: relay https://...` or `path to 1a2b3c4d: direct 192.0.2.7:4433`. The node process
/// writes it to its log; the internet check reads it to tell a relay path from a direct one.
/// Only the first call has an effect.
pub fn set_path_hook(hook: impl Fn(String) + Send + Sync + 'static) {
    let _ = PATH_HOOK.set(Box::new(hook));
}

/// Follows the selected path of a connection until it closes and reports each change.
#[cfg(not(target_arch = "wasm32"))]
fn watch_paths(conn: Connection, peer: DeviceId, direction: &'static str) {
    if PATH_HOOK.get().is_none() {
        return;
    }
    tokio::spawn(async move {
        use n0_future::StreamExt;
        let mut last = String::new();
        let mut stream = conn.paths_stream();
        while let Some(list) = stream.next().await {
            let Some(selected) = list.iter().find(|p| p.is_selected()) else { continue };
            let text = if selected.is_relay() {
                format!("relay {}", selected.remote_addr())
            } else {
                format!("direct {}", selected.remote_addr())
            };
            if text != last {
                if let Some(hook) = PATH_HOOK.get() {
                    hook(format!("path {direction} {}: {text}", peer.short()));
                }
                last = text;
            }
        }
    });
}

#[cfg(target_arch = "wasm32")]
fn watch_paths(_: Connection, _: DeviceId, _: &'static str) {}

/// How long a dial to `addr` may take. Only a dial whose every address is a loopback IP gets the
/// short deadline: a node restarting on the same machine either answers at once or is not there.
/// A dial that also goes through a relay (the peer's or this node's, added for a peer known by a
/// loopback address only) waits for the relay as long as any other dial.
fn connect_timeout(addr: &iroh::EndpointAddr) -> Duration {
    let mut addrs = addr.addrs.iter().peekable();
    let loopback_only =
        addrs.peek().is_some() && addrs.all(|a| matches!(a, iroh::TransportAddr::Ip(ip) if ip.ip().is_loopback()));
    if loopback_only { LOOPBACK_CONNECT_TIMEOUT } else { CONNECT_TIMEOUT }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::{EndpointAddr, TransportAddr};

    #[test]
    fn only_a_dial_to_loopback_addresses_alone_gets_the_short_deadline() {
        let id = SecretKey::from_bytes(&[7; 32]).public();
        let loopback = TransportAddr::Ip("127.0.0.1:9".parse().unwrap());
        let lan = TransportAddr::Ip("192.168.1.5:9".parse().unwrap());
        let relay = TransportAddr::Relay("https://relay.example./".parse().unwrap());
        let at = |addrs: Vec<TransportAddr>| connect_timeout(&EndpointAddr::from_parts(id, addrs));
        assert_eq!(at(vec![loopback.clone()]), LOOPBACK_CONNECT_TIMEOUT);
        // A peer known by a dead loopback address only, dialed through the relay of this node:
        // the relay needs the full deadline (the flaky relay test on Windows).
        assert_eq!(at(vec![loopback.clone(), relay.clone()]), CONNECT_TIMEOUT);
        assert_eq!(at(vec![loopback, lan]), CONNECT_TIMEOUT);
        assert_eq!(at(vec![relay]), CONNECT_TIMEOUT);
        assert_eq!(at(vec![]), CONNECT_TIMEOUT);
    }
}
