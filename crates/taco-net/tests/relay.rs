//! Two endpoints that can only reach each other through a relay running in the process.

use std::sync::Arc;
use std::time::{Duration, Instant};

use iroh::tls::CaTlsConfig;
use iroh_relay::server::{Access, AccessControl, ClientRequest};
use taco_identity::{DeviceKey, GroupState, RecoveryKey};
use taco_net::join::unix_now;
use taco_net::messages::{MESSAGE_ALPN, MessageClient, MessageService};
use taco_net::{Auto, Membership, NetConfig, NetError, Node, PeerAddr, RelayChoice, RelayOnly};

#[tokio::test]
async fn messages_travel_through_a_configured_relay() {
    let (_map, relay_url, _server) = iroh::test_utils::run_relay_server().await.unwrap();

    let gk = RecoveryKey::generate();
    let (a_key, b_key) = (DeviceKey::generate(), DeviceKey::generate());
    let mut state = GroupState::create(&gk, &a_key, "a", unix_now()).unwrap();
    state.add_device(&a_key, b_key.id(), "b", unix_now()).unwrap();
    let (a_members, b_members) = (Membership::new(state.clone()), Membership::new(state));

    // The relay in the test has a self-signed certificate, so the endpoints skip verification.
    let config = NetConfig::default().with_relay(RelayChoice::Own(vec![relay_url.to_string()]));
    let trust = |b: iroh::endpoint::Builder| b.ca_tls_config(CaTlsConfig::insecure_skip_verify());
    let a = Node::bind_with(&a_key, &config, trust).await.unwrap();
    let b = Node::bind_with(&b_key, &config, trust).await.unwrap();

    let (service, mut inbox) =
        MessageService::new(DeviceKey::from_secret_bytes(a_key.secret_bytes()), a_members.clone());
    let _server = a.serve(a_members).service(MESSAGE_ALPN, service).spawn();

    let a_addr = ready_addr("a", &a).await;
    ready_addr("b", &b).await;
    assert_eq!(a_addr.relay.as_deref(), Some(relay_url.to_string().as_str()));
    let client = MessageClient::new(
        DeviceKey::from_secret_bytes(b_key.secret_bytes()),
        b.transport(MESSAGE_ALPN, RelayOnly),
        b_members,
    );
    // Only the relay address is dialed, so the first packets cannot go any other way.
    let ack = dialed(client.send(&a_addr, b"through the relay", unix_now()).await);
    assert_eq!(ack.body, b"ack:through the relay");
    assert_eq!(inbox.recv().await.unwrap().1.body, b"through the relay");
}

/// How long a node gets to attach to the relay of the test before the test calls it not ready.
const READY_WITHIN: Duration = Duration::from_secs(20);

/// The address of `node` once its connection to the relay is up. A node that is still not attached
/// after [`READY_WITHIN`] fails the test as a readiness timeout, a failure of its own that is not
/// to be taken for a failed connection: nothing has been dialed yet.
async fn ready_addr(name: &str, node: &Node) -> PeerAddr {
    match node.addr_within(READY_WITHIN).await {
        Ok(addr) => {
            assert!(addr.relay.is_some(), "readiness: {name} is online but reports no relay URL");
            addr
        }
        Err(e) => panic!("readiness timeout: node {name} never attached to the relay ({e}); nothing was dialed"),
    }
}

/// Unwraps the answer to the first dial. A [`NetError::Connect`] is the connection failing after
/// both nodes were ready, which is what the test is about, and is reported as such.
fn dialed<T>(result: Result<T, NetError>) -> T {
    match result {
        Ok(value) => value,
        Err(e @ NetError::Connect { .. }) => panic!("connect failure after both nodes were ready: {e}"),
        Err(e) => panic!("dial failed after both nodes were ready, not as a connect error: {e}"),
    }
}

