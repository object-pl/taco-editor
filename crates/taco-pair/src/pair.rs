//! Pairing a device with a code (spec 11.1): through a relay and on the local network at once.
//!
//! The introducer ([`PairHost`]) shows the pairing code as text and as a QR code. While it is shown
//! the code is served on two paths, and each joins the same exchange ([`Exchange`]):
//!
//! - through iroh ([`crate::net`]): an endpoint with a key made for this code, attached to the relay
//!   of the device's settings (`network.relay`, the file `relay` of the node's folder, `public` by
//!   default). The joining device dials it through that relay, or directly when the network lets it.
//!   Nothing listens on a port of the introducer, so no firewall rule is needed. This is the path for
//!   devices on different networks, and on Windows the one that works without asking for a rule.
//! - over TCP: a port on all interfaces (`lan=IP:PORT`), for two devices on one network without the
//!   internet. A firewall of the introducer blocks it unless a rule lets it in.
//!
//! [`PairHost::start`] opens the TCP port alone, as earlier versions did; the editor and the tray use
//! [`PairHost::start_with`] with both. The code (`taco-pair:1:...`) carries the group, the
//! introducer's device id, a one-time token, the expiry and the hints of the paths: `lan=IP:PORT`
//! for TCP, `node=<endpoint id>`, `relay=URL` and `addr=IP:PORT` for iroh. A code of an earlier
//! version has `lan=` alone and pairs over TCP; an earlier joining device reads `lan=` of a new code
//! and ignores the rest. The joining device ([`join`], [`join_with`]) types, pastes or scans the
//! code, starts every path the code names at the same time and keeps the first grant; one path that
//! fails does not hold up the other. When none reaches the introducer, the error says what to check
//! ([`UNREACHABLE`]) in its first line and lists each path with its error in the second. The
//! endpoint and the port close when a device joined, when the code expired or when the host is
//! dropped (the window is closed).
//!
//! The joining device sends a join request signed with its own key and gets the grant: the group
//! state with an `Add` of the new device that the introducer signed with its device key. The
//! process that holds the group folder signs it ([`crate::writer`]): the editor or the tray when no
//! node runs, the node otherwise, asked through the inbox. The checks are
//! `taco_identity::Pairing`'s: the token works once, the code expires, a wrong token leaves the
//! code usable. Requests of both paths are answered one at a time, so a device that reaches the
//! introducer both ways is added once; the slower path is told that the code was used.
//!
//! A device that joins from a machine an earlier member was added from is added as a new device;
//! [`Joined::same_machine`] names the earlier entry so the window can say so. The earlier entry
//! leaves only with the recovery code.
//!
//! A TCP frame is a 4-byte big-endian length and the bytes; over iroh one request and one answer of
//! the `taco/pair-sealed/1` service carry the same bytes. Every frame is sealed with a key made
//! from the code's token (`taco_identity::pairchannel`, XChaCha20-Poly1305), so the stream is
//! encrypted and the peer is authenticated by knowing the code: a bystander on the network reads
//! random bytes, and a connection whose first frame was not sealed with the token is closed
//! without an answer. Over iroh the QUIC connection is encrypted as well, and the joining device
//! checks that the endpoint holds the key the code names. Inside, the request is signed by the new
//! device and carries the token; the answer starts with 1 and the grant, or with 0 and a message.
//! The grant holds no secret. The grant is followed by the introductions: where the
//! introducer's node and the nodes it knows can be reached (`GroupDir::introductions`, from
//! `self.addr`, `peers.txt` and `peers.known`). The joining device keeps them in `peers.known`, which
//! its node reads at start, so it finds the group without a `peers.txt`. An introducer of an earlier
//! version sends the grant alone and an earlier joining device ignores the rest; both cases pair as
//! before.
//!
//! `taco_net::join` (`taco/pair/1`) is a different exchange: the unsealed one that `taco-node`
//! offers to a browser with the code in `pair.code` (`docs/web.md`). A browser does not pair with
//! the code of the editor or the tray.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

use taco_identity::{
    DeviceEntry, DeviceId, DeviceKey, GroupState, IdentityError, JoinGrant, JoinRequest, MachineHint, Pairing,
    PairingOffer, Signed,
};

use crate::identity::{GroupDir, Identity, unix_now};
use crate::writer::Change;

/// How long a pairing code works.
pub const CODE_TTL_SECS: u64 = 300;
const MAX_FRAME: usize = 256 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the joining device waits for its grant: the introducer may ask its node to sign the
/// `Add` ([`crate::writer::ANSWER_WAIT`]).
pub const GRANT_WAIT: Duration = Duration::from_secs(20);

