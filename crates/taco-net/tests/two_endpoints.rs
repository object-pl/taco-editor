//! Two (or three) iroh endpoints in one process, on the loopback interface, no relay.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use taco_identity::{DeviceKey, GroupState, Pairing, PairingOffer, RecoveryKey};
use taco_net::join::{PAIR_ALPN, PairingService, join, unix_now};
use taco_net::messages::{MESSAGE_ALPN, MessageClient, MessageService};
use taco_net::{
    Auto, Compressed, Direct, Logged, Membership, NetConfig, NetError, Node, Reconnecting, RelayChoice,
    RemoteWorkspace, WORKSPACE_ALPN, WorkspaceService,
};
use taco_node::Workspace;

fn local_config() -> NetConfig {
    NetConfig::default().with_relay(RelayChoice::None).with_bind("127.0.0.1:0".parse().unwrap())
}

/// One device that already belongs to a group: the first device.
struct First {
    key: DeviceKey,
    code: RecoveryKey,
    membership: Membership,
    node: Node,
}

async fn first_device() -> First {
    let key = DeviceKey::generate();
    let code = RecoveryKey::generate();
    let state = GroupState::create(&code, &key, "desktop", unix_now()).unwrap();
    let node = Node::bind(&key, &local_config()).await.unwrap();
    First { key, code, membership: Membership::new(state), node }
}

fn introducer(first: &First) -> Arc<DeviceKey> {
    Arc::new(DeviceKey::from_secret_bytes(first.key.secret_bytes()))
}

/// Pairs a new device with `first` over iroh, the way the example does it.
async fn pair(first: &First, name: &str) -> (DeviceKey, Node, Membership) {
    let pairing = Pairing::start(first.code.id(), first.key.id(), first.node.addr().await.to_hints(), unix_now(), 60);
    let code = pairing.offer().encode();
    let (service, mut joined) = PairingService::new(introducer(first), first.membership.clone(), pairing);
    let _server = first.node.serve(first.membership.clone()).open_service(PAIR_ALPN, service).spawn();

    let key = DeviceKey::generate();
    let node = Node::bind(&key, &local_config()).await.unwrap();
    let offer = PairingOffer::decode(&code).unwrap();
    let transport = node.transport(PAIR_ALPN, Auto);
    let state = join(&transport, &offer, &key, name).await.unwrap();
    assert_eq!(state.group(), first.code.id());
    assert_eq!(state.member(&key.id()).unwrap().added_by, vec![first.key.id()]);
    assert_eq!(joined.recv().await.unwrap(), key.id());
    (key, node, Membership::new(state))
}

#[tokio::test]
async fn pairing_then_signed_messages_in_both_directions() {
    let a = first_device().await;
    let (b_key, b_node, b_membership) = pair(&a, "tablet").await;
    assert!(a.membership.admits(&b_key.id()));
    assert!(b_membership.admits(&a.key.id()));

    // Both sides serve messages, wrapped in the same decorators.
    let (a_service, mut a_inbox) =
        MessageService::new(DeviceKey::from_secret_bytes(a.key.secret_bytes()), a.membership.clone());
    let (b_service, mut b_inbox) =
        MessageService::new(DeviceKey::from_secret_bytes(b_key.secret_bytes()), b_membership.clone());
    let _a_server =
        a.node.serve(a.membership.clone()).service(MESSAGE_ALPN, Compressed(Logged::new("message", a_service))).spawn();
    let _b_server =
        b_node.serve(b_membership.clone()).service(MESSAGE_ALPN, Compressed(Logged::new("message", b_service))).spawn();

    let a_addr = a.node.addr().await;
    let b_addr = b_node.addr().await;
    assert!(!a_addr.direct.is_empty() && a_addr.relay.is_none());

    let b_to_a = MessageClient::new(
        DeviceKey::from_secret_bytes(b_key.secret_bytes()),
        Reconnecting::new(
            Compressed(Logged::new("message", b_node.transport(MESSAGE_ALPN, Direct))),
            3,
            Duration::from_millis(50),
        ),
        b_membership.clone(),
    );
    let ack = b_to_a.send(&a_addr, b"hello from the tablet", unix_now()).await.unwrap();
    assert_eq!(ack.body, b"ack:hello from the tablet");
    let (from, got) = a_inbox.recv().await.unwrap();
    assert_eq!(from, b_key.id());
    assert_eq!(got.body, b"hello from the tablet");

    let a_to_b = MessageClient::new(
        DeviceKey::from_secret_bytes(a.key.secret_bytes()),
        Compressed(a.node.transport(MESSAGE_ALPN, Direct)),
        a.membership.clone(),
    );
    // A long, repetitive body goes through the compression layer.
    let long = b"desktop to tablet ".repeat(5000);
    let ack = a_to_b.send(&b_addr, &long, unix_now()).await.unwrap();
    assert_eq!(ack.body.len(), long.len() + 4);
    assert_eq!(b_inbox.recv().await.unwrap().1.body, long);
}

