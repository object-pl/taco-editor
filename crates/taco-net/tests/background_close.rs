//! A node that closes its endpoint for the background, on real iroh endpoints on the loopback
//! interface: the peer is told by the reason on the closed connection, the device id stays and a
//! new endpoint with the same key is reached again at its new address, through the same transport.

use std::time::{Duration, Instant};

use taco_identity::{DeviceId, DeviceKey, GroupKey, GroupState};
use taco_net::join::unix_now;
use taco_net::{Auto, Handler, Membership, NetConfig, Node, PeerAddr, RelayChoice, Transport};

const ALPN: &[u8] = b"taco/test-background/1";

fn local_config() -> NetConfig {
    NetConfig::default().with_relay(RelayChoice::None).with_bind("127.0.0.1:0".parse().unwrap())
}

struct Echo;

impl Handler for Echo {
    async fn handle(&self, _from: DeviceId, request: Vec<u8>) -> taco_net::error::Result<Vec<u8>> {
        Ok(request)
    }
}

struct Group {
    state: GroupState,
    alpha: DeviceKey,
    beta: DeviceKey,
}

fn group() -> Group {
    let (alpha, beta) = (DeviceKey::generate(), DeviceKey::generate());
    let gk = GroupKey::generate();
    let mut state = GroupState::create(&gk, &alpha, "alpha", unix_now()).unwrap();
    state.add_device(&gk, beta.id(), "beta", unix_now()).unwrap();
    Group { state, alpha, beta }
}

async fn serve(key: &DeviceKey, state: &GroupState) -> (Node, taco_net::ServerHandle, PeerAddr) {
    let node = Node::bind(key, &local_config()).await.unwrap();
    let server = node.serve(Membership::new(state.clone())).service(ALPN, Echo).spawn();
    let addr = node.addr().await;
    (node, server, addr)
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn the_peer_sees_the_reason_and_the_device_comes_back_at_a_new_address() {
    let g = group();
    let (alpha, _server_a, alpha_addr) = serve(&g.alpha, &g.state).await;
    let (beta, server_b, beta_addr) = serve(&g.beta, &g.state).await;

    // Alpha holds a connection it dialed to beta, and beta holds one it dialed to alpha.
    let alpha_calls = alpha.transport(ALPN, Auto);
    assert_eq!(alpha_calls.call(&beta_addr, b"one".to_vec()).await.unwrap(), b"one");
    let beta_calls = beta.transport(ALPN, Auto);
    assert_eq!(beta_calls.call(&alpha_addr, b"two".to_vec()).await.unwrap(), b"two");
    let heard = Instant::now();
    tokio::time::sleep(Duration::from_millis(20)).await;

    beta.close_for_background().await;
    drop(server_b);

    // Alpha learns it from the closed connection, not from a timeout.
    let marked_at = Instant::now();
    until("alpha was not told that beta went to the background", || alpha.away().since(&g.beta.id(), heard)).await;
    assert!(marked_at.elapsed() < Duration::from_secs(3), "{:?}", marked_at.elapsed());
    // The other way round nobody marks anything: alpha did not close its connections.
    assert!(!beta.away().since(&g.alpha.id(), heard));
    // The closed node says why its own calls fail.
    let err = beta_calls.call(&alpha_addr, b"three".to_vec()).await.unwrap_err();
    assert!(err.to_string().contains("background"), "{err}");
    // Nobody answers at the old address (the dial may fail at once or hang; either is no answer).
    let old = tokio::time::timeout(Duration::from_secs(2), alpha_calls.call(&beta_addr, b"four".to_vec())).await;
    assert!(!matches!(old, Ok(Ok(_))), "{old:?}");

    // The same key again: a new endpoint, a new address, the same device id.
    let (beta2, _server_b2, beta2_addr) = serve(&g.beta, &g.state).await;
    assert_eq!(beta2.id(), g.beta.id());
    assert_eq!(beta2_addr.device, beta_addr.device);
    assert_ne!(beta2_addr.direct, beta_addr.direct, "the ports of a new endpoint are new");
    // The transport of alpha had a connection to the old endpoint: it dials the new address and works.
    assert_eq!(alpha_calls.call(&beta2_addr, b"five".to_vec()).await.unwrap(), b"five");
    // And the new endpoint dials alpha with its own transport.
    let beta2_calls = beta2.transport(ALPN, Auto);
    assert_eq!(beta2_calls.call(&alpha_addr, b"six".to_vec()).await.unwrap(), b"six");
    assert!(!alpha.away().since(&g.beta.id(), Instant::now()), "heard again: no longer away");
}

#[tokio::test]
async fn closing_for_the_background_frees_the_port_once_the_layers_are_dropped() {
    let g = group();
    let (alpha, _server_a, _) = serve(&g.alpha, &g.state).await;
    let (beta, server_b, beta_addr) = serve(&g.beta, &g.state).await;
    let port = beta_addr.direct.iter().find(|a| a.is_ipv4()).expect("a loopback address").port();
    let calls = alpha.transport(ALPN, Auto);
    assert_eq!(calls.call(&beta_addr, b"one".to_vec()).await.unwrap(), b"one");

    let transport_of_beta = beta.transport(ALPN, Auto);
    beta.close_for_background().await;
    // Every clone of the endpoint (the transport, the server, the node) keeps the socket until it is dropped.
    drop(transport_of_beta);
    drop(server_b);
    drop(beta);
    until("the port of the closed endpoint is still in use", || std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok())
        .await;
}
