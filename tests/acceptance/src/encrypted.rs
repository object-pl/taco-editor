//! Scenarios about traffic between machines (`tests/features/encrypted_traffic.feature`).
//!
//! A scenario plants a marker string in what one machine sends another, puts a recording proxy
//! in the path and looks for the marker in the recording. The code under test is the real one:
//! `taco_app::pair` for the pairing on the local network, `taco-net` nodes over a relay that runs
//! in this process on plain http (so the relay proxy sees exactly the bytes the relay sees),
//! `taco_session` for the session remotes and `taco_node_runner::web` for the bundle server. A
//! control scenario sends the marker as plain text through the same kind of proxy and finds it.
//!
//! | Step | Meaning |
//! |------|---------|
//! | `Given the planted marker is "x"` | the string to look for |
//! | `When the marker is sent as plain text through a recording proxy` | the control |
//! | `Given a device shows a pairing code on the local network` | `PairHost` on loopback |
//! | `When a new device named after the marker pairs through a recording proxy` | `join_at` |
//! | `When a stranger sends a join request in the clear to the pairing port` | no answer expected |
//! | `Given a device shows a pairing code through a relay that runs in the test and on the local network` | `PairHost::start_with` with both paths, the relay on plain http behind a recording proxy |
//! | `When a new device named after the marker pairs while the local network path is unreachable` | `join_with`, the `lan=` address replaced by a closed port, the relay path relay only |
//! | `Given two nodes of one group that reach each other only through a relay on plain http` | relay, proxy, two nodes without IP transports |
//! | `When each node sends the other a chunk of task output containing the marker` | `ContractNet::output` |
//! | `Given two nodes of one group and a third device that is not on the signed list` | direct paths on loopback |
//! | `Given the session remotes "url", "url" and "url"` / `When a session store is opened for each of them` | both adapters |
//! | `Given a git remote on this machine that holds the peer list of a group of two devices` / `When each device publishes an address that names the marker and an IP address` | `PeerRemote`, then the blob of the ref read with `git cat-file` |
//! | `Given a bundle folder next to a group folder that holds the marker` | the static server |

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use cucumber::step::Context;
use futures::future::LocalBoxFuture;
use taco_app::identity::{GroupDir, Identity};
use taco_app::pair::{HostOptions, JoinOptions, NetPaths, PairHost, join_at, join_with};
use taco_exec::TaskId;
use taco_identity::{DeviceId, DeviceKey, GroupState, PairingOffer, RecoveryKey};
use taco_net::contract::{Awarded, ContractNet, ContractService, GossipCache, NODE_ALPN, PeerBook, TaskOutput};
use taco_net::strategy::PathStrategy;
use taco_net::{
    Auto, Compressed, Logged, Membership, NetConfig, NetError, Node, PeerAddr, Reconnecting, RelayChoice, RelayOnly,
    ServerHandle,
};
use taco_node::bid::NodeAgent;
use taco_node::caps::{Capabilities, FormFactor, NodeState, PowerProbe};
use taco_policy::{MachineSettings, NodeId, PowerState};
use taco_session::StoreError;
use taco_session::config::RemoteSpec;
use taco_session::git::Auth;
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use crate::world::TacoWorld;

// ---------------------------------------------------------------------------------------------
// Small tools

pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(tag: &str) -> TempDir {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-enc-{tag}-{}-{n}-{k}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temporary folder");
        TempDir(dir)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What a recording proxy saw, by direction.
#[derive(Default)]
struct Capture {
    to_server: Vec<u8>,
    to_client: Vec<u8>,
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

impl Capture {
    fn any_contains(&self, needle: &[u8]) -> bool {
        contains(&self.to_server, needle) || contains(&self.to_client, needle)
    }

    fn total(&self) -> usize {
        self.to_server.len() + self.to_client.len()
    }
}

/// A TCP proxy that copies both directions and keeps what went through.
struct Recorder {
    port: u16,
    capture: Arc<Mutex<Capture>>,
}

impl Recorder {
    fn start(upstream: SocketAddr) -> Recorder {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind the recording proxy");
        let port = listener.local_addr().unwrap().port();
        let capture: Arc<Mutex<Capture>> = Arc::default();
        let shared = capture.clone();
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else { continue };
                let Ok(server) = TcpStream::connect(upstream) else { continue };
                for (from, to, up) in
                    [(client.try_clone().unwrap(), server.try_clone().unwrap(), true), (server, client, false)]
                {
                    let shared = shared.clone();
                    std::thread::spawn(move || copy_recording(from, to, up, &shared));
                }
            }
        });
        Recorder { port, capture }
    }

    fn address(&self) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.port)
    }

    fn snapshot(&self) -> Capture {
        let c = self.capture.lock().unwrap();
        Capture { to_server: c.to_server.clone(), to_client: c.to_client.clone() }
    }
}