#[tokio::test]
async fn a_removed_device_is_refused_on_a_new_and_on_an_open_connection() {
    let a = first_device().await;
    let (b_key, b_node, b_membership) = pair(&a, "tablet").await;

    let (a_service, _inbox) =
        MessageService::new(DeviceKey::from_secret_bytes(a.key.secret_bytes()), a.membership.clone());
    let _a_server = a.node.serve(a.membership.clone()).service(MESSAGE_ALPN, a_service).spawn();
    let a_addr = a.node.addr().await;

    let client = MessageClient::new(
        DeviceKey::from_secret_bytes(b_key.secret_bytes()),
        b_node.transport(MESSAGE_ALPN, Direct),
        b_membership.clone(),
    );
    // Works while the tablet is a member; the connection stays open.
    client.send(&a_addr, b"before", unix_now()).await.unwrap();

    // The recovery code removes the tablet.
    a.membership.update(|s| s.remove_with_code(&a.code, &[b_key.id()], unix_now())).unwrap();

    // The next request on the open connection is refused.
    let err = client.send(&a_addr, b"after", unix_now()).await.unwrap_err();
    assert!(matches!(err, NetError::Refused(_)), "got {err:?}");

    // A fresh connection from a new endpoint with the same device key is refused as well.
    let b_again = Node::bind(&b_key, &local_config()).await.unwrap();
    let client = MessageClient::new(
        DeviceKey::from_secret_bytes(b_key.secret_bytes()),
        b_again.transport(MESSAGE_ALPN, Direct),
        b_membership,
    );
    let err = client.send(&a_addr, b"again", unix_now()).await.unwrap_err();
    assert!(matches!(err, NetError::Refused(_)), "got {err:?}");
}

/// A service that holds every request until the test ends, as a shell or a task's output does.
struct Held(tokio::sync::mpsc::UnboundedSender<()>);

