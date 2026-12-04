//! Connections that sleep and calls that do not wait for each other, on real iroh endpoints on
//! the loopback interface.

use std::time::{Duration, Instant};

use taco_identity::{DeviceId, DeviceKey, GroupKey, GroupState};
use taco_net::join::unix_now;
use taco_net::{Auto, Handler, Membership, NetConfig, Node, PeerAddr, RelayChoice, Transport};

const ALPN: &[u8] = b"taco/test-sleep/1";

fn local_config() -> NetConfig {
    NetConfig::default().with_relay(RelayChoice::None).with_bind("127.0.0.1:0".parse().unwrap())
}

struct Echo;

impl Handler for Echo {
    async fn handle(&self, _from: DeviceId, request: Vec<u8>) -> taco_net::error::Result<Vec<u8>> {
        Ok(request)
    }
}

/// Two devices of one group, both serving `Echo`; the first one calls.
async fn pair_of_nodes() -> (Node, Node, PeerAddr, taco_net::ServerHandle, taco_net::ServerHandle) {
    let (ka, kb) = (DeviceKey::generate(), DeviceKey::generate());
    let gk = GroupKey::generate();
    let mut state = GroupState::create(&gk, &ka, "alpha", unix_now()).unwrap();
    state.add_device(&gk, kb.id(), "beta", unix_now()).unwrap();
    let (a, b) = (Node::bind(&ka, &local_config()).await.unwrap(), Node::bind(&kb, &local_config()).await.unwrap());
    let sa = a.serve(Membership::new(state.clone())).service(ALPN, Echo).spawn();
    let sb = b.serve(Membership::new(state)).service(ALPN, Echo).spawn();
    let b_addr = b.addr().await;
    (a, b, b_addr, sa, sb)
}

#[tokio::test]
async fn a_connection_that_slept_is_dialed_again_by_the_next_call() {
    let (a, _b, b_addr, _sa, _sb) = pair_of_nodes().await;
    let transport = a.transport(ALPN, Auto);
    assert_eq!(transport.call(&b_addr, b"one".to_vec()).await.unwrap(), b"one");
    transport.sleep();
    // Closing is asynchronous on the other side; the next call dials again whatever it saw.
    assert_eq!(transport.call(&b_addr, b"two".to_vec()).await.unwrap(), b"two");
    transport.sleep();
    transport.sleep();
    assert_eq!(transport.call(&b_addr, b"three".to_vec()).await.unwrap(), b"three");
}

#[tokio::test]
async fn a_dial_that_hangs_does_not_hold_up_calls_to_another_peer() {
    let (a, _b, b_addr, _sa, _sb) = pair_of_nodes().await;
    let transport = std::sync::Arc::new(a.transport(ALPN, Auto));

    // A device that is in the group on paper and answers nowhere: its dial waits for the connect timeout.
    let mut gone = PeerAddr::new(DeviceKey::generate().id());
    gone.direct = vec!["127.0.0.1:9".parse().unwrap()];
    let hanging = {
        let transport = transport.clone();
        tokio::spawn(async move { transport.call(&gone, b"anybody".to_vec()).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;

    let started = Instant::now();
    let answer = tokio::time::timeout(Duration::from_secs(5), transport.call(&b_addr, b"ping".to_vec()))
        .await
        .expect("the call to the reachable peer waited for the dial to the other one")
        .unwrap();
    assert_eq!(answer, b"ping");
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    hanging.abort();
}

#[tokio::test]
async fn a_dial_shows_as_connecting_while_it_lasts_and_not_when_it_is_quick() {
    let (a, b, b_addr, _sa, _sb) = pair_of_nodes().await;
    let dials = a.dials();
    let transport = std::sync::Arc::new(a.transport(ALPN, Auto));

    // A dial on the loopback interface is over in milliseconds: it never shows.
    let seen = {
        let (dials, id) = (dials.clone(), b.id());
        tokio::spawn(async move {
            let mut shown = false;
            for _ in 0..200 {
                shown |= dials.connecting(&id);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            shown
        })
    };
    transport.call(&b_addr, b"quick".to_vec()).await.unwrap();
    assert!(!seen.await.unwrap(), "a handshake of a few milliseconds is not shown");

    // A peer that does not answer is shown after 300 ms, until the dial fails.
    let mut gone = PeerAddr::new(DeviceKey::generate().id());
    gone.direct = vec!["127.0.0.1:9".parse().unwrap()];
    let gone_id = gone.device;
    let hanging = {
        let transport = transport.clone();
        tokio::spawn(async move { transport.call(&gone, b"anybody".to_vec()).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(dials.since(&gone_id).is_some() && !dials.connecting(&gone_id), "going, too early to show");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(dials.connecting(&gone_id), "going for 500 ms: shown");
    hanging.abort();
    let _ = hanging.await;
    assert!(!dials.connecting(&gone_id) && dials.since(&gone_id).is_none(), "the dial is over");
}