/// `a` serves messages behind the relay; `b` sends one to the address `shape` makes of what `a`
/// would say about itself, through the default (`Auto`) strategy.
async fn send_to_a_as(shape: impl FnOnce(PeerAddr) -> PeerAddr) {
    let (_map, relay_url, _server) = iroh::test_utils::run_relay_server().await.unwrap();
    let gk = RecoveryKey::generate();
    let (a_key, b_key) = (DeviceKey::generate(), DeviceKey::generate());
    let mut state = GroupState::create(&gk, &a_key, "a", unix_now()).unwrap();
    state.add_device(&a_key, b_key.id(), "b", unix_now()).unwrap();
    let (a_members, b_members) = (Membership::new(state.clone()), Membership::new(state));
    let config = NetConfig::default().with_relay(RelayChoice::Own(vec![relay_url.to_string()]));
    let trust = |b: iroh::endpoint::Builder| b.ca_tls_config(CaTlsConfig::insecure_skip_verify());
    let a = Node::bind_with(&a_key, &config, trust).await.unwrap();
    let b = Node::bind_with(&b_key, &config, trust).await.unwrap();
    let (service, mut inbox) =
        MessageService::new(DeviceKey::from_secret_bytes(a_key.secret_bytes()), a_members.clone());
    let _server = a.serve(a_members).service(MESSAGE_ALPN, service).spawn();
    // Both relay addresses are confirmed before the first dial: the dial adds the relay of `b` only
    // when `b` already has it, so the outcome must not depend on which node came up first. `a_addr`
    // is shaped after that, so the shaped address (a dead IP address, no relay URL) is what `b` is
    // given, and the relay of `b` is still the only way in.
    let a_ready = ready_addr("a", &a).await;
    let b_ready = ready_addr("b", &b).await;
    assert_eq!(a_ready.relay, b_ready.relay, "both nodes are on the one relay of the test");
    let a_addr = shape(a_ready);
    let client = MessageClient::new(
        DeviceKey::from_secret_bytes(b_key.secret_bytes()),
        b.transport(MESSAGE_ALPN, Auto),
        b_members,
    );
    let ack = dialed(client.send(&a_addr, b"through the relay", unix_now()).await);
    assert_eq!(ack.body, b"ack:through the relay");
    assert_eq!(inbox.recv().await.unwrap().1.body, b"through the relay");
}

#[tokio::test]
async fn a_blocked_direct_address_falls_back_to_the_relay_of_the_peer() {
    // The address is a port nobody listens on (what a firewall or a stale address looks like),
    // next to the relay URL the peer published.
    send_to_a_as(|mut a| {
        a.direct = vec!["127.0.0.1:9".parse().unwrap()];
        a
    })
    .await;
}

#[tokio::test]
async fn a_peer_known_by_a_dead_address_only_is_tried_through_the_relay_of_this_node() {
    // The peer was learned without its relay URL: the only way in is the relay both nodes use.
    send_to_a_as(|mut a| {
        a.direct = vec!["127.0.0.1:9".parse().unwrap()];
        a.relay = None;
        a
    })
    .await;
}

/// Both nodes sit on one relay, and `b` knows `a` by a relay that `a` is not attached to (a stale
/// record: `a` switched its home relay, or the record came from a device that was on another one),
/// next to an IP address nobody listens on. The relay `b` itself uses is where `a` is.
#[tokio::test]
async fn a_peer_recorded_on_another_relay_is_found_through_the_relay_of_this_node() {
    let (_map1, stale_relay, _server1) = iroh::test_utils::run_relay_server().await.unwrap();
    let (_map2, shared_relay, _server2) = iroh::test_utils::run_relay_server().await.unwrap();
    assert_ne!(stale_relay, shared_relay);

    let gk = RecoveryKey::generate();
    let (a_key, b_key) = (DeviceKey::generate(), DeviceKey::generate());
    let mut state = GroupState::create(&gk, &a_key, "a", unix_now()).unwrap();
    state.add_device(&a_key, b_key.id(), "b", unix_now()).unwrap();
    let (a_members, b_members) = (Membership::new(state.clone()), Membership::new(state));
    let config = NetConfig::default().with_relay(RelayChoice::Own(vec![shared_relay.to_string()]));
    let trust = |b: iroh::endpoint::Builder| b.ca_tls_config(CaTlsConfig::insecure_skip_verify());
    let a = Node::bind_with(&a_key, &config, trust).await.unwrap();
    let b = Node::bind_with(&b_key, &config, trust).await.unwrap();
    let (service, mut inbox) =
        MessageService::new(DeviceKey::from_secret_bytes(a_key.secret_bytes()), a_members.clone());
    let _server = a.serve(a_members).service(MESSAGE_ALPN, service).spawn();

    let mut a_addr = ready_addr("a", &a).await;
    ready_addr("b", &b).await;
    assert_eq!(a_addr.relay.as_deref(), Some(shared_relay.to_string().as_str()));
    a_addr.relay = Some(stale_relay.to_string());
    a_addr.direct = vec!["127.0.0.1:9".parse().unwrap()];
    let client = MessageClient::new(
        DeviceKey::from_secret_bytes(b_key.secret_bytes()),
        b.transport(MESSAGE_ALPN, Auto),
        b_members,
    );
    let ack = dialed(client.send(&a_addr, b"through the shared relay", unix_now()).await);
    assert_eq!(ack.body, b"ack:through the shared relay");
    assert_eq!(inbox.recv().await.unwrap().1.body, b"through the shared relay");
}