impl taco_net::Handler for Held {
    async fn handle(&self, _from: taco_identity::DeviceId, _request: Vec<u8>) -> taco_net::error::Result<Vec<u8>> {
        let _ = self.0.send(());
        tokio::time::sleep(Duration::from_secs(600)).await;
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn removing_a_device_ends_its_request_in_progress_at_once() {
    use taco_net::Transport as _;
    const HELD_ALPN: &[u8] = b"taco/test-held/1";
    let a = first_device().await;
    let (b_key, b_node, _b_membership) = pair(&a, "tablet").await;
    let (started_tx, mut started) = tokio::sync::mpsc::unbounded_channel();
    let _a_server = a.node.serve(a.membership.clone()).service(HELD_ALPN, Held(started_tx)).spawn();
    let a_addr = a.node.addr().await;

    // The tablet asks something that takes long; the desktop is in the middle of it.
    let transport = b_node.transport(HELD_ALPN, Direct);
    let call = tokio::spawn(async move { transport.call(&a_addr, b"long".to_vec()).await });
    tokio::time::timeout(Duration::from_secs(10), started.recv()).await.expect("the request arrived");

    // The desktop removes the tablet: the open connection is closed, the request ends with a refusal.
    a.membership.update(|s| s.remove_with_code(&a.code, &[b_key.id()], unix_now())).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(5), call).await.expect("the call ended at once").unwrap();
    let err = ended.unwrap_err();
    match err {
        NetError::Refused(why) => assert_eq!(why, "not a member of the group"),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_stranger_is_refused_and_cannot_pair_without_the_token() {
    let a = first_device().await;
    let (a_service, mut inbox) =
        MessageService::new(DeviceKey::from_secret_bytes(a.key.secret_bytes()), a.membership.clone());
    let _server = a.node.serve(a.membership.clone()).service(MESSAGE_ALPN, a_service).spawn();
    let a_addr = a.node.addr().await;

    let stranger = DeviceKey::generate();
    let node = Node::bind(&stranger, &local_config()).await.unwrap();
    // The stranger knows the group (a public key) but is not a member.
    let membership = a.membership.clone();
    let client = MessageClient::new(
        DeviceKey::from_secret_bytes(stranger.secret_bytes()),
        node.transport(MESSAGE_ALPN, Direct),
        membership,
    );
    let err = client.send(&a_addr, b"let me in", unix_now()).await.unwrap_err();
    assert!(matches!(err, NetError::Refused(_)), "got {err:?}");
    assert!(inbox.try_recv().is_err());
}

#[tokio::test]
async fn a_pairing_code_cannot_be_used_twice() {
    let a = first_device().await;
    let pairing = Pairing::start(a.code.id(), a.key.id(), a.node.addr().await.to_hints(), unix_now(), 60);
    let offer = pairing.offer().clone();
    let (service, _joined) = PairingService::new(introducer(&a), a.membership.clone(), pairing);
    let _server = a.node.serve(a.membership.clone()).open_service(PAIR_ALPN, service).spawn();

    let first = DeviceKey::generate();
    let second = DeviceKey::generate();
    let n1 = Node::bind(&first, &local_config()).await.unwrap();
    let n2 = Node::bind(&second, &local_config()).await.unwrap();
    join(&n1.transport(PAIR_ALPN, Auto), &offer, &first, "one").await.unwrap();
    let err = join(&n2.transport(PAIR_ALPN, Auto), &offer, &second, "two").await.unwrap_err();
    assert!(matches!(err, NetError::Remote(_)), "got {err:?}");
    assert!(!a.membership.admits(&second.id()));
}

/// An in-memory workspace for the remote proxy test.
#[derive(Default)]
struct Files(Mutex<std::collections::BTreeMap<PathBuf, Vec<u8>>>);

impl Workspace for Files {
    fn list(&self, dir: &Path) -> std::io::Result<Vec<PathBuf>> {
        Ok(self.0.lock().unwrap().keys().filter(|p| p.parent() == Some(dir)).cloned().collect())
    }
    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        self.0
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"))
    }
    fn write(&self, path: &Path, contents: &[u8]) -> std::io::Result<()> {
        self.0.lock().unwrap().insert(path.to_owned(), contents.to_vec());
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_workspace_over_iroh() {
    let a = first_device().await;
    let (b_key, b_node, _b_membership) = pair(&a, "tablet").await;
    let files = Arc::new(Files::default());
    let _server = a
        .node
        .serve(a.membership.clone())
        .service(WORKSPACE_ALPN, Compressed(WorkspaceService::new(files.clone())))
        .spawn();
    let a_addr = a.node.addr().await;
    let _ = b_key;

    let remote = RemoteWorkspace::new(
        Compressed(b_node.transport(WORKSPACE_ALPN, Direct)),
        a_addr,
        tokio::runtime::Handle::current(),
    );
    // The proxy blocks, so it runs on a blocking thread like the UI thread would.
    tokio::task::spawn_blocking(move || {
        remote.write(Path::new("notes/todo.txt"), b"write tests").unwrap();
        assert_eq!(remote.read(Path::new("notes/todo.txt")).unwrap(), b"write tests");
        assert_eq!(remote.list(Path::new("notes")).unwrap(), vec![PathBuf::from("notes").join("todo.txt")]);
        assert_eq!(remote.read(Path::new("none")).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        assert_eq!(remote.read(Path::new("../secret")).unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
    })
    .await
    .unwrap();
    assert_eq!(files.read(Path::new("notes/todo.txt")).unwrap(), b"write tests");
}
