//! Ports for scenarios that start nodes (the same helper as `apps/taco-node/tests/common`).

use std::net::UdpSocket;
use std::sync::atomic::{AtomicU16, Ordering};

/// The first port handed out and the size of the range. The range lies below the ranges systems
/// use for ports they pick themselves (Linux 32768 and up, Windows and macOS 49152 and up), so
/// the endpoints of other tests and every client socket, which ask the system for a port, never
/// take a port between the moment a test picks it and the moment its node binds it.
const FIRST: u16 = 20_000;
const SPAN: u16 = 10_000;

/// A UDP port on loopback that nothing uses and that no other test of this process was given.
/// Test binaries that run at the same time start at different places of the range (the process
/// id) and the probe skips a port another process has bound.
pub fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let start = (std::process::id() % u32::from(SPAN)) as u16;
    for _ in 0..SPAN {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let port = FIRST + (start + n) % SPAN;
        if UdpSocket::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free UDP port between {FIRST} and {}", FIRST + SPAN);
}
