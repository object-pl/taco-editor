//! Ports for scenarios that start nodes (the same helper as `apps/taco-node/tests/common`).

use std::net::{TcpListener, UdpSocket};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU16, Ordering};

/// The first port handed out and the size of the range. The range lies below the ranges systems
/// use for ports they pick themselves (Linux 32768 and up, Windows and macOS 49152 and up), so
/// the endpoints of other tests and every client socket, which ask the system for a port, never
/// take a port between the moment a test picks it and the moment its node binds it.
const FIRST: u16 = 20_000;
const SPAN: u16 = 12_000;

/// A UDP port on loopback that nothing uses and that no other test, in this process or in another
/// one running at the same time, was given. The nodes use UDP; the port is reserved by a TCP
/// listener on the same number that this process keeps until it ends, so a second test binary
/// that probes the number finds it taken.
pub fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    static RESERVED: Mutex<Vec<TcpListener>> = Mutex::new(Vec::new());
    // Test binaries started together have neighbouring process ids: spread their first tries.
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let start = (std::process::id().wrapping_mul(2_654_435_761) ^ nanos) % u32::from(SPAN);
    for _ in 0..SPAN {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let port = FIRST + ((start + u32::from(n)) % u32::from(SPAN)) as u16;
        let Ok(reservation) = TcpListener::bind(("127.0.0.1", port)) else { continue };
        if UdpSocket::bind(("127.0.0.1", port)).is_ok() {
            RESERVED.lock().unwrap().push(reservation);
            return port;
        }
    }
    panic!("no free UDP port between {FIRST} and {}", FIRST + SPAN);
}
