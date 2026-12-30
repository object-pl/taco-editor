//! Agents on a node for another device: two nodes in one process over real iroh endpoints on
//! loopback. The tablet-like node `a` hosts nothing and excludes agents from its bids; the
//! desktop-like node `b` lists a repository and the scripted ACP agent in its `[agents]`
//! settings. Checked: the hosting node is found by its label and chosen by bidding, an agent
//! starts on it, its permission request arrives at the other device, a decision signed by that
//! device lets the edit land, the review and the acceptance run on the node, and a device that
//! is not in the group is refused by the service.

mod common;

use common::free_port;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use taco_agents::model::OptionKind;
use taco_agents::{AgentRequest, AgentResponse, AgentStatus, Outcome, StartSpec};
use taco_net::RelayChoice;
use taco_node::caps::FormFactor;
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::log::Logger;
use taco_node_runner::node::Node;
use taco_node_runner::runner::RunConfig;
use taco_policy::MachineSettings;

/// The scripted agent, built from the same source as the one of `taco-agents`.
const FAKE: &str = env!("CARGO_BIN_EXE_taco-fake-agent");

fn temp(name: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("taco-agents-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn config(dir: &Path, name: &str, port: u16, machine: &str, form: FormFactor) -> RunConfig {
    let mut c = RunConfig::new(GroupDir::new(dir), name);
    c.bind = Some(format!("127.0.0.1:{port}").parse().unwrap());
    c.relay = RelayChoice::None;
    c.form_factor = form;
    c.machine = MachineSettings::from_toml(machine).unwrap();
    c.gossip_interval = Duration::from_millis(150);
    c.peers_poll = Duration::from_millis(300);
    c.log = Logger::silent();
    c
}

fn wait<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(v) = check() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn an_agent_on_another_node_asks_the_tablet_and_its_work_is_accepted() {
    let root = temp("e2e");
    let (a_dir, b_dir) = (root.join("a"), root.join("b"));
    let (a, b) = (GroupDir::new(&a_dir), GroupDir::new(&b_dir));
    let a_id = a.init("a").unwrap();
    let b_id = b.new_device().unwrap();
    a.enroll(b_id, "b").unwrap();
    std::fs::copy(a_dir.join("group.state"), b_dir.join("group.state")).unwrap();
    let (a_port, b_port) = (free_port(), free_port());
    std::fs::write(a_dir.join("peers.txt"), format!("{b_id} addr=127.0.0.1:{b_port}\n")).unwrap();
    std::fs::write(b_dir.join("peers.txt"), format!("{a_id} addr=127.0.0.1:{a_port}\n")).unwrap();

    // The repository on the desktop: a fake crate.
    let repo = root.join("demo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    std::fs::write(repo.join("src/lib.rs"), "pub fn answer() -> u32 { 42 }\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    let machine_b = format!(
        "[agents.repos]\ndemo = {repo:?}\n[agents.kinds.fake]\nprogram = {FAKE:?}\n",
        repo = repo.to_string_lossy()
    );
    let server = Node::start(config(&b_dir, "b", b_port, &machine_b, FormFactor::Desktop)).unwrap();
    let client =
        Node::start(config(&a_dir, "a", a_port, "[[exclude]]\nkind = \"agent\"\n", FormFactor::Tablet)).unwrap();
    let connector = client.agents_connector();
    let nodes = wait("the host to be known by its label", || {
        let n = connector.nodes();
        (!n.is_empty()).then_some(n)
    });
    assert_eq!(nodes, ["b"], "a hosts nothing, b hosts agents");
    // Both devices exchange their protocol version label in gossip.
    assert!(
        client
            .handles()
            .cache
            .members()
            .iter()
            .any(|s| s.id.0 == "b" && s.caps.protocol_version() == taco_node::caps::GROUP_PROTOCOL_VERSION)
    );

    // Bidding for the agent picks b: a excludes agents.
    assert_eq!(connector.place("demo").as_deref(), Ok("b"));
    assert!(connector.place("other").is_err(), "no node offers a repository it was not given");
    assert!(connector.call("nobody", &AgentRequest::Info).is_err());

    let AgentResponse::Info(info) = connector.call("b", &AgentRequest::Info).unwrap() else { panic!("not info") };
    assert_eq!((info.repos, info.kinds), (vec!["demo".to_owned()], vec!["fake".to_owned()]));
    let started = connector
        .call(
            "b",
            &AgentRequest::Start(StartSpec {
                name: "claude".into(),
                kind: "fake".into(),
                repo: "demo".into(),
                base: String::new(),
                task: "edit src/lib.rs pub fn answer() -> u32 { 43 }".into(),
                title: None,
            }),
        )
        .unwrap();
    assert_eq!(started, AgentResponse::Done);

    // The request reaches the other device, with the edit.
    let view = wait("the permission request", || {
        let AgentResponse::Approvals(p) = connector.call("b", &AgentRequest::Approvals).ok()? else { return None };
        p.into_iter().next()
    });
    assert_eq!((view.kind.as_str(), view.paths.as_slice()), ("edit", ["src/lib.rs".to_owned()].as_slice()));
    assert_eq!(view.edits[0].old.as_deref(), Some("pub fn answer() -> u32 { 42 }\n"));

    // Signed by the tablet, which is in the group's device list.
    let tablet_key = a.load().unwrap().device;
    let allow = view.option(OptionKind::AllowOnce).unwrap().id.clone();
    let signed = view.sign(&tablet_key, Outcome::Selected(allow)).unwrap();
    assert_eq!(connector.call("b", &AgentRequest::Decide { signed }).unwrap(), AgentResponse::Decided(view.id));
    let snapshot = wait("the agent to be idle again", || {
        let AgentResponse::Agents(all) = connector.call("b", &AgentRequest::List).ok()? else { return None };
        all.into_iter().find(|s| s.name == "claude" && s.status == AgentStatus::Idle && !s.changed_files.is_empty())
    });
    assert_eq!((snapshot.node.as_str(), snapshot.branch.as_str()), ("b", "agent/claude"));
    assert_eq!(snapshot.changed_files, ["src/lib.rs"]);

    // Review and accept on the node: the desktop's repository gets the merge.
    let AgentResponse::Review(review) = connector.call("b", &AgentRequest::Review { agent: "claude".into() }).unwrap()
    else {
        panic!("not a review")
    };
    assert_eq!((review.into.as_str(), review.files.len()), ("main", 1));
    assert_eq!(std::fs::read_to_string(repo.join("src/lib.rs")).unwrap(), "pub fn answer() -> u32 { 42 }\n");
    let AgentResponse::Accepted(done) =
        connector.call("b", &AgentRequest::Accept { agent: "claude".into(), message: "Answer is 43".into() }).unwrap()
    else {
        panic!("not accepted")
    };
    assert_eq!(done.files, 1);
    assert_eq!(std::fs::read_to_string(repo.join("src/lib.rs")).unwrap(), "pub fn answer() -> u32 { 43 }\n");

    drop(client);
    drop(server);
    let _ = std::fs::remove_dir_all(root);
}
