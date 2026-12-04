//! Pairing a device on the local network (spec 11.1), without a transport crate.
//!
//! The introducer ([`PairHost`]) opens a TCP port and shows the pairing code as text and as a QR
//! code. The code (`taco-pair:1:...`) carries the group, the introducer's device id, a one-time
//! token, the expiry and the address as a hint (`lan=IP:PORT`). The joining device ([`join`]) types
//! or pastes the code, sends a join request signed with its own key and gets the grant: the group
//! state and the group key sealed to its device key. The checks are `taco_identity::Pairing`'s:
//! the token works once, the code expires, a wrong token leaves the code usable.
//!
//! The frame is a 4-byte big-endian length and the bytes. Every frame is sealed with a key made
//! from the code's token (`taco_identity::pairchannel`, XChaCha20-Poly1305), so the stream is
//! encrypted and the peer is authenticated by knowing the code: a bystander on the network reads
//! random bytes, and a connection whose first frame was not sealed with the token is closed
//! without an answer. Inside, the request is signed by the new device and carries the token; the
//! answer starts with 1 and the grant, or with 0 and a message. The grant holds the group key
//! encrypted to the new device's own key as well, a second layer that stays when the code leaks
//! after the fact. The grant is followed by the introductions: where the introducer's node and the
//! nodes it knows can be reached (`GroupDir::introductions`, from `self.addr`, `peers.txt` and
//! `peers.known`). The joining device keeps them in `peers.known`, which its node reads at start, so
//! it finds the group without a `peers.txt`. An introducer of an earlier version sends the grant
//! alone and an earlier joining device ignores the rest; both cases pair as before. Scanning the QR code with a camera is not wired on the tablet; typing the code
//! is the way in for now.
//!
//! The network pairing of `taco-net` (iroh, relays) is the second implementation of the same
//! exchange for devices that are not on one network.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

use taco_identity::{DeviceId, DeviceKey, GroupKey, GroupState, JoinGrant, JoinRequest, Pairing, PairingOffer, Signed};

use crate::identity::{GroupDir, Identity, unix_now};

/// How long a pairing code works.
pub const CODE_TTL_SECS: u64 = 300;
const MAX_FRAME: usize = 256 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(10);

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
}

/// The introducer's side of one pairing: a listener on its own thread.
pub struct PairHost {
    code: String,
    expires_at: u64,
    qr: Option<taco_identity::QrMatrix>,
    joined: Receiver<Joined>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PairHost {
    /// Starts listening. The identity must hold the group key (the creator or a device that
    /// joined). `advertise` is the address the code names (see [`lan_address`]); `port` 0 picks a
    /// free one.
    pub fn start(identity: &Identity, advertise: IpAddr, port: u16, ttl_secs: u64) -> io::Result<PairHost> {
        let group_key =
            identity.group_key().ok_or_else(|| bad("this device has no group key to enroll others with"))?;
        // A code that names a loopback address (tests, one machine) opens no port to the network.
        let bind_ip = if advertise.is_loopback() { advertise } else { IpAddr::V4(Ipv4Addr::UNSPECIFIED) };
        let listener = TcpListener::bind((bind_ip, port))?;
        listener.set_nonblocking(true)?;
        let addr = SocketAddr::new(advertise, listener.local_addr()?.port());
        let now = unix_now();
        let group = identity.state().read().unwrap_or_else(|e| e.into_inner()).group();
        let pairing = Pairing::start(group, identity.device_id(), vec![format!("lan={addr}")], now, ttl_secs);
        let offer = pairing.offer().clone();
        let code = pairing.offer().encode();
        let expires_at = pairing.offer().expires_at;
        let qr = pairing.offer().to_qr().ok();
        let (tx, joined) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let state = identity.state();
        let dir = identity.dir().clone();
        let thread = {
            let stop = stop.clone();
            std::thread::Builder::new().name("taco-pair".into()).spawn(move || {
                let mut pairing = pairing;
                while !stop.load(Ordering::Relaxed) && unix_now() <= expires_at {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
                            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                            let Ok(request_frame) = read_frame(&mut stream) else { continue };
                            // Not sealed with this code's key: not someone who was given the code.
                            // Nothing is answered, and the code stays usable.
                            let Ok(request) = offer.open_request(&request_frame) else { continue };
                            let answer = serve(&request, &group_key, &state, &dir, &mut pairing);
                            let reply = match &answer {
                                Ok((grant, _)) => [&[1u8][..], grant].concat(),
                                Err(e) => [&[0u8][..], e.to_string().as_bytes()].concat(),
                            };
                            if let Ok(sealed) = offer.seal_answer(&request_frame, &reply) {
                                let _ = write_frame(&mut stream, &sealed);
                            }
                            if let Ok((_, joined)) = answer {
                                let _ = tx.send(joined);
                                break;
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(50))
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(200)),
                    }
                }
            })?
        };
        Ok(PairHost { code, expires_at, qr, joined, stop, thread: Some(thread) })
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
    }
}