fn copy_recording(mut from: TcpStream, mut to: TcpStream, up: bool, capture: &Mutex<Capture>) {
    let mut buf = [0u8; 16 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                {
                    let mut c = capture.lock().unwrap();
                    if up { &mut c.to_server } else { &mut c.to_client }.extend_from_slice(&buf[..n]);
                }
                if to.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = to.shutdown(Shutdown::Write);
    let _ = from.shutdown(Shutdown::Read);
}

fn write_frame(stream: &mut TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
    stream.write_all(bytes)?;
    stream.flush()
}

// ---------------------------------------------------------------------------------------------
// The state of the scenarios

/// What the scenarios of the feature keep between steps.
#[derive(Default)]
pub struct Secure {
    marker: String,
    plain: Option<Capture>,
    pair: Option<Pair>,
    relay: Option<RelayScene>,
    lan: Option<LanScene>,
    remotes: Vec<RemoteCase>,
    bundle: Option<BundleCase>,
    peers: Option<PeerScene>,
}

/// The peer list of a group on a git remote on this machine.
struct PeerScene {
    _dir: TempDir,
    bare: PathBuf,
    gid: taco_identity::GroupId,
    keys: Vec<DeviceKey>,
    state: GroupState,
    remotes: Vec<taco_node_runner::peerlist::PeerRemote>,
    addrs: Vec<PeerAddr>,
    blob: Vec<u8>,
    plain: Vec<u8>,
}

struct Pair {
    _host_dir: TempDir,
    host_group: GroupDir,
    host_identity: Identity,
    host: PairHost,
    joiner_dir: TempDir,
    recording: Option<Capture>,
    joined: Option<Result<usize, String>>,
    stranger_answer: Option<std::io::Result<usize>>,
    /// The relay of the pairing through a relay; its recording is the recording of the pairing.
    relay: Option<PairRelay>,
}

/// An iroh relay on plain http in this process, reached only through a recording proxy.
struct PairRelay {
    recorder: Recorder,
    _server: Entered<iroh_relay::server::Server>,
    // Last: the runtime outlives the relay that lives on it.
    _rt: Runtime,
}

impl PairRelay {
    fn start() -> PairRelay {
        let rt = runtime();
        let server = rt.block_on(async {
            let mut config = iroh_relay::server::ServerConfig::default();
            config.relay = Some(iroh_relay::server::RelayConfig::new(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))));
            iroh_relay::server::Server::spawn(config).await.expect("a relay on plain http")
        });
        let recorder = Recorder::start(server.http_addr().expect("the relay's http address"));
        PairRelay { recorder, _server: Entered::new(server, &rt), _rt: rt }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.recorder.port)
    }
}

pub(crate) type Chosen = Strategy;

/// The path a node calls over: the relay only (no other address is dialed), or whatever is known.
#[derive(Clone, Copy)]
pub(crate) enum Strategy {
    Relay,
    Any,
}

impl PathStrategy for Strategy {
    fn plan(&self, peer: &PeerAddr) -> taco_net::error::Result<iroh::EndpointAddr> {
        match self {
            Strategy::Relay => RelayOnly.plan(peer),
            Strategy::Any => Auto.plan(peer),
        }
    }
}

pub(crate) type Net = ContractNet<Reconnecting<Compressed<Logged<taco_net::IrohTransport<Chosen>>>>>;

struct Mains;
impl PowerProbe for Mains {
    fn power(&self) -> PowerState {
        PowerState::Mains
    }
}

/// A node of a group: an endpoint, the server that checks the device list, and the way to send.
pub(crate) struct Side {
    key: DeviceKey,
    node: Node,
    membership: Membership,
    pub(crate) net: Net,
    received: mpsc::UnboundedReceiver<TaskOutput>,
    _server: ServerHandle,
}

impl Side {
    fn id(&self) -> DeviceId {
        self.key.id()
    }
}

pub(crate) async fn make_side(
    name: &'static str,
    key: DeviceKey,
    state: GroupState,
    config: &NetConfig,
    strategy: Strategy,
    no_ip: bool,
) -> Side {
    let membership = Membership::new(state);
    let node = if no_ip {
        Node::bind_with(&key, config, |b| b.clear_ip_transports()).await
    } else {
        Node::bind(&key, config).await
    }
    .expect("bind the endpoint");
    let settings = MachineSettings::from_toml("").unwrap();
    let mut caps = Capabilities::gather_local(&settings, FormFactor::Desktop, &Mains);
    caps.cores = 4;
    let agent = Arc::new(Mutex::new(NodeAgent::new(NodeState::new(name, caps), settings)));
    let cache = Arc::new(GossipCache::new(Duration::from_secs(5)));
    let (awards_tx, _awards) = mpsc::unbounded_channel::<Awarded>();
    let (reports_tx, _reports) = mpsc::unbounded_channel();
    let (outputs_tx, received) = mpsc::unbounded_channel();
    let service =
        ContractService::new(agent.clone(), cache.clone(), awards_tx.clone(), reports_tx).with_outputs(outputs_tx);
    let server = node.serve(membership.clone()).service(NODE_ALPN, Compressed(Logged::new("node", service))).spawn();
    let transport = Reconnecting::new(
        Compressed(Logged::new("node", node.transport(NODE_ALPN, strategy))),
        1,
        Duration::from_millis(50),
    );
    let net =
        ContractNet::new(key.id(), agent, transport, PeerBook::default(), cache, awards_tx, Duration::from_secs(20));
    // Awards and reports are not read: only task output is sent here.
    Side { key, node, membership, net, received, _server: server }
}

pub(crate) fn chunk(marker: &str, seq: u64) -> TaskOutput {
    let text = format!("$ cargo test\r\nsrc/secret.rs:42: let token = \"{marker}\";\r\ntest result: ok\r\n");
    TaskOutput { task: TaskId(7), node: NodeId("sender".into()), seq, bytes: text.into_bytes() }
}

/// A group whose list the recovery key signed with the first device in it; the first device adds
/// the others with `Add` entries signed by its device key, as a pairing does.
pub(crate) fn group_of(keys: &[(&DeviceKey, &str)]) -> (RecoveryKey, GroupState) {
    let recovery = RecoveryKey::generate();
    let mut state = GroupState::create(&recovery, keys[0].0, keys[0].1, 1).unwrap();
    for (key, name) in &keys[1..] {
        state.add_device(keys[0].0, key.id(), name, 2).unwrap();
    }
    (recovery, state)
}

