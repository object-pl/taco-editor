//! Two endpoints that can only reach each other through a relay running in the process.

use iroh::tls::CaTlsConfig;
use taco_identity::{DeviceKey, GroupState, RecoveryKey};
use taco_net::join::unix_now;
use taco_net::messages::{MESSAGE_ALPN, MessageClient, MessageService};
use taco_net::{Auto, Membership, NetConfig, Node, PeerAddr, RelayChoice, RelayOnly};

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

    let a_addr = a.addr().await;
    assert_eq!(a_addr.relay.as_deref(), Some(relay_url.to_string().as_str()));
    let client = MessageClient::new(
        DeviceKey::from_secret_bytes(b_key.secret_bytes()),
        b.transport(MESSAGE_ALPN, RelayOnly),
        b_members,
    );
    // Only the relay address is dialed, so the first packets cannot go any other way.
    let ack = client.send(&a_addr, b"through the relay", unix_now()).await.unwrap();
    assert_eq!(ack.body, b"ack:through the relay");
    assert_eq!(inbox.recv().await.unwrap().1.body, b"through the relay");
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
    let a_addr = shape(a.addr().await);
    let client = MessageClient::new(
        DeviceKey::from_secret_bytes(b_key.secret_bytes()),
        b.transport(MESSAGE_ALPN, Auto),
        b_members,
    );
    let ack = client.send(&a_addr, b"through the relay", unix_now()).await.unwrap();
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

    let mut a_addr = a.addr().await;
    assert_eq!(a_addr.relay.as_deref(), Some(shared_relay.to_string().as_str()));
    a_addr.relay = Some(stale_relay.to_string());
    a_addr.direct = vec!["127.0.0.1:9".parse().unwrap()];
    let client = MessageClient::new(
        DeviceKey::from_secret_bytes(b_key.secret_bytes()),
        b.transport(MESSAGE_ALPN, Auto),
        b_members,
    );
    let ack = client.send(&a_addr, b"through the shared relay", unix_now()).await.unwrap();
    assert_eq!(ack.body, b"ack:through the shared relay");
    assert_eq!(inbox.recv().await.unwrap().1.body, b"through the shared relay");
}
