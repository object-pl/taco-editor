//! Pairing through a relay running in the process, with the functions the editor and the tray call
//! (`PairHost::start_with`, `join_with`). No IP path exists between the two endpoints: both have
//! the relay only (`relay_only`), as `taco-node run --paths relay` does.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::time::Duration;

use taco_identity::{MachineHint, PairingOffer};
use taco_pair::identity::GroupDir;
use taco_pair::pair::{self, HostOptions, JoinOptions, Joined, NetPaths, PairHost};

const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn temp(name: &str) -> GroupDir {
    let dir = std::env::temp_dir().join(format!("taco-pair-relay-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    GroupDir::new(dir)
}

fn cleanup(dirs: &[&GroupDir]) {
    for d in dirs {
        let _ = fs::remove_dir_all(d.path());
    }
}

/// The relay of the test, through it only.
fn relay_paths(url: &str) -> NetPaths {
    NetPaths {
        relay: Some(url.to_owned()),
        relay_only: true,
        // The relay of the test has a self-signed certificate.
        endpoint: Some(|b| b.ca_tls_config(iroh::tls::CaTlsConfig::insecure_skip_verify())),
        idle_timeout: None,
    }
}

/// A port on this machine that nobody listens on: what a closed firewall looks like from outside.
fn dead_port() -> SocketAddr {
    let listener = TcpListener::bind((LOCAL, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    addr
}

fn wait_joined(host: &PairHost) -> Joined {
    for _ in 0..200 {
        if let Some(j) = host.joined() {
            return j;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("nobody joined");
}

/// The introducer of a new group, with the paths of `options`.
fn introducer(tag: &str, options: HostOptions) -> (GroupDir, PairHost) {
    let dir = temp(tag);
    dir.create_group("desktop").unwrap();
    let host = PairHost::start_with(&dir.load().unwrap(), &options).unwrap();
    assert!(host.unavailable().is_empty(), "{:?}", host.unavailable());
    (dir, host)
}

/// Joins on a thread of its own: the test's runtime keeps the relay running meanwhile.
async fn join_later(dir: &GroupDir, code: &str, options: JoinOptions) -> std::io::Result<usize> {
    let (dir, code) = (dir.clone(), code.to_owned());
    tokio::task::spawn_blocking(move || pair::join_with(&dir, &code, "tablet", &options, |_| None)).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_joins_through_the_relay_with_no_ip_path() {
    let (_map, relay_url, _server) = iroh::test_utils::run_relay_server().await.unwrap();
    let url = relay_url.to_string();
    let options = HostOptions { lan: false, net: Some(relay_paths(&url)), ..HostOptions::lan(LOCAL, 0, 60) };
    let (a, host) = tokio::task::spawn_blocking(move || introducer("only-a", options)).await.unwrap();

    // The code names the endpoint and the relay, and no address of any network.
    let offer = PairingOffer::decode(host.code()).unwrap();
    assert!(offer.hints.iter().any(|h| h.starts_with("node=")), "{:?}", offer.hints);
    assert!(offer.hints.contains(&format!("relay={url}")), "{:?}", offer.hints);
    assert!(!offer.hints.iter().any(|h| h.starts_with("lan=") || h.starts_with("addr=")), "{:?}", offer.hints);

    let b = temp("only-b");
    let options = JoinOptions { lan: false, net: Some(relay_paths(&url)), ..JoinOptions::default() };
    assert_eq!(join_later(&b, host.code(), options).await.unwrap(), 2);
    let joined = wait_joined(&host);
    assert_eq!(joined.name, "tablet");
    assert_eq!(joined.device, b.ensure_device().unwrap().id());
    // Both sides keep the same list; the introducer signed the `Add` of the new device.
    assert_eq!(a.load().unwrap().members().len(), 2);
    let b_state = b.load().unwrap().state().read().unwrap().clone();
    assert_eq!(b_state.members().unwrap().len(), 2);
    assert_eq!(b_state.member(&joined.device).unwrap().added_by, [a.load().unwrap().device_id()]);
    cleanup(&[&a, &b]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closed_tcp_port_of_the_introducer_does_not_stop_the_relay_path() {
    let (_map, relay_url, _server) = iroh::test_utils::run_relay_server().await.unwrap();
    let url = relay_url.to_string();
    let options = HostOptions { net: Some(relay_paths(&url)), ..HostOptions::lan(LOCAL, 0, 60) };
    let (a, host) = tokio::task::spawn_blocking(move || introducer("closed-a", options)).await.unwrap();
    let offer = PairingOffer::decode(host.code()).unwrap();
    assert!(offer.hints.iter().any(|h| h.starts_with("lan=")), "both paths are in the code: {:?}", offer.hints);

    // The port of the code is replaced by one nobody listens on, as a firewall would make it.
    let b = temp("closed-b");
    let options = JoinOptions { connect_to: Some(dead_port()), lan: true, net: Some(relay_paths(&url)) };
    assert_eq!(join_later(&b, host.code(), options).await.unwrap(), 2);
    assert_eq!(wait_joined(&host).device, b.ensure_device().unwrap().id());
    cleanup(&[&a, &b]);
}

#[tokio::test(flavor = "multi_thread")]
async fn both_paths_reach_the_introducer_and_the_device_is_added_once() {
    let (_map, relay_url, _server) = iroh::test_utils::run_relay_server().await.unwrap();
    let url = relay_url.to_string();
    let options = HostOptions { net: Some(relay_paths(&url)), ..HostOptions::lan(LOCAL, 0, 60) };
    let (a, host) = tokio::task::spawn_blocking(move || introducer("both-a", options)).await.unwrap();
    let b = temp("both-b");
    let options = JoinOptions { net: Some(relay_paths(&url)), ..JoinOptions::default() };
    assert_eq!(join_later(&b, host.code(), options).await.unwrap(), 2);
    wait_joined(&host);
    // The slower path was told the code was used; it changed nothing.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(host.joined().is_none());
    assert_eq!(a.load().unwrap().members().len(), 2);
    cleanup(&[&a, &b]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_node_of_the_introducer_signs_the_add_seconds_later_and_the_relay_connection_holds() {
    let (_map, relay_url, _server) = iroh::test_utils::run_relay_server().await.unwrap();
    let url = relay_url.to_string();
    // A group with a tablet from the fake machine `fake-tablet`, paired on loopback.
    let a = temp("slow-a");
    a.create_group("desktop").unwrap();
    let old = temp("slow-old");
    let first = PairHost::start(&a.load().unwrap(), LOCAL, 0, 60).unwrap();
    let machine = |group: &taco_identity::GroupId| MachineHint::derive(group, "fake-tablet");
    pair::join_from(&old, first.code(), "Fake Tab S9", None, machine).unwrap();
    let old_id = old.ensure_device().unwrap().id();

    // A node holds the folder and reads its inbox only after 4 s: longer than the idle limit of 3 s
    // on both ends, and shorter than the 5 s the editor waits for it.
    let lock = taco_pair::writer::WriterLock::try_take(a.path()).unwrap().unwrap();
    let node = {
        let a = a.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(4));
            let key = a.ensure_device().unwrap();
            let mut state = a.read_state().unwrap();
            for _ in 0..100 {
                if taco_pair::writer::process_inbox(a.path(), &mut state, &key, 2_000_000_000) {
                    a.save_state(&state).unwrap();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };
    // Through the relay only, shorter than iroh's own keep-alive (5 s): only the pairing keep-alive holds it.
    let idle = NetPaths { idle_timeout: Some(Duration::from_secs(3)), ..relay_paths(&url) };
    assert!(taco_pair::net::KEEP_ALIVE < Duration::from_secs(3));
    let options = HostOptions { lan: false, net: Some(idle.clone()), ..HostOptions::lan(LOCAL, 0, 60) };
    let identity = a.load().unwrap();
    let host = tokio::task::spawn_blocking(move || PairHost::start_with(&identity, &options).unwrap()).await.unwrap();
    let again = temp("slow-again");
    let joining = {
        let (dir, code) = (again.clone(), host.code().to_owned());
        let options = JoinOptions { lan: false, net: Some(idle), ..JoinOptions::default() };
        tokio::task::spawn_blocking(move || pair::join_with(&dir, &code, "Tablet", &options, machine))
    };
    assert_eq!(joining.await.unwrap().unwrap(), 3, "the tablet is added as a new device");
    node.join().unwrap();
    drop(lock);
    let joined = wait_joined(&host);
    assert_eq!(joined.same_machine.map(|e| e.id), Some(old_id), "the window can say it may be the old tablet");
    assert!(a.load().unwrap().state().read().unwrap().admits(&old_id), "only the recovery code removes it");
    cleanup(&[&a, &old, &again]);
}

#[test]
fn an_old_code_with_the_local_address_only_still_pairs_over_the_local_network() {
    // `PairHost::start` writes the code of earlier versions: `taco-pair:1:` with `lan=` alone.
    let a = temp("old-a");
    a.create_group("desktop").unwrap();
    let host = PairHost::start(&a.load().unwrap(), LOCAL, 0, 60).unwrap();
    assert!(host.code().starts_with("taco-pair:1:"));
    let offer = PairingOffer::decode(host.code()).unwrap();
    assert_eq!(offer.hints.len(), 1);
    assert!(offer.hints[0].starts_with("lan="));
    // The joining device of this version tries every path the code has: here the local network.
    let b = temp("old-b");
    assert_eq!(pair::join_with(&b, host.code(), "tablet", &JoinOptions::default(), |_| None).unwrap(), 2);
    cleanup(&[&a, &b]);
}

#[test]
fn when_no_path_works_the_error_says_what_to_check_and_names_the_path_below() {
    let a = temp("none-a");
    a.create_group("desktop").unwrap();
    let host = PairHost::start(&a.load().unwrap(), LOCAL, 0, 60).unwrap();
    let b = temp("none-b");
    let dead = dead_port();
    let options = JoinOptions { connect_to: Some(dead), ..JoinOptions::default() };
    let err = pair::join_with(&b, host.code(), "tablet", &options, |_| None).unwrap_err().to_string();
    let (first, details) = err.split_once('\n').expect("two lines");
    assert_eq!(first, pair::UNREACHABLE);
    assert!(first.contains("online") && first.contains("firewall"), "{first}");
    assert!(details.starts_with(&format!("local network {dead}: ")), "{details}");
    assert!(!b.has_group());
    cleanup(&[&a, &b]);
}

#[test]
fn a_device_that_asks_for_no_path_of_the_code_is_told_so_before_any_connection() {
    let a = temp("nopath-a");
    a.create_group("desktop").unwrap();
    let host = PairHost::start(&a.load().unwrap(), LOCAL, 0, 60).unwrap();
    let b = temp("nopath-b");
    let options = JoinOptions { lan: false, ..JoinOptions::default() };
    let err = pair::join_with(&b, host.code(), "tablet", &options, |_| None).unwrap_err().to_string();
    assert!(err.contains("no address"), "{err}");
    cleanup(&[&a, &b]);
}

#[test]
fn the_host_starts_when_one_path_cannot() {
    let a = temp("half-a");
    a.create_group("desktop").unwrap();
    let identity = a.load().unwrap();
    // A relay setting that is not one: the relay path cannot start, the local network can.
    let net = NetPaths { relay: Some("not a relay".into()), ..NetPaths::default() };
    let options = HostOptions { net: Some(net), ..HostOptions::lan(LOCAL, 0, 60) };
    let host = PairHost::start_with(&identity, &options).unwrap();
    assert_eq!(host.unavailable().len(), 1, "{:?}", host.unavailable());
    assert!(host.unavailable()[0].starts_with("relay: "));
    let offer = PairingOffer::decode(host.code()).unwrap();
    assert!(offer.hints.iter().all(|h| h.starts_with("lan=")), "{:?}", offer.hints);
    // With no path at all there is no code.
    let options = HostOptions { lan: false, ..options };
    assert!(PairHost::start_with(&identity, &options).is_err());
    // A code for this machine only (loopback) is not offered through a relay.
    assert!(HostOptions::everywhere(LOCAL, 0, 60, None).net.is_none());
    let lan = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7));
    assert!(HostOptions::everywhere(lan, 0, 60, None).net.is_some());
    // Nor is one whose relay setting is `none`: the local network is the only path then.
    assert!(HostOptions::everywhere(lan, 0, 60, Some(" none\n".into())).net.is_none());
    assert!(HostOptions::everywhere(lan, 0, 60, Some("https://relay.example.net/".into())).net.is_some());
    cleanup(&[&a]);
}