/// A value that is dropped with its runtime entered: an endpoint spawns tasks when it goes.
pub(crate) struct Entered<T> {
    value: std::mem::ManuallyDrop<T>,
    handle: tokio::runtime::Handle,
}

impl<T> Entered<T> {
    pub(crate) fn new(value: T, rt: &Runtime) -> Self {
        Self { value: std::mem::ManuallyDrop::new(value), handle: rt.handle().clone() }
    }
}

impl<T> std::ops::Deref for Entered<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> std::ops::DerefMut for Entered<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
}

impl<T> Drop for Entered<T> {
    fn drop(&mut self) {
        let _guard = self.handle.enter();
        // SAFETY: dropped once, here, and never used again.
        unsafe { std::mem::ManuallyDrop::drop(&mut self.value) }
    }
}

struct RelayScene {
    a: Entered<Side>,
    b: Entered<Side>,
    recorder: Recorder,
    chunk_bytes: usize,
    _relay: Entered<iroh_relay::server::Server>,
    // Last: the runtime outlives everything that lives on it.
    rt: Runtime,
}

struct LanScene {
    recovery: RecoveryKey,
    a: Entered<Side>,
    b: Entered<Side>,
    third: Entered<Side>,
    a_addr: PeerAddr,
    third_addr: PeerAddr,
    outcome: Option<Result<(), NetError>>,
    sent_ok: usize,
    rt: Runtime,
}

struct RemoteCase {
    url: String,
    refused: bool,
    message: String,
}

struct BundleCase {
    _dir: TempDir,
    answers: Vec<(String, u16, Vec<u8>)>,
}

macro_rules! step {
    ($name:ident, |$w:ident, $a:ident| $body:block) => {
        fn $name<'a>($w: &'a mut TacoWorld, ctx: Context) -> LocalBoxFuture<'a, ()> {
            Box::pin(async move {
                let $a: Vec<String> = ctx.matches.iter().skip(1).map(|(_, m)| m.to_string()).collect();
                let _ = &$a;
                $body
            })
        }
    };
}

// ---------------------------------------------------------------------------------------------
// Marker and control

step!(planted_marker, |w, a| {
    w.secure.marker = a[0].clone();
});

step!(send_plain, |w, a| {
    let echo = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let upstream = echo.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = echo.accept() {
            let mut buf = [0u8; 1024];
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 || s.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        }
    });
    let recorder = Recorder::start(upstream);
    let mut s = TcpStream::connect(recorder.address()).unwrap();
    s.write_all(w.secure.marker.as_bytes()).unwrap();
    let mut back = vec![0u8; w.secure.marker.len()];
    s.read_exact(&mut back).unwrap();
    let _ = s.shutdown(Shutdown::Both);
    // The copy threads append after the bytes were forwarded; give them a moment.
    std::thread::sleep(Duration::from_millis(100));
    w.secure.plain = Some(recorder.snapshot());
});

step!(plain_recording_has_marker, |w, a| {
    let capture = w.secure.plain.as_ref().expect("a plain recording");
    assert!(capture.any_contains(w.secure.marker.as_bytes()), "the control proxy did not see the plain marker");
});

// ---------------------------------------------------------------------------------------------
// Pairing on the local network

step!(host_shows_code, |w, a| {
    let host_dir = TempDir::new("pair-host");
    let host_group = GroupDir::new(host_dir.path());
    host_group.create_group("desktop").expect("a group");
    let host_identity = host_group.load().expect("the identity");
    let host = PairHost::start(&host_identity, IpAddr::V4(Ipv4Addr::LOCALHOST), 0, 120).expect("the pairing port");
    w.secure.pair = Some(Pair {
        _host_dir: host_dir,
        host_group,
        host_identity,
        host,
        joiner_dir: TempDir::new("pair-joiner"),
        recording: None,
        joined: None,
        stranger_answer: None,
        relay: None,
    });
});

step!(host_shows_code_relay_and_lan, |w, a| {
    let relay = PairRelay::start();
    let host_dir = TempDir::new("pair-host");
    let host_group = GroupDir::new(host_dir.path());
    host_group.create_group("desktop").expect("a group");
    let host_identity = host_group.load().expect("the identity");
    // Both paths, as "Pair a device" serves them; the relay is the one in the test, never a public one.
    let options = HostOptions {
        advertise: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: 0,
        ttl_secs: 120,
        lan: true,
        net: Some(NetPaths { relay: Some(relay.url()), relay_only: true, ..NetPaths::default() }),
    };
    let host = PairHost::start_with(&host_identity, &options).expect("the pairing paths");
    assert!(host.unavailable().is_empty(), "a path did not start: {:?}", host.unavailable());
    let offer = PairingOffer::decode(host.code()).expect("a pairing code");
    for hint in ["lan=", "node=", "relay="] {
        assert!(offer.hints.iter().any(|h| h.starts_with(hint)), "the code has no {hint} hint: {:?}", offer.hints);
    }
    // The code may write the URL with a trailing slash; the relay is the same either way.
    let wanted = relay.url();
    assert!(
        offer
            .hints
            .iter()
            .filter_map(|h| h.strip_prefix("relay="))
            .any(|u| u.trim_end_matches('/') == wanted.trim_end_matches('/')),
        "the code does not name the relay of the test ({wanted}): {:?}",
        offer.hints
    );
    w.secure.pair = Some(Pair {
        _host_dir: host_dir,
        host_group,
        host_identity,
        host,
        joiner_dir: TempDir::new("pair-joiner"),
        recording: None,
        joined: None,
        stranger_answer: None,
        relay: Some(relay),
    });
});

