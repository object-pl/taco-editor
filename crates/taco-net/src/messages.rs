//! Signed messages between devices. The sender signs with its device key, the receiver checks
//! the signature and that the sender is admitted, and answers with a signed acknowledgement.

use taco_identity::{DeviceId, DeviceKey, Message, Signed};

use crate::access::Membership;
use crate::error::{NetError, Result};
use crate::peers::PeerAddr;
use crate::transport::{Handler, Transport};

/// The ALPN of this service.
pub const MESSAGE_ALPN: &[u8] = b"taco/message/1";

/// The serving side. It keeps what it received and answers each message with a signed
/// acknowledgement that quotes the body.
pub struct MessageService {
    key: DeviceKey,
    membership: Membership,
    received: tokio::sync::mpsc::UnboundedSender<(DeviceId, Message)>,
}

impl MessageService {
    /// The receiver yields every message that verified, with its sender.
    pub fn new(
        key: DeviceKey,
        membership: Membership,
    ) -> (Self, tokio::sync::mpsc::UnboundedReceiver<(DeviceId, Message)>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (Self { key, membership, received: tx }, rx)
    }
}

impl Handler for MessageService {
    async fn handle(&self, from: DeviceId, request: Vec<u8>) -> Result<Vec<u8>> {
        let signed = Signed::<Message>::from_bytes(&request)?;
        let (sender, message) = self.membership.snapshot().open_message(&signed)?;
        // The connection's device and the signer must be the same device.
        if sender != from {
            return Err(NetError::Identity(taco_identity::IdentityError::WrongSigner));
        }
        let mut body = b"ack:".to_vec();
        body.extend_from_slice(&message.body);
        let ack = Message { sent_at: message.sent_at, body };
        let _ = self.received.send((sender, message));
        Ok(Signed::sign(&self.key, &ack)?.to_bytes()?)
    }
}

/// The calling side. Sends a message and returns the verified acknowledgement.
pub struct MessageClient<T> {
    key: DeviceKey,
    transport: T,
    membership: Membership,
}

impl<T: Transport> MessageClient<T> {
    pub fn new(key: DeviceKey, transport: T, membership: Membership) -> Self {
        Self { key, transport, membership }
    }

    /// Signs `body`, sends it to `peer`, and checks that the answer is signed by the peer.
    pub async fn send(&self, peer: &PeerAddr, body: &[u8], now: u64) -> Result<Message> {
        let message = Message { sent_at: now, body: body.to_vec() };
        let signed = Signed::sign(&self.key, &message)?;
        let answer = self.transport.call(peer, signed.to_bytes()?).await?;
        let ack = Signed::<Message>::from_bytes(&answer)?;
        let (sender, ack) = self.membership.snapshot().open_message(&ack)?;
        if sender != peer.device {
            return Err(NetError::Identity(taco_identity::IdentityError::WrongSigner));
        }
        Ok(ack)
    }
}

#[cfg(test)]
mod tests {
    use taco_identity::{GroupState, RecoveryKey};

    use super::*;
    use crate::transport::Loopback;

    struct Fixture {
        code: RecoveryKey,
        a: DeviceKey,
        b: DeviceKey,
        membership: Membership,
    }

    fn fixture() -> Fixture {
        let code = RecoveryKey::generate();
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let mut state = GroupState::create(&code, &a, "a", 1).unwrap();
        state.add_device(&a, b.id(), "b", 2).unwrap();
        Fixture { code, a, b, membership: Membership::new(state) }
    }

    #[tokio::test]
    async fn signed_message_and_signed_ack() {
        let f = fixture();
        let (service, mut inbox) =
            MessageService::new(DeviceKey::from_secret_bytes(f.b.secret_bytes()), f.membership.clone());
        let client = MessageClient::new(
            DeviceKey::from_secret_bytes(f.a.secret_bytes()),
            Loopback::new(f.a.id(), service),
            f.membership.clone(),
        );
        let ack = client.send(&PeerAddr::new(f.b.id()), b"hello", 5).await.unwrap();
        assert_eq!(ack.body, b"ack:hello");
        let (from, got) = inbox.recv().await.unwrap();
        assert_eq!(from, f.a.id());
        assert_eq!(got.body, b"hello");
    }

    #[tokio::test]
    async fn a_removed_sender_gets_no_answer() {
        let f = fixture();
        let (service, mut inbox) =
            MessageService::new(DeviceKey::from_secret_bytes(f.b.secret_bytes()), f.membership.clone());
        let client = MessageClient::new(
            DeviceKey::from_secret_bytes(f.a.secret_bytes()),
            Loopback::new(f.a.id(), service),
            f.membership.clone(),
        );
        f.membership.update(|s| s.remove_with_code(&f.code, &[f.a.id()], 9)).unwrap();
        assert!(client.send(&PeerAddr::new(f.b.id()), b"hello", 5).await.is_err());
        assert!(inbox.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_message_replayed_by_another_connection_is_refused() {
        let f = fixture();
        let (service, _inbox) =
            MessageService::new(DeviceKey::from_secret_bytes(f.b.secret_bytes()), f.membership.clone());
        // Device b's connection carries a message that a signed.
        let signed = Signed::sign(&f.a, &Message { sent_at: 1, body: b"x".to_vec() }).unwrap();
        let out = service.handle(f.b.id(), signed.to_bytes().unwrap()).await;
        assert!(out.is_err());
    }
}
