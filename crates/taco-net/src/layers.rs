//! Decorators around [`Transport`] and [`Handler`]: compression, reconnection and logging
//! (spec 10). Encryption is not a decorator here: iroh already encrypts every connection
//! end to end, and the content of session state is encrypted by `taco-identity` before it
//! reaches the transport.

use std::future::Future;
use std::time::{Duration, Instant};

use taco_identity::DeviceId;

use crate::error::{NetError, Result};
use crate::peers::PeerAddr;
use crate::transport::{Handler, MAX_MESSAGE, Transport};

/// Messages shorter than this are sent as they are.
const COMPRESS_FROM: usize = 128;
const RAW: u8 = 0;
const LZ4: u8 = 1;

fn pack(data: Vec<u8>) -> Vec<u8> {
    if data.len() >= COMPRESS_FROM {
        let packed = lz4_flex::block::compress_prepend_size(&data);
        if packed.len() < data.len() {
            let mut out = Vec::with_capacity(packed.len() + 1);
            out.push(LZ4);
            out.extend_from_slice(&packed);
            return out;
        }
    }
    let mut out = Vec::with_capacity(data.len() + 1);
    out.push(RAW);
    out.extend_from_slice(&data);
    out
}

fn unpack(mut data: Vec<u8>) -> Result<Vec<u8>> {
    match data.first().copied() {
        Some(RAW) => {
            data.remove(0);
            Ok(data)
        }
        Some(LZ4) => {
            let body = &data[1..];
            let size = body.get(..4).ok_or(NetError::Frame("short compressed frame"))?;
            let size = u32::from_le_bytes(size.try_into().expect("four bytes")) as usize;
            // The size is read before allocating, so a lying prefix cannot exhaust memory.
            if size > MAX_MESSAGE {
                return Err(NetError::TooLarge(MAX_MESSAGE));
            }
            lz4_flex::block::decompress_size_prepended(body)
                .map_err(|_| NetError::Frame("compressed frame does not decompress"))
        }
        _ => Err(NetError::Frame("unknown compression marker")),
    }
}

/// Compresses what it sends with LZ4 when that makes it smaller, and unpacks what it receives.
/// Both ends of a connection must use it, as client and as server.
pub struct Compressed<T>(pub T);

impl<T: Transport> Transport for Compressed<T> {
    fn sleep(&self) {
        self.0.sleep()
    }

    async fn call(&self, peer: &PeerAddr, request: Vec<u8>) -> Result<Vec<u8>> {
        unpack(self.0.call(peer, pack(request)).await?)
    }
}

impl<H: Handler> Handler for Compressed<H> {
    async fn handle(&self, from: DeviceId, request: Vec<u8>) -> Result<Vec<u8>> {
        Ok(pack(self.0.handle(from, unpack(request)?).await?))
    }
}

/// Repeats a call that failed because of the connection. The inner transport is expected to
/// open a new connection on the next call, which `IrohTransport` does.
///
/// A call can reach the peer, be handled, and lose only its answer; the retry then runs it
/// twice. Requests sent through this layer must be safe to repeat.
pub struct Reconnecting<T> {
    inner: T,
    attempts: u32,
    delay: Duration,
}

impl<T> Reconnecting<T> {
    /// `attempts` is the total number of tries, at least one. The wait doubles after each
    /// failure, starting at `delay`.
    pub fn new(inner: T, attempts: u32, delay: Duration) -> Self {
        Self { inner, attempts: attempts.max(1), delay }
    }
}

impl<T: Transport> Transport for Reconnecting<T> {
    fn sleep(&self) {
        self.inner.sleep()
    }

    async fn call(&self, peer: &PeerAddr, request: Vec<u8>) -> Result<Vec<u8>> {
        let mut wait = self.delay;
        let mut last = None;
        for attempt in 1..=self.attempts {
            match self.inner.call(peer, request.clone()).await {
                Ok(answer) => return Ok(answer),
                Err(e) if e.is_retryable() && attempt < self.attempts => {
                    tracing::debug!(peer = %peer.device.short(), attempt, error = %e, "retrying");
                    n0_future::time::sleep(wait).await;
                    wait = wait.saturating_mul(2);
                    last = Some(e);
                }
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or(NetError::Io("no attempt was made".into())))
    }
}

/// Logs every call with peer, sizes, duration and outcome at `debug` level through `tracing`.
/// Content is never logged.
pub struct Logged<T> {
    inner: T,
    name: &'static str,
}

impl<T> Logged<T> {
    pub fn new(name: &'static str, inner: T) -> Self {
        Self { inner, name }
    }
}

fn log_result(name: &str, peer: &DeviceId, sent: usize, started: Instant, out: &Result<Vec<u8>>) {
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match out {
        Ok(answer) => tracing::debug!(
            service = name, peer = %peer.short(), sent, received = answer.len(), elapsed_ms, "ok"
        ),
        Err(e) => tracing::debug!(
            service = name, peer = %peer.short(), sent, elapsed_ms, error = %e, "failed"
        ),
    }
}

impl<T: Transport> Transport for Logged<T> {
    fn sleep(&self) {
        self.inner.sleep()
    }