fn port_of(code: &str) -> SocketAddr {
    let offer = PairingOffer::decode(code).expect("a pairing code");
    offer.hints.iter().find_map(|h| h.strip_prefix("lan=")).expect("a lan hint").parse().expect("an address")
}

step!(join_through_proxy, |w, a| {
    let marker = w.secure.marker.clone();
    let pair = w.secure.pair.as_mut().expect("a pairing host");
    let code = pair.host.code().to_owned();
    let recorder = Recorder::start(port_of(&code));
    let joiner = GroupDir::new(pair.joiner_dir.path());
    pair.joined = Some(join_at(&joiner, &code, &marker, Some(recorder.address())).map_err(|e| e.to_string()));
    std::thread::sleep(Duration::from_millis(100));
    pair.recording = Some(recorder.snapshot());
});

step!(join_with_lan_unreachable, |w, a| {
    let marker = w.secure.marker.clone();
    let pair = w.secure.pair.as_mut().expect("a pairing host");
    let code = pair.host.code().to_owned();
    // The local network path goes to a port nothing listens on, as behind a firewall that drops it.
    let closed = {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        l.local_addr().unwrap()
    };
    let options = JoinOptions {
        connect_to: Some(closed),
        lan: true,
        net: Some(NetPaths { relay_only: true, ..NetPaths::default() }),
    };
    let joiner = GroupDir::new(pair.joiner_dir.path());
    pair.joined = Some(join_with(&joiner, &code, &marker, &options, |_| None).map_err(|e| e.to_string()));
    std::thread::sleep(Duration::from_millis(200));
    pair.recording = Some(pair.relay.as_ref().expect("a relay in the test").recorder.snapshot());
});

step!(pairing_has_relay_http, |w, a| {
    let c = w.secure.pair.as_ref().and_then(|p| p.recording.as_ref()).expect("a recording");
    assert!(contains(&c.to_server, b"HTTP/1.1"), "the proxy did not see the relay's http request");
});

step!(pairing_succeeds, |w, a| {
    let marker = w.secure.marker.clone();
    let pair = w.secure.pair.as_ref().expect("a pairing host");
    match pair.joined.as_ref().expect("a join was tried") {
        Ok(n) => assert_eq!(*n, 2, "the new device sees both devices"),
        Err(e) => panic!("the pairing failed: {e}"),
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while pair.host.joined().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let on_host = pair.host_group.load().expect("the host's identity").members();
    assert_eq!(on_host.len(), 2, "{on_host:?}");
    assert!(on_host.iter().any(|(_, name)| *name == marker), "the host lists the new device by its name");
    let on_joiner = GroupDir::new(pair.joiner_dir.path()).load().expect("the new device's identity");
    assert_eq!(on_joiner.members().len(), 2);
    let host_group = pair.host_identity.state().read().unwrap().group();
    assert_eq!(on_joiner.state().read().unwrap().group(), host_group, "the new device holds the host's group");
    assert_eq!(pair.host_identity.members().len(), 2);
});

step!(pairing_bytes, |w, a| {
    let want: usize = a[0].parse().unwrap();
    let c = w.secure.pair.as_ref().and_then(|p| p.recording.as_ref()).expect("a recording");
    assert!(c.to_server.len() >= want, "{} bytes from the new device", c.to_server.len());
    assert!(c.to_client.len() >= want, "{} bytes from the host", c.to_client.len());
});

step!(pairing_lacks_marker, |w, a| {
    let c = w.secure.pair.as_ref().and_then(|p| p.recording.as_ref()).expect("a recording");
    assert!(!c.any_contains(w.secure.marker.as_bytes()), "the marker is readable in the pairing exchange");
});

step!(pairing_lacks_code, |w, a| {
    let pair = w.secure.pair.as_ref().expect("a pairing host");
    let c = pair.recording.as_ref().expect("a recording");
    let code = pair.host.code();
    assert!(!c.any_contains(code.as_bytes()), "the code is on the wire");
    // The group, the introducer and the one-time token are inside the code: no 16 bytes of
    // them may appear on the wire, in any position.
    let body = code.trim().strip_prefix("taco-pair:1:").expect("a code");
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body).expect("base64");
    for window in raw.windows(16) {
        assert!(!c.any_contains(window), "16 bytes of the code are on the wire");
    }
});

step!(stranger_sends, |w, a| {
    let pair = w.secure.pair.as_mut().expect("a pairing host");
    let offer = PairingOffer::decode(pair.host.code()).unwrap();
    let key = DeviceKey::generate();
    // Even a request that carries the right token is refused unless it is sealed with it.
    let request = offer.join_request(&key, "stranger").unwrap().to_bytes().unwrap();
    let mut stream = TcpStream::connect(port_of(pair.host.code())).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    write_frame(&mut stream, &request).unwrap();
    let mut len = [0u8; 4];
    pair.stranger_answer = Some(stream.read_exact(&mut len).map(|()| u32::from_be_bytes(len) as usize));
});

step!(stranger_no_answer, |w, a| {
    let pair = w.secure.pair.as_ref().expect("a pairing host");
    match pair.stranger_answer.as_ref().expect("the stranger tried") {
        Err(_) => {}
        Ok(n) => panic!("the stranger got an answer of {n} bytes"),
    }
});

step!(host_lists_one, |w, a| {
    let pair = w.secure.pair.as_ref().expect("a pairing host");
    assert!(pair.host.joined().is_none());
    assert_eq!(pair.host_group.load().unwrap().members().len(), 1);
});