fn serve(
    bytes: &[u8],
    group_key: &GroupKey,
    state: &Arc<RwLock<GroupState>>,
    dir: &GroupDir,
    pairing: &mut Pairing,
) -> io::Result<(Vec<u8>, Joined)> {
    let request = Signed::<JoinRequest>::from_bytes(bytes).map_err(|e| bad(e.to_string()))?;
    let mut guard = state.write().unwrap_or_else(|e| e.into_inner());
    // Work on a copy: the shared state changes only once the new list is on disk.
    let mut next = guard.clone();
    let grant = pairing.accept(group_key, &mut next, &request, unix_now()).map_err(|e| bad(e.to_string()))?;
    dir.save_state(&next)?;
    *guard = next;
    let joined = request.verify().map_err(|e| bad(e.to_string()))?;
    let introductions = dir.introductions(&guard, &joined.device);
    Ok((
        grant.to_bytes_with(&introductions).map_err(|e| bad(e.to_string()))?,
        Joined { device: joined.device, name: joined.name },
    ))
}

/// The joining device's side: sends the request named by `code` and saves what the grant brings
/// (`group.key`, `group.state`) in `dir`. Returns the number of devices now in the group.
pub fn join(dir: &GroupDir, code: &str, name: &str) -> io::Result<usize> {
    join_at(dir, code, name, None)
}

/// [`join`] with the address to connect to given instead of the one in the code (`Some`), for
/// a test that puts a recording proxy between the two devices.
pub fn join_at(dir: &GroupDir, code: &str, name: &str, connect_to: Option<SocketAddr>) -> io::Result<usize> {
    if dir.has_group() {
        return Err(bad("this device is already in a group; joining another would replace its keys and device list. \
             Move the group folder of this device away first if that is what you want"));
    }
    let offer = PairingOffer::decode(code).map_err(|e| bad(e.to_string()))?;
    if unix_now() > offer.expires_at {
        return Err(bad("the pairing code has expired; show a new one"));
    }
    let addr = match connect_to {
        Some(addr) => addr,
        None => {
            let hint = offer
                .hints
                .iter()
                .find_map(|h| h.strip_prefix("lan="))
                .ok_or_else(|| bad("the code has no address of the other device (lan=)"))?;
            hint.to_socket_addrs()
                .map_err(|e| bad(format!("{hint}: {e}")))?
                .next()
                .ok_or_else(|| bad(format!("{hint}: no address")))?
        }
    };
    let device: DeviceKey = dir.ensure_device()?;
    let request = offer.join_request(&device, name).map_err(|e| bad(e.to_string()))?;
    let mut stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT)
        .map_err(|e| io::Error::new(e.kind(), format!("cannot reach {addr}: {e}")))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let request_frame =
        offer.seal_request(&request.to_bytes().map_err(|e| bad(e.to_string()))?).map_err(|e| bad(e.to_string()))?;
    write_frame(&mut stream, &request_frame)?;
    // No answer at all, or one that does not open with the code's key, is not the device that
    // showed the code (or the code is wrong).
    let sealed = read_frame(&mut stream)
        .map_err(|e| io::Error::new(e.kind(), format!("no answer from {addr}; is the code the one it shows? ({e})")))?;
    let answer = offer.open_answer(&request_frame, &sealed).map_err(|_| {
        bad(format!("the answer from {addr} does not belong to this code; it is not the device that showed it"))
    })?;
    match answer.split_first() {
        Some((1, grant)) => {
            let (grant, introductions) = JoinGrant::from_bytes_with(grant).map_err(|e| bad(e.to_string()))?;
            let (group_key, state) = grant.open(&device, &offer.group).map_err(|e| bad(e.to_string()))?;
            // Only members are kept, and not this device. The node starts when `group.state`
            // appears, so the addresses are written first.
            let known: Vec<_> =
                introductions.into_iter().filter(|i| i.device != device.id() && state.admits(&i.device)).collect();
            if !known.is_empty() {
                dir.save_known_peers(&known)?;
            }
            dir.save_group_key(&group_key)?;
            dir.save_state(&state)?;
            Ok(state.members().map(|m| m.len()).unwrap_or(0))
        }
        Some((_, message)) => Err(bad(format!("the other device refused: {}", String::from_utf8_lossy(message)))),
        None => Err(bad("empty answer")),
    }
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
        assert!(ident_b.group_key().is_some(), "the grant carries the group key");
        // The code works once.
        let again = join(&GroupDir::new(temp("c")), host.code(), "third");
        assert!(again.is_err());
        for d in ["a", "b", "c"] {
            let _ = fs::remove_dir_all(temp(d));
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
}