fn bad(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn read_frame(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(bad("the frame is too large"));
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

fn write_frame(stream: &mut TcpStream, bytes: &[u8]) -> io::Result<()> {
    stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
    stream.write_all(bytes)?;
    stream.flush()
}

/// The address other devices on the network reach this one at: the interface a packet to the
/// outside would leave by (no packet is sent), or `TACO_PAIR_HOST`.
pub fn lan_address() -> IpAddr {
    if let Some(h) = std::env::var("TACO_PAIR_HOST").ok().and_then(|h| h.trim().parse().ok()) {
        return h;
    }
    UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("192.0.2.1:9").map(|()| s))
        .and_then(|s| s.local_addr())
        .map(|a| a.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

/// A device that joined while the code was shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Joined {
    pub device: DeviceId,
    pub name: String,
    /// A member that was added from the same machine: the device may be that one again, under a
    /// new key. It stays a member until the recovery code removes it.
    pub same_machine: Option<DeviceEntry>,
}

/// The paths over iroh: through the relay, or directly when the two devices see each other.
#[derive(Clone, Debug, Default)]
pub struct NetPaths {
    /// The relay setting, the text of `network.relay` (`public`, `public-nearest`, `none` or the
    /// URLs of relays of your own); `None` is `public`. The joining device uses the relay the code
    /// names and this one only when the code names none.
    pub relay: Option<String>,
    /// No IP transport on the endpoint: everything goes through the relay (tests, `--paths relay`).
    pub relay_only: bool,
    /// A last change to the iroh endpoint before it starts. A test with a relay in the process
    /// trusts the relay's certificate here.
    #[cfg(not(target_arch = "wasm32"))]
    pub endpoint: Option<fn(iroh::endpoint::Builder) -> iroh::endpoint::Builder>,
    /// The idle limit of the QUIC connection; `None` keeps iroh's (30 s). A test sets a short one
    /// to show that the keep-alives hold a connection open while the introducer waits.
    pub idle_timeout: Option<std::time::Duration>,
}

/// How the introducer can be reached while its code is shown.
#[derive(Clone, Debug)]
pub struct HostOptions {
    /// The address the `lan=` hint names (see [`lan_address`]).
    pub advertise: IpAddr,
    /// The TCP port; 0 picks a free one.
    pub port: u16,
    pub ttl_secs: u64,
    /// Open the TCP port on the local network.
    pub lan: bool,
    /// Serve the code over iroh too (the default of the app and the tray).
    pub net: Option<NetPaths>,
}

impl HostOptions {
    /// The TCP port only, as `PairHost::start` has always done.
    pub fn lan(advertise: IpAddr, port: u16, ttl_secs: u64) -> Self {
        Self { advertise, port, ttl_secs, lan: true, net: None }
    }

    /// The TCP port and the relay with the relay setting `relay`. A loopback `advertise` (tests, a
    /// machine with no network) keeps the pairing on this machine: no relay either. So does the
    /// setting `none`: without a relay the iroh path could only go where the TCP port goes, and the
    /// endpoint would still probe the router for port mappings.
    pub fn everywhere(advertise: IpAddr, port: u16, ttl_secs: u64, relay: Option<String>) -> Self {
        let no_relay = relay.as_deref().is_some_and(|r| r.trim() == "none");
        let net = (!advertise.is_loopback() && !no_relay).then(|| NetPaths { relay, ..NetPaths::default() });
        Self { advertise, port, ttl_secs, lan: true, net }
    }
}

/// One pairing as the introducer answers it, the same for every path: a request frame in, the
/// sealed answer out. The code works once, so the paths share it.
pub(crate) struct Exchange {
    offer: PairingOffer,
    state: Arc<RwLock<GroupState>>,
    dir: GroupDir,
    pairing: Mutex<Pairing>,
    joined: Sender<Joined>,
    stop: Arc<AtomicBool>,
    done: AtomicBool,
}

impl Exchange {
    /// Whether the code still takes requests: shown, not expired, nobody joined with it yet.
    pub(crate) fn open(&self) -> bool {
        !self.stop.load(Ordering::Relaxed) && !self.done.load(Ordering::Relaxed) && unix_now() <= self.offer.expires_at
    }

    /// A device joined with this code.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn joined_here(&self) -> bool {
        self.done.load(Ordering::Relaxed)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn state_snapshot(&self) -> GroupState {
        self.state.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The sealed answer to one request frame, or `None` for a frame that was not sealed with this
    /// code's key: not someone who was given the code. Such a frame gets no answer and leaves the
    /// code usable. Requests are answered one at a time.
    pub(crate) fn answer(&self, request_frame: &[u8]) -> Option<Vec<u8>> {
        let request = self.offer.open_request(request_frame).ok()?;
        let mut pairing = self.pairing.lock().unwrap_or_else(|e| e.into_inner());
        let answer = serve(&request, &self.state, &self.dir, &mut pairing);
        let reply = match &answer {
            Ok((grant, _)) => [&[1u8][..], grant].concat(),
            Err(e) => [&[0u8][..], e.to_string().as_bytes()].concat(),
        };
        let sealed = self.offer.seal_answer(request_frame, &reply).ok();
        if let Ok((_, joined)) = answer {
            self.done.store(true, Ordering::Relaxed);
            let _ = self.joined.send(joined);
        }
        sealed
    }
}

/// The introducer's side of one pairing: a TCP listener on its own thread and an iroh endpoint on
/// another, both answering through one [`Exchange`].
pub struct PairHost {
    code: String,
    expires_at: u64,
    qr: Option<taco_identity::QrMatrix>,
    joined: Receiver<Joined>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    #[cfg(not(target_arch = "wasm32"))]
    net: Option<crate::net::HostNet>,
    unavailable: Vec<String>,
}

impl PairHost {
    /// Starts listening on the local network only. Any member that did not join as a browser can
    /// pair a device. `advertise` is the address the code names (see [`lan_address`]); `port` 0
    /// picks a free one.
    pub fn start(identity: &Identity, advertise: IpAddr, port: u16, ttl_secs: u64) -> io::Result<PairHost> {
        Self::start_with(identity, &HostOptions::lan(advertise, port, ttl_secs))
    }

    /// Starts the paths `options` names. A path that cannot start is left out of the code and
    /// named by [`unavailable`](Self::unavailable); only when none starts is this an error.
    pub fn start_with(identity: &Identity, options: &HostOptions) -> io::Result<PairHost> {
        let me = identity.state().read().unwrap_or_else(|e| e.into_inner()).member(&identity.device_id());
        if me.is_none_or(|m| m.browser) {
            return Err(bad("this device cannot add devices to the group"));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let mut hints = Vec::new();
        let mut unavailable = Vec::new();
        let listener = if options.lan {
            match lan_listener(options.advertise, options.port) {
                Ok((listener, addr)) => {
                    hints.push(format!("lan={addr}"));
                    Some(listener)
                }
                Err(e) => {
                    unavailable.push(format!("local network: {e}"));
                    None
                }
            }
        } else {
            None
        };
        #[cfg(not(target_arch = "wasm32"))]
        let net = match &options.net {
            Some(paths) => match crate::net::HostNet::bind(paths, stop.clone()) {
                Ok(net) => {
                    hints.extend(net.hints().iter().cloned());
                    Some(net)
                }
                Err(e) => {
                    unavailable.push(format!("relay: {e}"));
                    None
                }
            },
            None => None,
        };
        #[cfg(not(target_arch = "wasm32"))]
        let any_net = net.is_some();
        #[cfg(target_arch = "wasm32")]
        let any_net = false;
        if listener.is_none() && !any_net {
            return Err(io::Error::other(format!("the pairing could not start: {}", unavailable.join("; "))));
        }
        let group = identity.state().read().unwrap_or_else(|e| e.into_inner()).group();
        let pairing = Pairing::start(group, identity.device_id(), hints, unix_now(), options.ttl_secs);
        let offer = pairing.offer().clone();
        let code = offer.encode();
        let expires_at = offer.expires_at;
        let qr = offer.to_qr().ok();
        let (tx, joined) = mpsc::channel();
        let exchange = Arc::new(Exchange {
            offer,
            state: identity.state(),
            dir: identity.dir().clone(),
            pairing: Mutex::new(pairing),
            joined: tx,
            stop: stop.clone(),
            done: AtomicBool::new(false),
        });
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(net) = &net {
            net.serve(exchange.clone());
        }
        let thread = match listener {
            Some(listener) => Some(
                std::thread::Builder::new().name("taco-pair".into()).spawn(move || serve_lan(listener, &exchange))?,
            ),
            None => None,
        };
        Ok(PairHost {
            code,
            expires_at,
            qr,
            joined,
            stop,
            thread,
            #[cfg(not(target_arch = "wasm32"))]
            net,
            unavailable,
        })
    }

    /// The paths that could not start, each with why, for a line in the window. Empty when all
    /// that were asked for run.
    pub fn unavailable(&self) -> &[String] {
        &self.unavailable
    }

    /// The text of the pairing code.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// Unix seconds when the code stops working.
    pub fn expires_at(&self) -> u64 {
        self.expires_at
    }

    /// The code as a QR matrix, when it could be made.
    pub fn qr(&self) -> Option<&taco_identity::QrMatrix> {
        self.qr.as_ref()
    }

    /// The device that joined, once it has.
    pub fn joined(&self) -> Option<Joined> {
        self.joined.try_recv().ok()
    }
}

impl Drop for PairHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        #[cfg(not(target_arch = "wasm32"))]
        drop(self.net.take());
    }
}

/// The TCP listener of a code and the address the code names.
fn lan_listener(advertise: IpAddr, port: u16) -> io::Result<(TcpListener, SocketAddr)> {
    // A code that names a loopback address (tests, one machine) opens no port to the network.
    let bind_ip = if advertise.is_loopback() { advertise } else { IpAddr::V4(Ipv4Addr::UNSPECIFIED) };
    let listener = TcpListener::bind((bind_ip, port))?;
    listener.set_nonblocking(true)?;
    let addr = SocketAddr::new(advertise, listener.local_addr()?.port());
    Ok((listener, addr))
}

/// The TCP side of the introducer: one connection at a time until the exchange closes.
fn serve_lan(listener: TcpListener, exchange: &Exchange) {
    while exchange.open() {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                let Ok(request_frame) = read_frame(&mut stream) else { continue };
                if let Some(sealed) = exchange.answer(&request_frame) {
                    let _ = write_frame(&mut stream, &sealed);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

fn serve(
    bytes: &[u8],
    state: &Arc<RwLock<GroupState>>,
    dir: &GroupDir,
    pairing: &mut Pairing,
) -> io::Result<(Vec<u8>, Joined)> {
    let request = Signed::<JoinRequest>::from_bytes(bytes).map_err(|e| bad(e.to_string()))?;
    // The checks of the code first, on what this process holds: a stranger reaches no writer.
    let candidate = {
        let guard = state.read().unwrap_or_else(|e| e.into_inner());
        pairing.inspect(&guard, &request, unix_now()).map_err(|e| bad(e.to_string()))?
    };
    // The writer of the group folder signs the `Add`: this process, or the node through its inbox.
    let change = Change::Add {
        device: candidate.device,
        name: candidate.name.clone(),
        machine: candidate.machine,
        browser: false,
    };
    let next = dir.change(change)?;
    let grant = pairing.grant_from(&next, &request, unix_now()).map_err(|e| bad(e.to_string()))?;
    let mut guard = state.write().unwrap_or_else(|e| e.into_inner());
    guard.merge(&next).map_err(|e| bad(e.to_string()))?;
    let introductions = dir.introductions(&guard, &candidate.device);
    Ok((
        grant.to_bytes_with(&introductions).map_err(|e| bad(e.to_string()))?,
        Joined { device: candidate.device, name: candidate.name, same_machine: candidate.same_machine },
    ))
}

/// The joining device's side: sends the request named by `code` and saves what the grant brings
/// (`group.state`, `peers.known`) in `dir`. Returns the number of devices now in the group.
pub fn join(dir: &GroupDir, code: &str, name: &str) -> io::Result<usize> {
    join_at(dir, code, name, None)
}

/// [`join`] with the address to connect to given instead of the one in the code (`Some`), for
/// a test that puts a recording proxy between the two devices.
pub fn join_at(dir: &GroupDir, code: &str, name: &str, connect_to: Option<SocketAddr>) -> io::Result<usize> {
    join_from(dir, code, name, connect_to, crate::machine::hint)
}

/// [`join_at`] with the machine hint given by `hint` (it gets the group id of the code) instead of
/// read from this machine, for a test that is a device with a known machine. The hint is only a
/// hint: the introducer tells the person when an earlier member was added from the same machine.
pub fn join_from(
    dir: &GroupDir,
    code: &str,
    name: &str,
    connect_to: Option<SocketAddr>,
    hint: impl FnOnce(&taco_identity::GroupId) -> Option<MachineHint>,
) -> io::Result<usize> {
    let options = JoinOptions { connect_to, ..JoinOptions::default() };
    join_with(dir, code, name, &options, hint)
}

/// Which paths the joining device tries. Each runs only when the code names it: `lan=` for the
/// local network, `node=` for iroh.
#[derive(Clone, Debug)]
pub struct JoinOptions {
    /// Connect to this address instead of the `lan=` of the code (a test with a proxy in between).
    pub connect_to: Option<SocketAddr>,
    pub lan: bool,
    pub net: Option<NetPaths>,
}

impl Default for JoinOptions {
    fn default() -> Self {
        Self { connect_to: None, lan: true, net: Some(NetPaths::default()) }
    }
}

/// The first line of the error when no path reached the other device.
pub const UNREACHABLE: &str = "The device that shows the code could not be reached. Check that both devices are online \
     and that the code is still shown on the other device (a code works once, for 5 minutes). On the same network, \
     the firewall of the device that shows the code may also block Taco.";

/// The local network path: the request over TCP, the sealed answer back.
fn call_lan(addr: SocketAddr, request_frame: &[u8]) -> io::Result<Vec<u8>> {
    let mut stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    write_frame(&mut stream, request_frame)?;
    // The introducer may ask its node to sign the `Add`.
    stream.set_read_timeout(Some(GRANT_WAIT))?;
    // No answer at all is not the device that showed the code (or the code is wrong).
    read_frame(&mut stream)
        .map_err(|e| io::Error::new(e.kind(), format!("no answer; is the code the one it shows? ({e})")))
}

/// What one path brought back: the answer opened with the code's key, or why there is none.
type PathResult = (String, io::Result<Vec<u8>>);

/// [`join_from`] with the paths chosen. The paths of the code run at the same time; the first grant
/// is kept. A path that fails does not hold up the others, and the error names every path tried.
///
/// A device whose key the group refuses (it was removed from the group, or it left and is still
/// listed) makes a new key and asks once more with the same code: a refused request leaves the code
/// usable, and the introducer is told that the new key comes from the machine of the old entry.
pub fn join_with(
    dir: &GroupDir,
    code: &str,
    name: &str,
    options: &JoinOptions,
    hint: impl FnOnce(&taco_identity::GroupId) -> Option<MachineHint>,
) -> io::Result<usize> {
    let machine = PairingOffer::decode(code).ok().and_then(|offer| hint(&offer.group));
    match join_once(dir, code, name, options, machine) {
        Err(e) if key_refused(&e) && dir.has_device() && !dir.has_group() => {
            dir.renew_device()?;
            join_once(dir, code, name, options, machine)
        }
        other => other,
    }
}

/// Whether the introducer refused this device's key itself: removed, or already in the list.
fn key_refused(e: &io::Error) -> bool {
    let text = e.to_string();
    text.starts_with(REFUSED)
        && [IdentityError::Removed.to_string(), IdentityError::AlreadyMember.to_string()]
            .iter()
            .any(|why| text.ends_with(why.as_str()))
}

/// The start of the error of a request the introducer answered with a refusal.
const REFUSED: &str = "the other device refused: ";

fn join_once(
    dir: &GroupDir,
    code: &str,
    name: &str,
    options: &JoinOptions,
    machine: Option<MachineHint>,
) -> io::Result<usize> {
    if dir.has_group() {
        return Err(bad("this device is already in a group; joining another would replace its keys and device list. \
             Move the group folder of this device away first if that is what you want"));
    }
    let offer = PairingOffer::decode(code).map_err(|e| bad(e.to_string()))?;
    if unix_now() > offer.expires_at {
        return Err(bad("the pairing code has expired; show a new one"));
    }
    let lan = match (options.lan, options.connect_to) {
        (false, _) => None,
        (true, Some(addr)) => Some(Ok(addr)),
        (true, None) => offer.hints.iter().find_map(|h| h.strip_prefix("lan=")).map(|hint| {
            hint.to_socket_addrs()
                .map_err(|e| bad(format!("{hint}: {e}")))?
                .next()
                .ok_or_else(|| bad(format!("{hint}: no address")))
        }),
    };
    #[cfg(not(target_arch = "wasm32"))]
    let net = options.net.as_ref().and_then(|paths| crate::net::endpoint_of(&offer).map(|peer| (peer, paths.clone())));
    #[cfg(target_arch = "wasm32")]
    let net: Option<(io::Result<()>, NetPaths)> = None;
    if lan.is_none() && net.is_none() {
        return Err(bad("the code has no address of the other device"));
    }
    let device: DeviceKey = dir.ensure_device()?;
    let request = offer.join_request_from(&device, name, machine).map_err(|e| bad(e.to_string()))?;
    let request_frame =
        offer.seal_request(&request.to_bytes().map_err(|e| bad(e.to_string()))?).map_err(|e| bad(e.to_string()))?;

    let (tx, rx) = mpsc::channel::<PathResult>();
    let mut paths = 0;
    match lan {
        Some(Ok(addr)) => {
            let (tx, frame) = (tx.clone(), request_frame.clone());
            std::thread::Builder::new()
                .name("taco-pair-join".into())
                .spawn(move || {
                    let _ = tx.send((format!("local network {addr}"), call_lan(addr, &frame)));
                })
                .map_err(|e| io::Error::other(format!("cannot start the local network path: {e}")))?;
            paths += 1;
        }
        Some(Err(e)) => {
            let _ = tx.send(("local network".into(), Err(e)));
            paths += 1;
        }
        None => {}
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((peer, net_paths)) = net {
        match peer {
            Ok(peer) => {
                let (tx, frame) = (tx.clone(), request_frame.clone());
                let label = match &peer.relay {
                    Some(url) => format!("relay {url}"),
                    None => "iroh (no relay in the code)".to_owned(),
                };
                std::thread::Builder::new()
                    .name("taco-pair-join-net".into())
                    .spawn(move || {
                        let deadline = GRANT_WAIT + IO_TIMEOUT * 2;
                        let _ = tx.send((label, crate::net::call(&peer, &net_paths, frame, deadline)));
                    })
                    .map_err(|e| io::Error::other(format!("cannot start the relay path: {e}")))?;
            }
            Err(e) => {
                let _ = tx.send(("relay".into(), Err(e)));
            }
        }
        paths += 1;
    }
    drop(tx);

    let mut failures = Vec::new();
    let mut refusal = None;
    for (label, result) in rx.iter().take(paths) {
        let sealed = match result {
            Ok(sealed) => sealed,
            Err(e) => {
                failures.push(format!("{label}: {e}"));
                continue;
            }
        };
        // An answer that does not open with the code's key is not from the device that showed it.
        let Ok(answer) = offer.open_answer(&request_frame, &sealed) else {
            failures
                .push(format!("{label}: the answer does not belong to this code; it is not the device that showed it"));
            continue;
        };
        match answer.split_first() {
            Some((1, grant)) => return keep_grant(dir, &offer, &device, grant),
            // Both paths may reach the introducer; the one that came second is told the code was used.
            // Wait for the other one before saying so.
            Some((_, message)) => refusal = Some(String::from_utf8_lossy(message).into_owned()),
            None => failures.push(format!("{label}: empty answer")),
        }
    }
    if let Some(message) = refusal {
        return Err(bad(format!("{REFUSED}{message}")));
    }
    Err(io::Error::new(io::ErrorKind::NotConnected, format!("{UNREACHABLE}\n{}", failures.join("; "))))
}

/// Saves what the grant brings and returns the number of devices now in the group.
fn keep_grant(dir: &GroupDir, offer: &PairingOffer, device: &DeviceKey, grant: &[u8]) -> io::Result<usize> {
    let (grant, introductions) = JoinGrant::from_bytes_with(grant).map_err(|e| bad(e.to_string()))?;
    let state = grant.open(device, &offer.group).map_err(|e| bad(e.to_string()))?;
    // Only members are kept, and not this device. The node starts when `group.state`
    // appears, so the addresses are written first.
    let known: Vec<_> =
        introductions.into_iter().filter(|i| i.device != device.id() && state.admits(&i.device)).collect();
    if !known.is_empty() {
        dir.save_known_peers(&known)?;
    }
    // No node runs on a folder without a group, so this process is the writer.
    dir.save_state(&state)?;
    Ok(state.members().map(|m| m.len()).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("taco-app-pair-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn wait_joined(host: &PairHost) -> Joined {
        for _ in 0..100 {
            if let Some(j) = host.joined() {
                return j;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("nobody joined");
    }

    #[test]
    fn a_device_joins_with_the_code_and_both_see_each_other() {
        let a = GroupDir::new(temp("a"));
        let b = GroupDir::new(temp("b"));
        a.create_group("desktop").unwrap();
        let ident_a = a.load().unwrap();
        // The loopback address keeps the test off the network.
        let host = PairHost::start(&ident_a, IpAddr::V4(Ipv4Addr::LOCALHOST), 0, 60).unwrap();
        assert!(host.code().starts_with("taco-pair:1:"));
        assert!(host.qr().is_some());
        let members = join(&b, host.code(), "tablet").unwrap();
        assert_eq!(members, 2);
        let joined = wait_joined(&host);
        assert_eq!(joined.name, "tablet");
        assert_eq!(joined.device, b.ensure_device().unwrap().id());
        // The introducer's shared state, its file and the joiner's file all list both devices.
        assert_eq!(ident_a.members().len(), 2);
        assert_eq!(a.load().unwrap().members().len(), 2);
        let ident_b = b.load().unwrap();
        assert_eq!(ident_b.members().len(), 2);
        assert_eq!(ident_b.state().read().unwrap().member(&joined.device).unwrap().added_by, [ident_a.device_id()]);
        // The code works once.
        let c = GroupDir::new(temp("c"));
        let again = join(&c, host.code(), "third");
        assert!(again.is_err());
        // The device that joined pairs the next one with its own key: there is no group key.
        let host_b = PairHost::start(&ident_b, IpAddr::V4(Ipv4Addr::LOCALHOST), 0, 60).unwrap();
        assert_eq!(join(&c, host_b.code(), "third").unwrap(), 3);
        for d in ["a", "b", "c"] {
            let _ = fs::remove_dir_all(temp(d));
        }
    }

    #[test]
    fn while_a_node_holds_the_folder_it_signs_the_add_through_its_inbox() {
        let a = GroupDir::new(temp("held-a"));
        let b = GroupDir::new(temp("held-b"));
        a.create_group("desktop").unwrap();
        let ident_a = a.load().unwrap();
        // The node of the introducer: it holds the lock and answers the inbox until a device joined.
        let lock = crate::writer::WriterLock::try_take(a.path()).unwrap().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let node = {
            let (a, stop) = (a.clone(), stop.clone());
            std::thread::spawn(move || {
                let key = a.ensure_device().unwrap();
                let mut state = a.read_state().unwrap();
                while !stop.load(Ordering::Relaxed) {
                    if crate::writer::process_inbox(a.path(), &mut state, &key, unix_now()) {
                        a.save_state(&state).unwrap();
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            })
        };
        let host = PairHost::start(&ident_a, IpAddr::V4(Ipv4Addr::LOCALHOST), 0, 60).unwrap();
        assert_eq!(join(&b, host.code(), "tablet").unwrap(), 2);
        stop.store(true, Ordering::Relaxed);
        node.join().unwrap();
        drop(lock);
        assert_eq!(a.load().unwrap().members().len(), 2);
        assert_eq!(ident_a.members().len(), 2, "the editor's own copy took the node's state in");
        for d in [a.path(), b.path()] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn the_joining_device_gets_the_addresses_of_the_introducer_and_of_its_peers() {
        let a = GroupDir::new(temp("intro-a"));
        let b = GroupDir::new(temp("intro-b"));
        a.create_group("desktop").unwrap();
        let (third, stranger) = (DeviceKey::generate().id(), DeviceKey::generate().id());
        a.enroll(third, "laptop").unwrap();
        let ident_a = a.load().unwrap();
        let line = |d: &DeviceId, hint: &str| {
            format!(
                "{d} {hint}
"
            )
        };
        // What the node of the introducer has written: its own line and the peers it knows.
        fs::write(a.path().join("self.addr"), line(&ident_a.device_id(), "addr=192.0.2.1:4000")).unwrap();
        fs::write(
            a.path().join("peers.known"),
            format!("{}{}", line(&third, "addr=192.0.2.3:4003"), line(&stranger, "addr=192.0.2.66:1")),
        )
        .unwrap();
        let host = PairHost::start(&ident_a, IpAddr::V4(Ipv4Addr::LOCALHOST), 0, 60).unwrap();
        join(&b, host.code(), "tablet").unwrap();
        let got = b.known_peers();
        let ids: Vec<DeviceId> = got.iter().map(|i| i.device).collect();
        assert_eq!(ids, [ident_a.device_id(), third], "the stranger is not a member: {got:?}");
        assert_eq!(got[0].hints, ["addr=192.0.2.1:4000"]);
        // The addresses do not make anyone a member: the device list is the one the grant carried.
        assert_eq!(b.load().unwrap().members().len(), 3);
        assert!(!b.load().unwrap().state().read().unwrap().admits(&stranger));
        for d in [a.path(), b.path()] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn an_introducer_without_a_node_still_pairs() {
        let a = GroupDir::new(temp("intro-none-a"));
        let b = GroupDir::new(temp("intro-none-b"));
        a.create_group("desktop").unwrap();
        let host = PairHost::start(&a.load().unwrap(), IpAddr::V4(Ipv4Addr::LOCALHOST), 0, 60).unwrap();
        assert_eq!(join(&b, host.code(), "tablet").unwrap(), 2);
        assert!(b.known_peers().is_empty());
        for d in [a.path(), b.path()] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn someone_without_the_code_gets_no_answer_and_the_code_stays_usable() {
        let a = GroupDir::new(temp("host-sealed"));
        a.create_group("desktop").unwrap();
        let ident_a = a.load().unwrap();
        let host = PairHost::start(&ident_a, IpAddr::V4(Ipv4Addr::LOCALHOST), 0, 60).unwrap();
        let offer = PairingOffer::decode(host.code()).unwrap();
        let addr: SocketAddr = offer.hints[0].strip_prefix("lan=").unwrap().parse().unwrap();

        // A well-formed request signed by a device, but sent in the clear, as an older client
        // or an attacker who only saw the address would send it.
        let intruder = GroupDir::new(temp("intruder"));
        let key = intruder.ensure_device().unwrap();
        let plain = offer.join_request(&key, "intruder").unwrap().to_bytes().unwrap();
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        write_frame(&mut s, &plain).unwrap();
        assert!(read_frame(&mut s).is_err(), "nothing is answered to a frame not sealed with the code");

        // A client with another code (right address, wrong key) gets nothing either.
        let other = GroupDir::new(temp("other-host"));
        other.create_group("laptop").unwrap();
        let other_host = PairHost::start(&other.load().unwrap(), IpAddr::V4(Ipv4Addr::LOCALHOST), 0, 60).unwrap();
        let wrong = join_at(&intruder, other_host.code(), "intruder", Some(addr));
        assert!(wrong.is_err(), "{wrong:?}");
        assert!(host.joined().is_none());

        // The real code still works afterwards.
        let b = GroupDir::new(temp("honest"));
        assert_eq!(join(&b, host.code(), "tablet").unwrap(), 2);
        for d in ["host-sealed", "intruder", "other-host", "honest"] {
            let _ = fs::remove_dir_all(temp(d));
        }
    }

    #[test]
    fn a_garbled_or_expired_code_is_refused_before_any_connection() {
        let b = GroupDir::new(temp("bad"));
        assert!(join(&b, "taco-pair:1:!!!", "x").is_err());
        assert!(join(&b, "hello", "x").is_err());
        let _ = fs::remove_dir_all(temp("bad"));
    }

    // ---- the same machine joins again ----

    const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    /// The hint of the fake machine `raw` in the group of a code.
    fn machine(raw: &'static str) -> impl FnOnce(&taco_identity::GroupId) -> Option<MachineHint> {
        move |group| MachineHint::derive(group, raw)
    }

    /// A group of `desktop` and a tablet `Fake Tab S9` from the fake machine `fake-tablet`.
    fn group_with_a_tablet(tag: &str) -> (GroupDir, GroupDir, DeviceId) {
        let a = GroupDir::new(temp(&format!("{tag}-a")));
        let old = GroupDir::new(temp(&format!("{tag}-old")));
        a.create_group("desktop").unwrap();
        let host = PairHost::start(&a.load().unwrap(), LOCAL, 0, 60).unwrap();
        join_from(&old, host.code(), "Fake Tab S9", None, machine("fake-tablet")).unwrap();
        let id = old.ensure_device().unwrap().id();
        (a, old, id)
    }

    fn cleanup(tags: &[&str]) {
        for t in tags {
            let _ = fs::remove_dir_all(temp(t));
        }
    }

    #[test]
    fn the_same_machine_with_a_new_key_is_named_and_added_as_a_new_device() {
        let (a, _old, old_id) = group_with_a_tablet("same");
        let ident = a.load().unwrap();
        let host = PairHost::start(&ident, LOCAL, 0, 60).unwrap();
        let again = GroupDir::new(temp("same-again"));
        assert_eq!(join_from(&again, host.code(), "Tablet", None, machine("fake-tablet")).unwrap(), 3);
        let joined = wait_joined(&host);
        assert_eq!(joined.same_machine.as_ref().map(|e| e.id), Some(old_id));
        assert_eq!(joined.same_machine.map(|e| e.name).as_deref(), Some("Fake Tab S9"));
        // Only the recovery code removes the old entry; pairing adds and never removes.
        let state = a.load().unwrap().state().read().unwrap().clone();
        assert!(state.admits(&old_id) && state.admits(&joined.device));
        assert_eq!(state.name_of(&joined.device).as_deref(), Some("Tablet"));
        cleanup(&["same-a", "same-old", "same-again"]);
    }

    #[test]
    fn without_a_hint_or_with_another_machine_nothing_is_named() {
        let (a, _old, _) = group_with_a_tablet("quiet");
        let ident = a.load().unwrap();
        // A device of an earlier version sends no hint.
        let host = PairHost::start(&ident, LOCAL, 0, 60).unwrap();
        let plain = GroupDir::new(temp("quiet-plain"));
        assert_eq!(join_from(&plain, host.code(), "plain", None, |_| None).unwrap(), 3);
        assert!(wait_joined(&host).same_machine.is_none());
        // Another machine.
        let host = PairHost::start(&ident, LOCAL, 0, 60).unwrap();
        let other = GroupDir::new(temp("quiet-other"));
        assert_eq!(join_from(&other, host.code(), "other", None, machine("fake-laptop")).unwrap(), 4);
        assert!(wait_joined(&host).same_machine.is_none());
        cleanup(&["quiet-a", "quiet-old", "quiet-plain", "quiet-other"]);
    }

    #[test]
    fn a_device_the_code_removed_joins_again_under_a_new_key() {
        let a = GroupDir::new(temp("back-a"));
        let b = GroupDir::new(temp("back-b"));
        let code = a.create_group("desktop").unwrap();
        let host = PairHost::start(&a.load().unwrap(), LOCAL, 0, 60).unwrap();
        join_from(&b, host.code(), "tablet", None, machine("fake-tablet")).unwrap();
        let old_id = b.ensure_device().unwrap().id();
        let mut state = a.read_state().unwrap();
        state.remove_with_code(&code.key(), &[old_id], unix_now()).unwrap();
        a.change(Change::Merge(state.member_lists().to_bytes().unwrap())).unwrap();
        b.leave().unwrap();
        // The removed key is refused; the device makes a new one and the same code takes it.
        let host = PairHost::start(&a.load().unwrap(), LOCAL, 0, 60).unwrap();
        assert_eq!(join_from(&b, host.code(), "tablet", None, machine("fake-tablet")).unwrap(), 2);
        let new_id = b.ensure_device().unwrap().id();
        assert_ne!(new_id, old_id);
        let state = a.read_state().unwrap();
        assert!(state.admits(&new_id) && state.is_removed(&old_id));
        cleanup(&["back-a", "back-b"]);
    }
}