step!(code_still_pairs, |w, a| {
    let pair = w.secure.pair.as_ref().expect("a pairing host");
    let joiner = GroupDir::new(pair.joiner_dir.path());
    assert_eq!(join_at(&joiner, pair.host.code(), "tablet", None).expect("the code still works"), 2);
});

// ---------------------------------------------------------------------------------------------
// Task output between nodes over a relay on plain http

pub(crate) fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("a runtime")
}

step!(two_nodes_over_relay, |w, a| {
    let rt = runtime();
    let (a, b, recorder, relay) = rt.block_on(async {
        let mut config = iroh_relay::server::ServerConfig::default();
        config.relay = Some(iroh_relay::server::RelayConfig::new(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))));
        let relay = iroh_relay::server::Server::spawn(config).await.expect("a relay on plain http");
        let relay_addr = relay.http_addr().expect("the relay's http address");
        // Both nodes reach the relay through the recording proxy, and have no other transport.
        let recorder = Recorder::start(relay_addr);
        let url = format!("http://127.0.0.1:{}", recorder.port);
        let (ka, kb) = (DeviceKey::generate(), DeviceKey::generate());
        let (_, state) = group_of(&[(&ka, "desktop"), (&kb, "tablet")]);
        let net = NetConfig::default().with_relay(RelayChoice::Own(vec![url.clone()]));
        let a = make_side("desktop", ka, state.clone(), &net, Strategy::Relay, true).await;
        let b = make_side("tablet", kb, state, &net, Strategy::Relay, true).await;
        // The nodes publish the relay they are attached to once they are online.
        let (a_addr, b_addr) = (a.node.addr().await, b.node.addr().await);
        assert!(a_addr.relay.is_some() && a_addr.direct.is_empty(), "{a_addr:?}");
        assert!(b_addr.relay.is_some() && b_addr.direct.is_empty(), "{b_addr:?}");
        a.net.set_peers(vec![b_addr]);
        b.net.set_peers(vec![a_addr]);
        (a, b, recorder, relay)
    });
    w.secure.relay = Some(RelayScene {
        a: Entered::new(a, &rt),
        b: Entered::new(b, &rt),
        recorder,
        chunk_bytes: 0,
        _relay: Entered::new(relay, &rt),
        rt,
    });
});

step!(each_sends_chunk, |w, a| {
    let marker = w.secure.marker.clone();
    let s = w.secure.relay.as_mut().expect("nodes over a relay");
    let (a_id, b_id) = (s.a.id(), s.b.id());
    let (c1, c2) = (chunk(&marker, 0), chunk(&marker, 1));
    s.chunk_bytes = c1.bytes.len() + c2.bytes.len();
    let (a_net, b_net) = (s.a.net.clone(), s.b.net.clone());
    s.rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(60), async {
            a_net.output(&b_id, c1).await.expect("the desktop's chunk is acknowledged");
            b_net.output(&a_id, c2).await.expect("the tablet's chunk is acknowledged");
        })
        .await
        .expect("both chunks were delivered in time");
    });
    // The relay proxy's copy threads append after the bytes were forwarded.
    std::thread::sleep(Duration::from_millis(200));
});

step!(each_receives, |w, a| {
    let marker = w.secure.marker.clone();
    let s = w.secure.relay.as_mut().expect("nodes over a relay");
    let (a_rx, b_rx) = (&mut s.a.received, &mut s.b.received);
    s.rt.block_on(async {
        let got_b = tokio::time::timeout(Duration::from_secs(10), b_rx.recv()).await.unwrap().expect("a chunk");
        let got_a = tokio::time::timeout(Duration::from_secs(10), a_rx.recv()).await.unwrap().expect("a chunk");
        for got in [got_a, got_b] {
            assert!(contains(&got.bytes, marker.as_bytes()), "the receiver reads the marker in clear");
        }
    });
});

step!(relay_larger_than_chunks, |w, a| {
    let s = w.secure.relay.as_ref().expect("nodes over a relay");
    let c = s.recorder.snapshot();
    assert!(
        c.to_server.len() > s.chunk_bytes && c.to_client.len() > s.chunk_bytes,
        "the proxy carried {}+{} bytes for {} bytes of chunks",
        c.to_server.len(),
        c.to_client.len(),
        s.chunk_bytes
    );
});

step!(relay_http_present, |w, a| {
    let c = w.secure.relay.as_ref().expect("nodes over a relay").recorder.snapshot();
    assert!(contains(&c.to_server, b"HTTP/1.1"), "the proxy did not see the relay's http request");
});

step!(relay_lacks_marker, |w, a| {
    let c = w.secure.relay.as_ref().expect("nodes over a relay").recorder.snapshot();
    assert!(c.total() > 0);
    assert!(!c.any_contains(w.secure.marker.as_bytes()), "the marker is readable on the relay connection");
});

// ---------------------------------------------------------------------------------------------
// Who may connect