    async fn call(&self, peer: &PeerAddr, request: Vec<u8>) -> Result<Vec<u8>> {
        let (sent, started) = (request.len(), Instant::now());
        let out = self.inner.call(peer, request).await;
        log_result(self.name, &peer.device, sent, started, &out);
        out
    }
}

impl<H: Handler> Handler for Logged<H> {
    fn handle(&self, from: DeviceId, request: Vec<u8>) -> impl Future<Output = Result<Vec<u8>>> + Send {
        let (received, started) = (request.len(), Instant::now());
        let fut = self.inner.handle(from, request);
        async move {
            let out = fut.await;
            log_result(self.name, &from, received, started, &out);
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use taco_identity::DeviceKey;

    use super::*;
    use crate::transport::Loopback;

    struct Echo;
    impl Handler for Echo {
        async fn handle(&self, _from: DeviceId, request: Vec<u8>) -> Result<Vec<u8>> {
            Ok(request)
        }
    }

    fn peer() -> PeerAddr {
        PeerAddr::new(DeviceKey::generate().id())
    }

    #[tokio::test]
    async fn compression_round_trip_short_and_long() {
        let me = DeviceKey::generate().id();
        let t = Compressed(Loopback::new(me, Compressed(Echo)));
        for data in [b"hi".to_vec(), b"abcdefgh".repeat(1000), (0..=255u8).collect()] {
            assert_eq!(t.call(&peer(), data.clone()).await.unwrap(), data);
        }
    }

    #[test]
    fn repetitive_data_gets_smaller_and_random_data_stays_raw() {
        let data = b"taco".repeat(500);
        assert!(pack(data.clone()).len() < data.len() / 4);
        let noise: Vec<u8> = (0..200u32).map(|i| (i * 7919 % 251) as u8).collect();
        assert_eq!(pack(noise.clone())[0], RAW);
        assert_eq!(unpack(pack(noise.clone())).unwrap(), noise);
    }

    #[test]
    fn a_lying_size_prefix_is_refused() {
        let mut frame = vec![LZ4];
        frame.extend_from_slice(&u32::MAX.to_le_bytes());
        frame.extend_from_slice(&[0, 1, 2]);
        assert!(matches!(unpack(frame), Err(NetError::TooLarge(_))));
        assert!(unpack(vec![9, 9]).is_err());
        assert!(unpack(vec![LZ4, 1]).is_err());
    }

    struct Flaky {
        failures: AtomicU32,
        error: fn() -> NetError,
    }
    impl Transport for Flaky {
        async fn call(&self, _peer: &PeerAddr, request: Vec<u8>) -> Result<Vec<u8>> {
            if self.failures.load(Ordering::SeqCst) > 0 {
                self.failures.fetch_sub(1, Ordering::SeqCst);
                return Err((self.error)());
            }
            Ok(request)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn reconnecting_retries_connection_errors() {
        let flaky = Flaky { failures: AtomicU32::new(2), error: || NetError::Io("reset".into()) };
        let t = Reconnecting::new(flaky, 3, Duration::from_millis(10));
        assert_eq!(t.call(&peer(), b"x".to_vec()).await.unwrap(), b"x");
    }

    #[tokio::test(start_paused = true)]
    async fn reconnecting_gives_up_after_the_attempts() {
        let flaky = Arc::new(Flaky { failures: AtomicU32::new(10), error: || NetError::Io("reset".into()) });
        let t = Reconnecting::new(flaky.clone(), 3, Duration::from_millis(10));
        assert!(t.call(&peer(), b"x".to_vec()).await.is_err());
        assert_eq!(flaky.failures.load(Ordering::SeqCst), 7);
    }

    #[tokio::test(start_paused = true)]
    async fn reconnecting_does_not_retry_a_refusal() {
        let flaky = Arc::new(Flaky { failures: AtomicU32::new(10), error: || NetError::Refused("revoked".into()) });
        let t = Reconnecting::new(flaky.clone(), 5, Duration::from_millis(10));
        assert!(matches!(t.call(&peer(), b"x".to_vec()).await, Err(NetError::Refused(_))));
        assert_eq!(flaky.failures.load(Ordering::SeqCst), 9);
    }

    #[tokio::test]
    async fn logged_passes_results_through() {
        let me = DeviceKey::generate().id();
        let t = Logged::new("echo", Loopback::new(me, Logged::new("echo", Echo)));
        assert_eq!(t.call(&peer(), b"z".to_vec()).await.unwrap(), b"z");
    }
}