/// The diagnostic itself: a node whose relay cannot be reached is reported as not ready, within the
/// limit, with its own message; one that can be reached is ready. Neither case dials anything.
#[tokio::test]
async fn a_node_that_cannot_reach_its_relay_is_reported_as_not_ready() {
    let key = DeviceKey::generate();
    let dead = NetConfig::default().with_relay(RelayChoice::Own(vec!["https://127.0.0.1:9".into()]));
    let trust = |b: iroh::endpoint::Builder| b.ca_tls_config(CaTlsConfig::insecure_skip_verify());
    let stranded = Node::bind_with(&key, &dead, trust).await.unwrap();
    let start = Instant::now();
    let err = stranded.addr_within(Duration::from_millis(300)).await.unwrap_err();
    assert!(start.elapsed() < Duration::from_secs(4), "the limit is the caller's: {:?}", start.elapsed());
    assert!(err.addr.relay.is_none());
    assert!(err.to_string().contains("no relay connection"), "{err}");

    let (_map, relay_url, _server) = iroh::test_utils::run_relay_server().await.unwrap();
    let live = NetConfig::default().with_relay(RelayChoice::Own(vec![relay_url.to_string()]));
    let node = Node::bind_with(&DeviceKey::generate(), &live, trust).await.unwrap();
    let addr = node.addr_within(READY_WITHIN).await.unwrap();
    assert_eq!(addr.relay.as_deref(), Some(relay_url.to_string().as_str()));
}

/// A relay that answers the probes, so that a node selects it, and turns every connection away.
#[derive(Debug)]
struct TurnsAway;

impl AccessControl for TurnsAway {
    async fn on_connect(&self, _: &ClientRequest) -> Access {
        Access::Deny { reason: None }
    }
}

/// A selected relay is not a connected one: the URL is known, the connection never comes up.
#[tokio::test]
async fn a_node_that_its_relay_turns_away_is_reported_as_not_ready() {
    let (_map, relay_url, _server) =
        iroh::test_utils::run_relay_server_with_access(true, Arc::new(TurnsAway)).await.unwrap();
    let config = NetConfig::default().with_relay(RelayChoice::Own(vec![relay_url.to_string()]));
    let trust = |b: iroh::endpoint::Builder| b.ca_tls_config(CaTlsConfig::insecure_skip_verify());
    let node = Node::bind_with(&DeviceKey::generate(), &config, trust).await.unwrap();
    // Until the node has selected the relay the answer says nothing about this case.
    let deadline = Instant::now() + READY_WITHIN;
    let err = loop {
        let err = node.addr_within(Duration::from_millis(200)).await.unwrap_err();
        if err.addr.relay.is_some() {
            break err;
        }
        assert!(Instant::now() < deadline, "the node never selected the relay");
    };
    assert_eq!(err.addr.relay.as_deref(), Some(relay_url.to_string().as_str()));
}