step!(three_devices, |w, a| {
    let rt = runtime();
    let (recovery, a, b, third, a_addr, third_addr) = rt.block_on(async {
        let (ka, kb, kt) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
        let (recovery, state) = group_of(&[(&ka, "desktop"), (&kb, "tablet")]);
        // The third device has a group of its own: it is not on the list of the first two.
        let (_, other_state) = group_of(&[(&kt, "stranger")]);
        let net = NetConfig::default().with_relay(RelayChoice::None).with_bind("127.0.0.1:0".parse().unwrap());
        let a = make_side("desktop", ka, state.clone(), &net, Strategy::Any, false).await;
        let b = make_side("tablet", kb, state, &net, Strategy::Any, false).await;
        let third = make_side("stranger", kt, other_state, &net, Strategy::Any, false).await;
        let (a_addr, b_addr, third_addr) = (a.node.addr().await, b.node.addr().await, third.node.addr().await);
        a.net.set_peers(vec![b_addr.clone()]);
        b.net.set_peers(vec![a_addr.clone()]);
        third.net.set_peers(vec![a_addr.clone()]);
        (recovery, a, b, third, a_addr, third_addr)
    });
    w.secure.lan = Some(LanScene {
        recovery,
        a: Entered::new(a, &rt),
        b: Entered::new(b, &rt),
        third: Entered::new(third, &rt),
        a_addr,
        third_addr,
        outcome: None,
        sent_ok: 0,
        rt,
    });
});

step!(third_sends, |w, a| {
    let marker = w.secure.marker.clone();
    let s = w.secure.lan.as_mut().expect("three devices");
    let (net, to) = (s.third.net.clone(), s.a.id());
    s.outcome = Some(s.rt.block_on(async { net.output(&to, chunk(&marker, 0)).await }));
});

step!(second_sends_then_removed, |w, a| {
    let s = w.secure.lan.as_mut().expect("three devices");
    let (net, to, b_id) = (s.b.net.clone(), s.a.id(), s.b.id());
    s.rt.block_on(async { net.output(&to, chunk("first", 0)).await }).expect("a member is answered");
    s.sent_ok += 1;
    // The first node now holds the list of the next epoch, signed with the recovery code, without the second.
    s.a.membership.update(|state| state.remove_with_code(&s.recovery, &[b_id], 3)).expect("a removal with the code");
    assert!(!s.a.membership.admits(&b_id));
});

step!(second_sends_again, |w, a| {
    let s = w.secure.lan.as_mut().expect("three devices");
    let (net, to) = (s.b.net.clone(), s.a.id());
    s.outcome = Some(s.rt.block_on(async { net.output(&to, chunk("second", 1)).await }));
});

fn assert_refused(outcome: &Option<Result<(), NetError>>) {
    match outcome.as_ref().expect("a call was made") {
        Err(NetError::Refused(why)) => assert!(why.contains("not a member"), "{why}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

step!(call_refused_not_member, |w, a| {
    assert_refused(&w.secure.lan.as_ref().expect("three devices").outcome);
});

step!(first_received_nothing, |w, a| {
    let s = w.secure.lan.as_mut().expect("three devices");
    assert!(s.a.received.try_recv().is_err(), "the first node handled a request of a device outside the list");
});

step!(first_received_one, |w, a| {
    let s = w.secure.lan.as_mut().expect("three devices");
    assert!(s.a.received.try_recv().is_ok(), "the member's first chunk arrived");
    assert!(s.a.received.try_recv().is_err(), "nothing arrived after the removal");
});

step!(first_calls_second_at_third, |w, a| {
    let s = w.secure.lan.as_mut().expect("three devices");
    // The first node believes the second device lives at the third device's address.
    let mut at = s.third_addr.clone();
    at.device = s.b.id();
    s.a.net.set_peers(vec![at]);
    let (net, to) = (s.a.net.clone(), s.b.id());
    s.outcome = Some(s.rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(30), net.output(&to, chunk("impostor", 0)))
            .await
            .unwrap_or_else(|_| Err(NetError::Io("no answer in time".into())))
    }));
    let _ = &s.a_addr;
});

step!(call_fails, |w, a| {
    let s = w.secure.lan.as_ref().expect("three devices");
    assert!(s.outcome.as_ref().expect("a call was made").is_err(), "the call must not succeed");
});

step!(third_received_nothing, |w, a| {
    let s = w.secure.lan.as_mut().expect("three devices");
    assert!(s.third.received.try_recv().is_err(), "the other key's device handled the request");
});

// ---------------------------------------------------------------------------------------------
// Session remotes

