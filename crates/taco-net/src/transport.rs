//! The two sides of a request/response exchange between devices, and a transport that needs no
//! network. Compression, reconnection and logging wrap these traits (see [`crate::layers`]).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use taco_identity::DeviceId;

use crate::error::{NetError, Result};
use crate::peers::PeerAddr;

/// Largest request or response, after compression. A bigger one is refused on both sides.
pub const MAX_MESSAGE: usize = 16 * 1024 * 1024;

/// The calling side: sends one request to a peer and waits for the answer.
pub trait Transport: Send + Sync {
    fn call(&self, peer: &PeerAddr, request: Vec<u8>) -> impl Future<Output = Result<Vec<u8>>> + Send;

    /// Closes the connections that carry nothing now; the next call dials again. A transport that
    /// holds no connections has nothing to do.
    fn sleep(&self) {}
}

/// The serving side: answers one request from a device that was already admitted.
pub trait Handler: Send + Sync + 'static {
    fn handle(&self, from: DeviceId, request: Vec<u8>) -> impl Future<Output = Result<Vec<u8>>> + Send;
}

impl<T: Transport> Transport for Arc<T> {
    fn sleep(&self) {
        (**self).sleep()
    }

    fn call(&self, peer: &PeerAddr, request: Vec<u8>) -> impl Future<Output = Result<Vec<u8>>> + Send {
        (**self).call(peer, request)
    }
}

impl<H: Handler> Handler for Arc<H> {
    fn handle(&self, from: DeviceId, request: Vec<u8>) -> impl Future<Output = Result<Vec<u8>>> + Send {
        (**self).handle(from, request)
    }
}

/// Object-safe form of [`Handler`], so one server can hold handlers of different types.
pub(crate) trait DynHandler: Send + Sync {
    fn handle_boxed(
        &self,
        from: DeviceId,
        request: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send + '_>>;
}

impl<H: Handler> DynHandler for H {
    fn handle_boxed(
        &self,
        from: DeviceId,
        request: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send + '_>> {
        Box::pin(self.handle(from, request))
    }
}

/// A transport that calls a handler in the same process, as device `caller`. It is the second
/// implementation of [`Transport`] next to the iroh one, and what tests of the layers use.
pub struct Loopback<H> {
    caller: DeviceId,
    handler: H,
}

impl<H: Handler> Loopback<H> {
    pub fn new(caller: DeviceId, handler: H) -> Self {
        Self { caller, handler }
    }
}

impl<H: Handler> Transport for Loopback<H> {
    async fn call(&self, _peer: &PeerAddr, request: Vec<u8>) -> Result<Vec<u8>> {
        if request.len() > MAX_MESSAGE {
            return Err(NetError::TooLarge(MAX_MESSAGE));
        }
        self.handler.handle(self.caller, request).await
    }
}

/// The wire form of an answer: one status byte, then the body or the error text.
pub(crate) fn encode_answer(answer: Result<Vec<u8>>) -> Vec<u8> {
    match answer {
        Ok(body) => {
            let mut out = Vec::with_capacity(body.len() + 1);
            out.push(0);
            out.extend_from_slice(&body);
            out
        }
        Err(e) => {
            let mut out = vec![1];
            out.extend_from_slice(e.to_string().as_bytes());
            out
        }
    }
}

pub(crate) fn decode_answer(mut bytes: Vec<u8>) -> Result<Vec<u8>> {
    match bytes.first().copied() {
        Some(0) => {
            bytes.remove(0);
            Ok(bytes)
        }
        Some(1) => Err(NetError::Remote(String::from_utf8_lossy(&bytes[1..]).into_owned())),
        _ => Err(NetError::Frame("answer without status byte")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_round_trip() {
        assert_eq!(decode_answer(encode_answer(Ok(b"abc".to_vec()))).unwrap(), b"abc");
        let err = decode_answer(encode_answer(Err(NetError::Frame("boom")))).unwrap_err();
        assert!(matches!(err, NetError::Remote(m) if m.contains("boom")));
        assert!(decode_answer(Vec::new()).is_err());
    }
}