step!(session_remote, |w, a| {
    let quoted = regex::Regex::new(r#""([^"]*)""#).unwrap();
    w.secure.remotes = quoted
        .captures_iter(&a[0])
        .map(|c| RemoteCase { url: c[1].to_owned(), refused: false, message: String::new() })
        .collect();
    assert!(!w.secure.remotes.is_empty(), "no remote in the step");
});

step!(open_store, |w, a| {
    for case in &mut w.secure.remotes {
        let scratch = TempDir::new("store");
        let git_dir = scratch.path().join("session.git");
        let cli =
            RemoteSpec::git_cli(case.url.clone(), Auth::basic("user", "[REDACTED_SECRET]"), &git_dir).open().err();
        match cli {
            Some(StoreError::Invalid(m)) if m.contains("refused") => {
                case.refused = true;
                case.message = m;
                // The smart HTTP store refuses on its first request, before it opens a connection.
                let http = RemoteSpec::http(case.url.clone(), Auth::basic("user", "[REDACTED_SECRET]"))
                    .open()
                    .expect("the smart HTTP store is created")
                    .read("refs/taco/group/lease");
                assert!(
                    matches!(&http, Err(StoreError::Invalid(m)) if m.contains("refused")),
                    "{}: the smart HTTP adapter did not refuse: {http:?}",
                    case.url
                );
            }
            // An accepted remote is not contacted: only the policy and the creation of the store ran.
            None => case.refused = false,
            Some(other) => panic!("{}: the git adapter failed for another reason: {other:?}", case.url),
        }
    }
});

step!(remote_is, |w, a| {
    assert!(!w.secure.remotes.is_empty(), "no remote was opened");
    for case in &w.secure.remotes {
        match a[0].as_str() {
            "refused" => {
                assert!(case.refused, "{} was accepted", case.url);
                assert!(case.message.contains("https") || case.message.contains("helper"), "{}", case.message);
            }
            "accepted" => assert!(!case.refused, "{} was refused: {}", case.url, case.message),
            other => panic!("unknown result {other}"),
        }
    }
});

// ---------------------------------------------------------------------------------------------
// The peer list on the git remote

step!(peer_remote_of_two, |w, a| {
    let dir = TempDir::new("peers");
    let bare = dir.path().join("remote.git");
    let ok =
        std::process::Command::new("git").args(["init", "-q", "--bare"]).arg(&bare).status().expect("git").success();
    assert!(ok, "git init --bare");
    let keys = vec![DeviceKey::generate(), DeviceKey::generate()];
    let (_, state) = group_of(&[(&keys[0], "desktop"), (&keys[1], "tablet")]);
    let gid = state.group();
    let url = bare.to_string_lossy().into_owned();
    let remotes = (0..2)
        .map(|i| {
            let git_dir = dir.path().join(format!("node{i}.git"));
            taco_node_runner::peerlist::PeerRemote::new(&url, None, &git_dir, &gid).expect("a peer remote")
        })
        .collect();
    w.secure.peers = Some(PeerScene {
        _dir: dir,
        bare,
        gid,
        keys,
        state,
        remotes,
        addrs: Vec::new(),
        blob: Vec::new(),
        plain: Vec::new(),
    });
});

step!(each_publishes_marker_address, |w, a| {
    let marker = w.secure.marker.clone();
    let s = w.secure.peers.as_mut().expect("a peer remote");
    let mut list = taco_net::PeerList::new();
    for (i, key) in s.keys.iter().enumerate() {
        let addr = PeerAddr {
            device: key.id(),
            relay: Some(format!("https://{}.example/", marker.to_lowercase())),
            direct: vec![format!("192.0.2.{}:4433", 77 + i).parse().unwrap()],
        };
        s.remotes[i].publish(key, &s.state, addr.clone(), 10 + i as u64).expect("the address is published");
        list.publish(key, addr.clone(), 10 + i as u64).unwrap();
        s.addrs.push(addr);
    }
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(&s.bare)
        .args(["cat-file", "blob", &taco_net::peers_ref(&s.gid)])
        .output()
        .expect("git");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    s.blob = out.stdout;
    // What an earlier version stored: the same records, not encrypted.
    s.plain = list.to_bytes().unwrap();
});

step!(peers_ref_is_age, |w, a| {
    let s = w.secure.peers.as_ref().expect("a peer remote");
    assert!(taco_net::is_encrypted(&s.blob), "the peers ref does not point at an age file");
    assert!(s.blob.len() > 200, "{} bytes", s.blob.len());
});

step!(peers_blob_lacks_marker_and_ip, |w, a| {
    let s = w.secure.peers.as_ref().expect("a peer remote");
    // The addresses are stored as bytes (postcard), not as text, so both forms are looked for.
    let needles: Vec<(&str, Vec<u8>)> = vec![
        ("the marker", w.secure.marker.to_lowercase().into_bytes()),
        ("the relay URL scheme", b"https://".to_vec()),
        ("the first IP address as text", b"192.0.2.77".to_vec()),
        ("the first IP address as bytes", vec![192, 0, 2, 77]),
        ("the second IP address as bytes", vec![192, 0, 2, 78]),
    ];
    for (what, needle) in needles {
        assert!(!contains(&s.blob, &needle), "the peers ref holds {what} in clear");
    }
});

step!(peers_plain_list_has_marker_and_ip, |w, a| {
    let s = w.secure.peers.as_ref().expect("a peer remote");
    assert!(contains(&s.plain, w.secure.marker.to_lowercase().as_bytes()), "the control list has no marker");
    assert!(contains(&s.plain, &[192, 0, 2, 77]), "the control list has no address");
});

step!(each_reads_the_other, |w, a| {
    let s = w.secure.peers.as_ref().expect("a peer remote");
    for i in 0..2 {
        let seen = s.remotes[i].peers(&s.keys[i], &s.state).expect("the list is read");
        assert_eq!(seen.len(), 2, "device {i}");
        assert!(seen.contains(&s.addrs[1 - i]), "device {i} did not read the other's address");
    }
});

// ---------------------------------------------------------------------------------------------
// The bundle server

step!(bundle_next_to_group, |w, a| {
    let root = TempDir::new("bundle");
    let dist = root.path().join("dist");
    let group = root.path().join("group");
    std::fs::create_dir_all(&dist).unwrap();
    std::fs::create_dir_all(&group).unwrap();
    std::fs::write(dist.join("index.html"), "<p>taco bundle</p>").unwrap();
    std::fs::write(group.join("group.key"), format!("{}\n", w.secure.marker)).unwrap();
    std::fs::write(dist.join("secret.txt.bak"), "").unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    taco_node_runner::web::serve_static(listener, dist).expect("the bundle server");
    w.secure.bundle = Some(BundleCase { _dir: root, answers: vec![("addr".into(), addr.port(), Vec::new())] });
});

step!(request_bundle_and_group, |w, a| {
    let case = w.secure.bundle.as_mut().expect("a bundle server");
    let port = case.answers[0].1;
    case.answers.clear();
    for path in
        ["/", "/index.html", "/../group/group.key", "/group.key", "/%2e%2e/group/group.key", "//group/group.key"]
    {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: example.invalid\r\nConnection: close\r\n\r\n").unwrap();
        let mut answer = Vec::new();
        let _ = s.read_to_end(&mut answer);
        let status =
            String::from_utf8_lossy(&answer).split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        case.answers.push((path.to_owned(), status, answer));
    }
});

step!(bundle_served, |w, a| {
    let case = w.secure.bundle.as_ref().expect("a bundle server");
    for (path, status, body) in &case.answers {
        if path == "/" || path == "/index.html" {
            assert_eq!(*status, 200, "{path}");
            assert!(contains(body, b"taco bundle"), "{path}");
        } else {
            assert_eq!(*status, 404, "{path} must not be served");
        }
    }
});

step!(no_answer_has_marker, |w, a| {
    let case = w.secure.bundle.as_ref().expect("a bundle server");
    for (path, _, body) in &case.answers {
        assert!(!contains(body, w.secure.marker.as_bytes()), "the answer to {path} holds the marker");
    }
});

// ---------------------------------------------------------------------------------------------

/// The step definitions of the encrypted traffic feature, added to the collection.
pub fn add(c: cucumber::step::Collection<TacoWorld>) -> cucumber::step::Collection<TacoWorld> {
    use regex::Regex;
    type Run = for<'a> fn(&'a mut TacoWorld, Context) -> LocalBoxFuture<'a, ()>;
    let re = |p: &str| Regex::new(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let q = r#""(.*)""#;
    let steps: Vec<(String, Run)> = vec![
        (format!(r"^the planted marker is {q}$"), planted_marker),
        (r"^the marker is sent as plain text through a recording proxy$".into(), send_plain),
        (r"^the recording contains the marker$".into(), plain_recording_has_marker),
        (r"^a device shows a pairing code on the local network$".into(), host_shows_code),
        (r"^a new device named after the marker pairs through a recording proxy$".into(), join_through_proxy),
        (r"^the pairing succeeds and both devices list each other$".into(), pairing_succeeds),
        (r"^the recording of the pairing carries at least (\d+) bytes in each direction$".into(), pairing_bytes),
        (r"^the recording of the pairing does not contain the marker$".into(), pairing_lacks_marker),
        (r"^the recording of the pairing does not contain any part of the code$".into(), pairing_lacks_code),
        (
            r"^a device shows a pairing code through a relay that runs in the test and on the local network$".into(),
            host_shows_code_relay_and_lan,
        ),
        (
            r"^a new device named after the marker pairs while the local network path is unreachable$".into(),
            join_with_lan_unreachable,
        ),
        (r"^the recording of the pairing holds the relay's plain http request$".into(), pairing_has_relay_http),
        (r"^a stranger sends a join request in the clear to the pairing port$".into(), stranger_sends),
        (r"^the stranger receives no answer$".into(), stranger_no_answer),
        (r"^the host still lists one device$".into(), host_lists_one),
        (r"^the code still pairs a new device$".into(), code_still_pairs),
        (
            r"^two nodes of one group that reach each other only through a relay on plain http$".into(),
            two_nodes_over_relay,
        ),
        (r"^each node sends the other a chunk of task output containing the marker$".into(), each_sends_chunk),
        (r"^each node receives the chunk it was sent$".into(), each_receives),
        (r"^the recording of the relay traffic is larger than the two chunks$".into(), relay_larger_than_chunks),
        (r"^the relay's plain http request is in the recording$".into(), relay_http_present),
        (r"^the recording of the relay traffic does not contain the marker$".into(), relay_lacks_marker),
        (r"^two nodes of one group and a third device that is not on the signed list$".into(), three_devices),
        (r"^the third device sends a chunk containing the marker to the first node$".into(), third_sends),
        (
            r"^the second node sends a chunk to the first node and then is removed from the list$".into(),
            second_sends_then_removed,
        ),
        (r"^the second node sends another chunk to the first node$".into(), second_sends_again),
        (r"^the call is refused because the device is not a member of the group$".into(), call_refused_not_member),
        (r"^the first node received nothing$".into(), first_received_nothing),
        (r"^the first node received exactly one chunk$".into(), first_received_one),
        (
            r"^the first node calls the second node at the address of the third device$".into(),
            first_calls_second_at_third,
        ),
        (r"^the call fails$".into(), call_fails),
        (r"^the third device received nothing$".into(), third_received_nothing),
        (r"^the session remotes? (.+)$".into(), session_remote),
        (r"^a session store is opened for each of them$".into(), open_store),
        (r"^each of them is (refused|accepted)$".into(), remote_is),
        (r"^a bundle folder next to a group folder that holds the marker$".into(), bundle_next_to_group),
        (r"^the bundle is requested, and so are the group's files by path$".into(), request_bundle_and_group),
        (
            r"^a git remote on this machine that holds the peer list of a group of two devices$".into(),
            peer_remote_of_two,
        ),
        (
            r"^each device publishes an address that names the marker and an IP address$".into(),
            each_publishes_marker_address,
        ),
        (r"^the peers ref points at an encrypted file$".into(), peers_ref_is_age),
        (
            r"^the stored peer list contains neither the marker nor the IP addresses in clear$".into(),
            peers_blob_lacks_marker_and_ip,
        ),
        (r"^the same list without encryption contains both$".into(), peers_plain_list_has_marker_and_ip),
        (r"^each device reads the address of the other one back$".into(), each_reads_the_other),
        (r"^the bundle is served$".into(), bundle_served),
        (r"^no answer contains the marker$".into(), no_answer_has_marker),
    ];
    let mut c = c;
    for (pattern, run) in steps {
        c = c.given(None, re(&pattern), run).when(None, re(&pattern), run).then(None, re(&pattern), run);
    }
    c
}
