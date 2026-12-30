//! Scenarios about agents on a node (alpha criterion 4). The desktop is a real node of this
//! process (`taco_node_runner::node::Node`, iroh on loopback) that hosts the scripted ACP agent of
//! `taco-agents` on a fake crate in its own git repository; no editor window is open on it. The
//! tablet is a second node of the same group plus an application instance whose agents connector
//! is that node's, so every request and every signed decision of a scenario travels over the same
//! service a real tablet uses.
//!
//! | Step | Meaning |
//! |------|---------|
//! | `Given an agent runs on a node on the branch "agent/x"` | the nodes, the repository, the agent `x` |
//! | `Given the nodes of the group are up and the tablet shows the agents panel` | the nodes and the tablet's application, no agent yet |
//! | `Given no editor window is open on the desktop` | there is only the node on the desktop |
//! | `When the agent asks for permission to run a command` | prompts the agent; the request waits |
//! | `When the agent asks for permission to edit "src/a.rs"` | the same for an edit with a diff |
//! | `Then the tablet shows the request in the approval inbox` | starts the tablet's application, opens the panel |
//! | `Then approving it from the tablet lets the agent continue` | clicks Allow once; the turn ends |
//! | `When a device outside the group signs an approval for it` | a decision of a key no one enrolled |
//! | `Then the node refuses it and the request still waits` | the node's answer and the inbox |
//! | `Given the agent has changed two files on its branch` | two edits, both allowed by the tablet's key |
//! | `When the user opens the review on the tablet` | the panel's Review changes button |
//! | `Then the diff view lists the two files as changes` | the review's file list |
//! | `Then accepting a change merges it into the working branch` | the two presses, then the repository |

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use cucumber::step::Context;
use futures::future::LocalBoxFuture;
use taco_agent::fake_server::{FakeServer, Reply, Wire};
use taco_agents::model::OptionKind;
use taco_agents::{AgentRequest, AgentResponse, AgentStatus, AgentsConnector, Outcome, PendingView, StartSpec};
use taco_app::HostPaths;
use taco_automation::{ActionKind, Target};
use taco_identity::DeviceKey;
use taco_net::RelayChoice;
use taco_node::caps::FormFactor;
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::log::Logger;
use taco_node_runner::node::Node;
use taco_node_runner::runner::RunConfig;
use taco_policy::MachineSettings;

use crate::headless::HeadlessDriver;
use crate::ports::free_port;
use crate::project::Project;
use crate::world::TacoWorld;

const NODE: &str = "desktop";

/// A temporary folder, removed on drop.
struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Temp {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-agents-acc-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a temporary folder");
        Temp(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git is needed for the agent scenarios");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A binary of the workspace: the one `var` names, else the one beside the test binaries, built on
/// demand with the cargo that runs the tests.
pub(crate) fn built_binary(var: &str, package: &str, bin: &str) -> PathBuf {
    if let Some(p) = std::env::var_os(var) {
        return PathBuf::from(p);
    }
    let exe = std::env::current_exe().expect("the path of the test binary");
    // The profile directory (`target/debug`) is the ancestor that holds `.fingerprint`; with the newer
    // layout of build directories it is the one named after the profile.
    let profile_dir = exe
        .ancestors()
        .find(|p| p.join(".fingerprint").is_dir() || p.file_name().is_some_and(|n| n == "debug" || n == "release"))
        .expect("the target directory of the test binary")
        .to_owned();
    let name = if cfg!(windows) { format!("{bin}.exe") } else { bin.to_owned() };
    let path = profile_dir.join(name);
    if !path.exists() {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
        let status = Command::new(cargo)
            .args(["build", "-q", "-p", package, "--bin", bin])
            .env("CARGO_TARGET_DIR", profile_dir.parent().expect("the target directory"))
            .status()
            .expect("cargo builds the binary");
        assert!(status.success(), "building {bin} failed");
    }
    path
}

/// The scripted agent: `TACO_FAKE_ACP_AGENT`, else the binary beside the test binaries.
fn fake_agent() -> PathBuf {
    built_binary("TACO_FAKE_ACP_AGENT", "taco-agents", "taco-fake-acp-agent")
}

/// Taco's own agent: `TACO_AGENT_BIN`, else the binary beside the test binaries.
fn taco_agent() -> PathBuf {
    built_binary("TACO_AGENT_BIN", "taco-agent", "taco-agent")
}

/// A tiny static HTTP server on `127.0.0.1:0` serving fake HTML for web-panel acceptance tests.
struct LocalStaticServer {
    url: String,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LocalStaticServer {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback static server");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("local addr").port();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            let body = "<!doctype html><html><head><title>Local spec</title></head><body><h1>Demo</h1></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            while !flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut s, _)) => {
                        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0u8; 1024];
                        let _ = s.read(&mut buf);
                        let _ = s.write_all(resp.as_bytes());
                        let _ = s.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    Err(_) => break,
                }
            }
        });
        Self { url: format!("http://127.0.0.1:{port}/spec"), stop, thread: Some(thread) }
    }
}

impl Drop for LocalStaticServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Everything of an agent scenario: the two nodes, the repository and the tablet's key.
pub struct Rig {
    connector: Arc<dyn AgentsConnector>,
    tablet_key: DeviceKey,
    tablet_dir: PathBuf,
    repo: PathBuf,
    agent: String,
    /// What the node answered to the last decision of an outsider.
    refused: Option<String>,
    /// The scripted model server of the Taco agent scenarios.
    model: Option<FakeServer>,
    /// Optional local static HTTP server on 127.0.0.1 for `taco_propose_url` scenarios.
    local_web: Option<LocalStaticServer>,
    // The nodes go before the folders they use.
    _tablet_node: Node,
    _desktop_node: Node,
    _root: Temp,
}

fn config(dir: &Path, name: &str, port: u16, machine: &str, form: FormFactor) -> RunConfig {
    let mut c = RunConfig::new(GroupDir::new(dir), name);
    c.bind = Some(format!("127.0.0.1:{port}").parse().expect("an address"));
    c.relay = RelayChoice::None;
    c.form_factor = form;
    c.machine = MachineSettings::from_toml(machine).expect("machine settings");
    c.gossip_interval = Duration::from_millis(150);
    c.peers_poll = Duration::from_millis(300);
    c.log = Logger::silent();
    c
}

impl Rig {
    fn start() -> Rig {
        Rig::start_with(None)
    }

    /// Hosts Taco's own agent (kind `taco`) in place of the scripted one, behind a model server that answers
    /// from a script the steps add to.
    fn start_taco() -> Rig {
        Rig::start_with(Some(FakeServer::start(Wire::OpenAi, Vec::new())))
    }

    fn start_with(model: Option<FakeServer>) -> Rig {
        let root = Temp::new("rig");
        let (d_dir, t_dir) = (root.0.join("desktop"), root.0.join("tablet"));
        let (desktop, tablet) = (GroupDir::new(&d_dir), GroupDir::new(&t_dir));
        let d_id = desktop.init(NODE).expect("a group");
        let t_id = tablet.new_device().expect("a device key");
        desktop.enroll(t_id, "tablet").expect("enroll the tablet");
        std::fs::copy(d_dir.join("group.state"), t_dir.join("group.state")).expect("the signed device list");
        let (d_port, t_port) = (free_port(), free_port());
        std::fs::write(d_dir.join("peers.txt"), format!("{t_id} addr=127.0.0.1:{t_port}\n")).expect("peers");
        std::fs::write(t_dir.join("peers.txt"), format!("{d_id} addr=127.0.0.1:{d_port}\n")).expect("peers");

        // The repository the agent works in: the demo crate, committed on `main`.
        let repo = root.0.join("demo");
        std::fs::create_dir_all(&repo).expect("the repository folder");
        for (path, text) in crate::project::DEMO.iter().filter(|(p, _)| !p.starts_with("target")) {
            let full = repo.join(path);
            std::fs::create_dir_all(full.parent().expect("a parent")).expect("a folder");
            std::fs::write(full, text).expect("a file");
        }
        git(&repo, &["init", "-q", "-b", "main"]);
        // The bytes the agent wrote are what the repository holds, on a runner with core.autocrlf=true too.
        git(&repo, &["config", "core.autocrlf", "false"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "demo"]);

        let kinds = match &model {
            None => format!("[agents.kinds.fake]\nprogram = {:?}\n", fake_agent().to_string_lossy()),
            Some(server) => format!(
                "[agents.kinds.taco]\nprogram = {:?}\nargs = [\"--endpoint\", {:?}, \"--model\", \"scripted\", \"--command-timeout\", \"60\", \"--session-dir\", {:?}]\n",
                taco_agent().to_string_lossy(),
                server.url(),
                root.0.join("taco-sessions").to_string_lossy()
            ),
        };
        let machine = format!("[agents.repos]\ndemo = {repo:?}\n{kinds}", repo = repo.to_string_lossy());
        let desktop_node = Node::start(config(&d_dir, NODE, d_port, &machine, FormFactor::Desktop)).expect("the node");
        let tablet_node =
            Node::start(config(&t_dir, "tablet", t_port, "[[exclude]]\nkind = \"agent\"\n", FormFactor::Tablet))
                .expect("the tablet's node");
        let connector = tablet_node.agents_connector();
        let deadline = Instant::now() + Duration::from_secs(30);
        while connector.nodes().is_empty() {
            assert!(Instant::now() < deadline, "the tablet never heard of a node that hosts agents");
            std::thread::sleep(Duration::from_millis(100));
        }
        let tablet_key = tablet.load().expect("the tablet's identity").device;
        Rig {
            connector,
            tablet_key,
            tablet_dir: t_dir,
            repo,
            agent: String::new(),
            refused: None,
            model,
            local_web: None,
            _tablet_node: tablet_node,
            _desktop_node: desktop_node,
            _root: root,
        }
    }

    fn call(&self, request: AgentRequest) -> AgentResponse {
        self.connector.call(NODE, &request).unwrap_or_else(|e| panic!("calling the node: {e}"))
    }

    fn snapshot(&self) -> Option<taco_agents::AgentSnapshot> {
        let AgentResponse::Agents(all) = self.call(AgentRequest::List) else { return None };
        all.into_iter().find(|a| a.name == self.agent)
    }

    fn pending(&self) -> Vec<PendingView> {
        match self.call(AgentRequest::Approvals) {
            AgentResponse::Approvals(p) => p,
            other => panic!("not approvals: {other:?}"),
        }
    }

    fn wait<T>(&self, what: &str, mut check: impl FnMut(&Rig) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(v) = check(self) {
                return v;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn prompt(&self, text: &str) {
        let done = self.call(AgentRequest::Prompt { agent: self.agent.clone(), text: text.to_owned() });
        assert_eq!(done, AgentResponse::Done, "prompting the agent");
    }

    /// The tablet's decision on every request that waits, until the agent is idle.
    fn allow_everything(&self) {
        self.wait("the agent to finish", |rig| {
            for p in rig.pending() {
                let option = p.option(OptionKind::AllowOnce).expect("an allow option").id.clone();
                let signed = p.sign(&rig.tablet_key, Outcome::Selected(option)).expect("a signed decision");
                let _ = rig.call(AgentRequest::Decide { signed });
            }
            rig.snapshot().filter(|s| s.status == AgentStatus::Idle).map(|_| ())
        });
    }

    fn worktree(&self) -> PathBuf {
        self._root.0.join("desktop/work/agents/demo").join(&self.agent)
    }
}

fn rig(w: &mut TacoWorld) -> &mut Rig {
    w.agents.as_mut().expect("Given an agent runs on a node on the branch ...")
}

macro_rules! step {
    ($name:ident, |$w:ident, $a:ident| $body:block) => {
        fn $name<'a>($w: &'a mut TacoWorld, ctx: Context) -> LocalBoxFuture<'a, ()> {
            Box::pin(async move {
                let $a: Vec<String> =
                    ctx.matches.iter().skip(1).map(|(_, m)| m.replace("\\n", "\n").replace("\\\"", "\"")).collect();
                let _ = &$a;
                $body
            })
        }
    };
}

/// The tablet's application, started once, with the agents panel open.
fn tablet_panel(w: &mut TacoWorld) {
    if w.driver.is_none() {
        let (connector, dir) = {
            let r = rig(w);
            (r.connector.clone(), r.tablet_dir.clone())
        };
        let project = Project::demo_in_temp();
        let host = HostPaths { group: None, machine: None, identity: Some(dir) };
        let driver = HeadlessDriver::start_with_agents(project.dir(), host, connector);
        w.project = Some(project);
        w.driver = Some(Box::new(driver));
        w.eventually("the file tree to list README.md", |t| t.find("tree item", "README.md").map(|_| ()));
        w.driver().key("ctrl-shift-a").expect("open the agents panel");
    }
}

step!(agent_runs, |w, a| {
    let branch = &a[0];
    let name = branch.strip_prefix("agent/").unwrap_or(branch).to_owned();
    let mut rig = Rig::start();
    let started = rig.call(AgentRequest::Start(StartSpec {
        name: name.clone(),
        kind: "fake".into(),
        repo: "demo".into(),
        base: String::new(),
        task: String::new(),
        title: None,
    }));
    assert_eq!(started, AgentResponse::Done, "starting the agent");
    rig.agent = name;
    let snap = rig.wait("the agent", |r| r.snapshot());
    assert_eq!(snap.branch, *branch);
    w.agents = Some(rig);
});

step!(nodes_up, |w, a| {
    w.agents = Some(Rig::start());
    tablet_panel(w);
});

step!(no_editor_window, |w, a| {
    // The agent runs on a node. The only application instance is the tablet's, and it starts later.
    assert!(w.driver.is_none(), "an editor window is open");
    assert!(rig(w).snapshot().is_some());
});

step!(asks_to_run, |w, a| {
    let r = rig(w);
    r.prompt("run cargo test");
    r.wait("a request to wait", |r| r.pending().first().map(|_| ()));
});

step!(asks_to_edit, |w, a| {
    let r = rig(w);
    r.prompt(&format!("edit {} pub fn made_by_the_agent() {{}}", a[0]));
    r.wait("a request to wait", |r| r.pending().first().map(|_| ()));
});

step!(tablet_shows_request, |w, a| {
    tablet_panel(w);
    w.eventually("the request in the approval inbox", |t| {
        t.by_role("group")
            .iter()
            .any(|n| n.label.as_deref().is_some_and(|l| l.starts_with("Approval request:")))
            .then_some(())
    });
    w.eventually("the badge in the status bar", |t| {
        t.by_role("status")
            .iter()
            .any(|n| n.value.as_deref().is_some_and(|v| v.contains("Agents: 1 request to answer")))
            .then_some(())
    });
});

step!(tablet_shows_edit, |w, a| {
    let path = a[0].to_owned();
    tablet_panel(w);
    w.eventually("the Show diff button", |t| t.find("button", "Show diff").map(|_| ()));
    w.driver().act(&Target::find("button", "Show diff"), ActionKind::Click).expect("click Show diff");
    w.eventually(&format!("the proposed file {path}"), |t| {
        t.find("list box option", &format!("added: {path}")).map(|_| ())
    });
    w.eventually("the diff of the proposal", |t| {
        t.by_role("region")
            .iter()
            .any(|n| n.label.as_deref().is_some_and(|l| l.starts_with("Proposed edit of")))
            .then_some(())
    });
    w.driver().act(&Target::find("button", "Close proposal"), ActionKind::Click).expect("close the proposal");
    w.eventually("the proposal to close", |t| t.find("button", "Allow once").map(|_| ()));
});

fn click_allow(w: &mut TacoWorld) {
    w.eventually("the Allow once button", |t| t.find("button", "Allow once").map(|_| ()));
    w.driver().act(&Target::find("button", "Allow once"), ActionKind::Click).expect("click Allow once");
}

step!(approve_on_tablet, |w, a| {
    click_allow(w);
});

step!(agent_continues, |w, a| {
    click_allow(w);
    let r = rig(w);
    r.wait("the turn to end after the approval", |r| {
        let s = r.snapshot()?;
        (s.status == AgentStatus::Idle && s.pending_approvals == 0).then_some(())
    });
    assert!(r.pending().is_empty());
    let AgentResponse::Activity { lines, .. } = r.call(AgentRequest::Activity { agent: r.agent.clone(), since: 0 })
    else {
        panic!("not activity")
    };
    assert!(lines.iter().any(|l| l.contains("tool done")), "the tool call did not complete: {lines:?}");
    w.eventually("the badge to go", |t| {
        t.by_role("status").iter().all(|n| !n.value.as_deref().unwrap_or("").contains("to answer")).then_some(())
    });
});

step!(file_not_yet, |w, a| {
    let r = rig(w);
    assert!(!r.worktree().join(&a[0]).exists(), "{} exists before the approval", a[0]);
});

step!(file_on_branch, |w, a| {
    let r = rig(w);
    r.wait("the agent to finish", |r| r.snapshot().filter(|s| s.status == AgentStatus::Idle).map(|_| ()));
    let text = std::fs::read_to_string(r.worktree().join(&a[0])).expect("the file in the agent's worktree");
    assert!(text.contains("made_by_the_agent"), "{text}");
});

step!(repo_lacks_file, |w, a| {
    let r = rig(w);
    assert!(!r.repo.join(&a[0]).exists(), "{} is already in the repository", a[0]);
});

step!(outsider_signs, |w, a| {
    let r = rig(w);
    let view = r.pending().into_iter().next().expect("a request that waits");
    let outsider = DeviceKey::generate();
    let option = view.option(OptionKind::AllowOnce).expect("an allow option").id.clone();
    let signed = view.sign(&outsider, Outcome::Selected(option)).expect("a signed decision");
    r.refused = match r.call(AgentRequest::Decide { signed }) {
        AgentResponse::Error(e) => Some(e),
        other => panic!("the node took the decision of a device outside the group: {other:?}"),
    };
});

step!(node_refused, |w, a| {
    let r = rig(w);
    let why = r.refused.clone().expect("a refused decision");
    assert!(why.contains("not valid"), "{why}");
    assert_eq!(r.pending().len(), 1, "the request must still wait");
    assert_eq!(r.snapshot().expect("the agent").status, AgentStatus::WaitingForApproval);
});

step!(two_files_changed, |w, a| {
    let r = rig(w);
    r.prompt("edit src/first.rs pub fn first() {}");
    r.allow_everything();
    r.prompt("edit src/second.rs pub fn second() {}");
    r.allow_everything();
    let snap = r.snapshot().expect("the agent");
    assert_eq!(snap.changed_files, ["src/first.rs", "src/second.rs"]);
});

step!(open_review, |w, a| {
    tablet_panel(w);
    w.eventually("the agent in the panel", |t| {
        t.by_role("button")
            .iter()
            .any(|n| n.label.as_deref().is_some_and(|l| l.starts_with("Session: example on desktop")))
            .then_some(())
    });
    w.driver().act(&Target::find("button", "Review changes"), ActionKind::Click).expect("click Review changes");
});

step!(diff_lists_files, |w, a| {
    for path in ["src/first.rs", "src/second.rs"] {
        w.eventually(&format!("{path} in the review"), |t| {
            t.find("list box option", &format!("added: {path}")).map(|_| ())
        });
    }
    w.eventually("the diff of the first file", |t| t.find("group", "Diff: src/first.rs").map(|_| ()));
    w.eventually("the review panel", |t| {
        t.by_role("region")
            .iter()
            .any(|n| n.label.as_deref().is_some_and(|l| l.starts_with("Review agent/example against main")))
            .then_some(())
    });
    if let Some(dir) = w.settings.report_dir.clone() {
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(png) = w.driver().screenshot() {
            let _ = std::fs::write(dir.join("agents-review-diff-view.png"), png);
        }
    }
});

step!(accept_merges, |w, a| {
    w.driver().act(&Target::find("button", "Accept changes"), ActionKind::Click).expect("first press");
    w.eventually("the confirmation", |t| t.find("button", "Confirm merge into main").map(|_| ()));
    // Nothing is merged before the second press.
    assert!(!rig(w).repo.join("src/first.rs").exists());
    w.driver().act(&Target::find("button", "Confirm merge into main"), ActionKind::Click).expect("second press");
    w.eventually("the status line to say it was accepted", |t| {
        t.by_role("status")
            .iter()
            .any(|n| n.value.as_deref().is_some_and(|v| v.contains("accepted: merged agent/example into main")))
            .then_some(())
    });
    let r = rig(w);
    assert_eq!(
        std::fs::read_to_string(r.repo.join("src/first.rs")).expect("first.rs in the repository"),
        "pub fn first() {}\n"
    );
    assert!(r.repo.join("src/second.rs").exists());
    assert!(git(&r.repo, &["log", "--format=%s", "-3"]).contains("Merge agent/example into main"));
    // The review closed; the branch is still there.
    git(&r.repo, &["rev-parse", "--verify", "agent/example"]);
    w.eventually("the review to close", |t| t.find("button", "Accept changes").is_none().then_some(()));
});

// Taco's own agent (`agent_taco.feature`): the node hosts `taco-agent` behind a scripted model server.

impl Rig {
    fn model(&self) -> &FakeServer {
        self.model.as_ref().expect("a scripted model: use a step that starts a Taco agent")
    }

    /// The lines of the agent's activity so far.
    fn activity(&self) -> Vec<String> {
        match self.call(AgentRequest::Activity { agent: self.agent.clone(), since: 0 }) {
            AgentResponse::Activity { lines, .. } => lines,
            other => panic!("not activity: {other:?}"),
        }
    }

    /// Whether any request to the model carried `text` in the output of a tool.
    fn model_was_told(&self, text: &str) -> bool {
        self.model().requests().iter().any(|r| {
            r.body["messages"].as_array().is_some_and(|m| {
                m.iter().any(|m| m["role"] == "tool" && m["content"].as_str().is_some_and(|c| c.contains(text)))
            })
        })
    }
}

fn start_taco_agent(rig: &mut Rig, branch: &str) {
    let name = branch.strip_prefix("agent/").unwrap_or(branch).to_owned();
    let started = rig.call(AgentRequest::Start(StartSpec {
        name: name.clone(),
        kind: "taco".into(),
        repo: "demo".into(),
        base: String::new(),
        task: String::new(),
        title: None,
    }));
    assert_eq!(started, AgentResponse::Done, "starting the Taco agent");
    rig.agent = name;
    let snap = rig.wait("the agent", |r| r.snapshot());
    assert_eq!(snap.branch, branch);
}

step!(taco_agent_runs, |w, a| {
    let mut rig = Rig::start_taco();
    start_taco_agent(&mut rig, &a[0]);
    w.agents = Some(rig);
});

step!(taco_nodes_up, |w, a| {
    w.agents = Some(Rig::start_taco());
    tablet_panel(w);
});

step!(model_answers, |w, a| {
    rig(w).model().push(Reply::Text(a[0].clone()));
});

step!(model_runs, |w, a| {
    rig(w).model().push(Reply::call("run_command", serde_json::json!({"command": a[0]})));
});

step!(model_creates, |w, a| {
    rig(w).model().push(Reply::call("create_file", serde_json::json!({"path": a[0], "content": a[1]})));
});

step!(model_goes_on, |w, a| {
    rig(w).model().push(Reply::Slow { words: 4000, delay_ms: 25 });
});

step!(agent_given_task, |w, a| {
    rig(w).prompt(&a[0]);
});

step!(agent_waits_for_answer, |w, a| {
    rig(w).wait("a request to wait", |r| r.pending().first().map(|_| ()));
});

step!(model_told, |w, a| {
    let r = rig(w);
    r.wait(&format!("the model to be told {:?}", a[0]), |r| r.model_was_told(&a[0]).then_some(()));
});

step!(model_got_task, |w, a| {
    let r = rig(w);
    let first = r.wait("the first request to the model", |r| r.model().requests().into_iter().next());
    let task = first.body["messages"][1]["content"].as_str().unwrap_or("").to_owned();
    assert_eq!(task, a[0], "the task the model was given");
    assert_eq!(first.body["model"], "scripted");
});

step!(agent_said, |w, a| {
    let r = rig(w);
    let name = a[0].clone();
    r.agent = name;
    r.wait(&format!("the agent to say {:?}", a[1]), |r| r.activity().iter().any(|l| l.contains(&a[1])).then_some(()));
});

step!(agent_is_writing, |w, a| {
    let r = rig(w);
    r.wait("text from the model", |r| r.activity().iter().any(|l| l.contains("word1")).then_some(()));
});

step!(tablet_cancels, |w, a| {
    tablet_panel(w);
    w.eventually("the agent in the panel", |t| {
        t.by_role("button")
            .iter()
            .any(|n| n.label.as_deref().is_some_and(|l| l.starts_with("Session: example on desktop")))
            .then_some(())
    });
    w.driver().act(&Target::find("button", "Cancel turn"), ActionKind::Click).expect("click Cancel turn");
});

step!(agent_idle_again, |w, a| {
    let r = rig(w);
    r.wait("the agent to be idle", |r| r.snapshot().filter(|s| s.status == AgentStatus::Idle).map(|_| ()));
    let lines = r.activity();
    assert!(lines.iter().any(|l| l.contains("turn ended: Cancelled")), "{lines:?}");
});

step!(model_saw_hang_up, |w, a| {
    let r = rig(w);
    r.wait("the model server to see the connection close", |r| (r.model().hung_up() >= 1).then_some(()));
});

step!(model_added_two_files, |w, a| {
    let r = rig(w);
    for (path, text, done) in [
        ("src/first.rs", "pub fn first() {}\n", "First added."),
        ("src/second.rs", "pub fn second() {}\n", "Second added."),
    ] {
        r.model().push(Reply::call("create_file", serde_json::json!({"path": path, "content": text})));
        r.model().push(Reply::Text(done.into()));
        r.prompt(&format!("Add {path}"));
        r.allow_everything();
    }
    let snap = r.snapshot().expect("the agent");
    assert_eq!(snap.changed_files, ["src/first.rs", "src/second.rs"]);
});

step!(tablet_shows_agents, |w, a| {
    tablet_panel(w);
    let agent = rig(w).agent.clone();
    w.eventually("the agent in the panel", |t| {
        t.by_role("button")
            .iter()
            .any(|n| n.label.as_deref().is_some_and(|l| l.starts_with(&format!("Session: {agent} on {NODE}"))))
            .then_some(())
    });
});

step!(agent_presents_open_file, |w, a| {
    let path = &a[0];
    let line: u32 = a[1].parse().expect("line number");
    let r = rig(w);
    let payload = serde_json::json!({"path": path, "line": line, "column": 1});
    r.prompt(&format!("present taco_open_file {payload}"));
    r.wait("open_file turn idle", |r| r.snapshot().filter(|s| s.status == AgentStatus::Idle).map(|_| ()));
});

step!(agent_presents_highlight, |w, a| {
    let start: u32 = a[0].parse().expect("start line");
    let end: u32 = a[1].parse().expect("end line");
    let path = &a[2];
    let label = &a[3];
    let r = rig(w);
    let payload = serde_json::json!({
        "path": path,
        "ranges": [{"start_line": start, "end_line": end}],
        "style": "underline",
        "tone": "cue",
        "label": label
    });
    r.prompt(&format!("present taco_highlight {payload}"));
    r.wait("highlight turn idle", |r| r.snapshot().filter(|s| s.status == AgentStatus::Idle).map(|_| ()));
});

step!(agent_presents_mark_panel, |w, a| {
    let panel = &a[0];
    let label = &a[1];
    let r = rig(w);
    let payload = serde_json::json!({
        "target": {"type": "element", "kind": "panel", "name": panel},
        "label": label
    });
    r.prompt(&format!("present taco_mark {payload}"));
    r.wait("mark turn idle", |r| r.snapshot().filter(|s| s.status == AgentStatus::Idle).map(|_| ()));
});

step!(tablet_shows_highlight_note, |w, a| {
    let label = a[0].clone();
    let agent = a[1].clone();
    w.eventually(&format!("highlight note {label:?} by {agent:?}"), |t| {
        t.by_role("note")
            .iter()
            .any(|n| n.label.as_deref().is_some_and(|l| l.contains(&agent) && l.contains(&label)))
            .then_some(())
    });
});

step!(tablet_shows_mark_note, |w, a| {
    let label = a[0].clone();
    let agent = a[1].clone();
    let target = a[2].clone();
    w.eventually(&format!("mark note {label:?} by {agent:?} on {target:?}"), |t| {
        t.by_role("note")
            .iter()
            .any(|n| {
                n.label.as_deref().is_some_and(|l| l.contains(&agent) && l.contains(&label) && l.contains(&target))
            })
            .then_some(())
    });
});

step!(tablet_dismisses_marks, |w, a| {
    w.eventually("the Dismiss marks button", |t| t.find("button", "Dismiss marks").map(|_| ()));
    w.driver().act(&Target::find("button", "Dismiss marks"), ActionKind::Click).expect("click Dismiss marks");
});

step!(tablet_no_present_notes, |w, a| {
    let agent = a[0].clone();
    w.eventually(&format!("no presentation notes by {agent:?}"), |t| {
        t.by_role("note").iter().all(|n| !n.label.as_deref().unwrap_or("").contains(&agent)).then_some(())
    });
});

step!(agent_proposes_local_page, |w, a| {
    let title = a[0].clone();
    let reason = a[1].clone();
    let r = rig(w);
    let server = LocalStaticServer::start();
    let url = server.url.clone();
    r.local_web = Some(server);
    let payload = serde_json::json!({"url": url, "title": title, "reason": reason});
    r.prompt(&format!("present taco_propose_url {payload}"));
    r.wait("propose_url turn idle", |r| r.snapshot().filter(|s| s.status == AgentStatus::Idle).map(|_| ()));
});

step!(tablet_shows_web_proposal_card, |w, a| {
    let agent = a[0].clone();
    let title = a[1].clone();
    let url = rig(w).local_web.as_ref().expect("local static server").url.clone();
    w.eventually(&format!("web proposal card by {agent:?} titled {title:?}"), |t| {
        let has_card = t
            .by_role("group")
            .iter()
            .any(|n| n.label.as_deref().is_some_and(|l| l.contains(&agent) && l.contains(&title) && l.contains(&url)));
        (has_card && t.find("button", "Open").is_some() && t.find("button", "Dismiss").is_some()).then_some(())
    });
});

step!(web_panel_not_open, |w, _a| {
    w.eventually("Web panel closed", |t| t.find("text input", "Web address").is_none().then_some(()));
});

step!(tablet_opens_proposed_page, |w, _a| {
    w.eventually("Open button on proposal card", |t| t.find("button", "Open").map(|_| ()));
    w.driver().act(&Target::find("button", "Open"), ActionKind::Click).expect("click Open");
});

step!(tablet_shows_local_url_in_address_bar, |w, _a| {
    let url = rig(w).local_web.as_ref().expect("local static server").url.clone();
    w.eventually(&format!("Web address bar showing {url}"), |t| {
        t.find("text input", "Web address").filter(|n| n.value.as_deref() == Some(url.as_str())).map(|_| ())
    });
});

step!(tablet_closes_web_page, |w, _a| {
    w.eventually("Close web page button", |t| t.find("button", "Close web page").map(|_| ()));
    w.driver().act(&Target::find("button", "Close web page"), ActionKind::Click).expect("click Close web page");
});

step!(agent_present_perm_call, |w, a| {
    let tool = &a[0];
    let payload = &a[1];
    let r = rig(w);
    r.prompt(&format!("present_perm {tool} {payload}"));
    r.wait(&format!("present_perm {tool} turn idle"), |r| {
        r.snapshot().filter(|s| s.status == AgentStatus::Idle).map(|_| ())
    });
});

step!(node_inbox_empty, |w, _a| {
    let r = rig(w);
    assert!(r.pending().is_empty(), "expected empty ACP approval inbox, got: {:?}", r.pending());
});

step!(agent_activity_contains, |w, a| {
    let needle = a[0].clone();
    let r = rig(w);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let lines = r.activity();
        if lines.iter().any(|l| l.contains(&needle)) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for agent activity containing {needle:?}; got: {lines:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
});

/// Ensures the tablet has completed its initial `PresentSync` (so `UiSnapshot` is live on the node).
fn ensure_tablet_present_synced(w: &mut TacoWorld) {
    w.eventually("Follow agent toggle on tablet", |t| t.find("button", "Follow agent").map(|_| ()));
    // Pump the headless tablet a few frames so the immediate PresentSync completes.
    for _ in 0..8 {
        w.driver().wait(Duration::from_millis(60));
    }
}

step!(agent_calls_mcp_sync, |w, a| {
    ensure_tablet_present_synced(w);
    let tool = &a[0];
    let payload = &a[1];
    let r = rig(w);
    r.prompt(&format!("present {tool} {payload}"));
    r.wait(&format!("{tool} turn idle"), |r| r.snapshot().filter(|s| s.status == AgentStatus::Idle).map(|_| ()));
});

step!(agent_starts_mcp_async, |w, a| {
    ensure_tablet_present_synced(w);
    let tool = &a[0];
    let payload = &a[1];
    let r = rig(w);
    r.prompt(&format!("present {tool} {payload}"));
});

step!(tablet_shows_ui_approval_card, |w, a| {
    let agent = a[0].clone();
    let snippet = a[1].clone();
    w.eventually(&format!("UI approval card for {agent:?} containing {snippet:?}"), |t| {
        t.by_role("group")
            .iter()
            .any(|n| {
                n.label.as_deref().is_some_and(|l| {
                    l.starts_with("UI approval request:") && l.contains(&agent) && l.contains(&snippet)
                })
            })
            .then_some(())
    });
});

step!(tablet_allows_ui_action_once, |w, _a| {
    w.eventually("Allow once button on UI approval card", |t| t.find("button", "Allow once").map(|_| ()));
    // Allow one layout frame so pinned-bottom chat scroll settles before clicking.
    let _ = w.driver().tree();
    w.driver().act(&Target::find("button", "Allow once"), ActionKind::Click).expect("click Allow once");
});

step!(tablet_allows_ui_action_session, |w, _a| {
    w.eventually("Allow for this session button on UI approval card", |t| {
        t.find("button", "Allow for this session").map(|_| ())
    });
    // Allow one layout frame so pinned-bottom chat scroll settles before clicking.
    let _ = w.driver().tree();
    w.driver()
        .act(&Target::find("button", "Allow for this session"), ActionKind::Click)
        .expect("click Allow for this session");
});

step!(agent_finishes_mcp_turn, |w, a| {
    let needle = a[0].clone();
    // Wait from the moment of approval (when this step starts), pumping headless tablet frames on
    // every tick via `driver.wait(...)` so any in-flight poll completes and the next `PresentSync`
    // delivers the queued `UiActionReply` back to the node.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let tree = w.driver().tree();
        let done = {
            let r = rig(w);
            r.snapshot().is_some_and(|s| s.status == AgentStatus::Idle)
                && r.activity().iter().any(|l| l.contains(&needle))
        };
        if done {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for MCP turn containing {needle:?}; activity: {:?}\ntree:\n{}",
            rig(w).activity(),
            tree.map(|t| t.dump()).unwrap_or_default()
        );
        w.driver().wait(Duration::from_millis(80));
    }
});

step!(tablet_shows_ui_action_line, |w, a| {
    let agent = a[0].clone();
    let snippet = a[1].clone();
    w.eventually(&format!("UI action line by {agent:?} containing {snippet:?}"), |t| {
        t.by_role("note")
            .iter()
            .any(|n| {
                n.label
                    .as_deref()
                    .is_some_and(|l| l.starts_with("UI action by ") && l.contains(&agent) && l.contains(&snippet))
            })
            .then_some(())
    });
});

step!(tablet_editor_contains, |w, a| {
    let file = a[0].clone();
    let expected = a[1].clone();
    w.eventually(&format!("editor {file:?} containing {expected:?}"), |t| {
        t.find("multiline text input", &file)
            .filter(|n| n.value.as_deref().is_some_and(|v| v.contains(&expected)))
            .map(|_| ())
    });
});

step!(tablet_editor_undo, |w, _a| {
    w.eventually("multiline editor README.md", |t| t.find("multiline text input", "README.md").map(|_| ()));
    w.driver().act(&Target::find("multiline text input", "README.md"), ActionKind::Focus).expect("focus README.md");
    w.driver().key("ctrl-z").expect("press Ctrl+Z to undo");
});

step!(agent_deleted_from_node, |w, a| {
    let target = a[0].clone();
    let r = rig(w);
    r.wait("the deleted agent to disappear from the node", |r| {
        let AgentResponse::Agents(all) = r.call(AgentRequest::List) else { return None };
        (!all.iter().any(|s| s.name == target)).then_some(())
    });
    assert!(!r.worktree().exists(), "worktree {} still exists after delete", r.worktree().display());
});

/// The step definitions of the agent scenarios, added to the library's collection.
pub fn add(c: cucumber::step::Collection<TacoWorld>) -> cucumber::step::Collection<TacoWorld> {
    use regex::Regex;
    type Run = for<'a> fn(&'a mut TacoWorld, Context) -> LocalBoxFuture<'a, ()>;
    let re = |p: &str| Regex::new(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let steps: [(&str, Run); 60] = [
        (r"^the nodes of the group are up and the tablet shows the agents panel$", nodes_up),
        (r#"^an agent runs on a node on the branch "([^"]*)"$"#, agent_runs),
        (r"^no editor window is open on the desktop$", no_editor_window),
        (r"^the agent asks for permission to run a command$", asks_to_run),
        (r#"^the agent asks for permission to edit "([^"]*)"$"#, asks_to_edit),
        (r"^the tablet shows the request in the approval inbox$", tablet_shows_request),
        (r#"^the tablet shows the request with the proposed edit of "([^"]*)"$"#, tablet_shows_edit),
        (r"^the user allows it once on the tablet$", approve_on_tablet),
        (r"^approving it from the tablet lets the agent continue$", agent_continues),
        (r#"^the file "([^"]*)" does not exist in the agent's worktree yet$"#, file_not_yet),
        (r#"^the file "([^"]*)" is in the agent's worktree$"#, file_on_branch),
        (r#"^the repository's working branch does not have "([^"]*)"$"#, repo_lacks_file),
        (r"^a device outside the group signs an approval for it$", outsider_signs),
        (r"^the node refuses it and the request still waits$", node_refused),
        (r"^the agent has changed two files on its branch$", two_files_changed),
        (r"^the user opens the review on the tablet$", open_review),
        (r"^the diff view lists the two files as changes$", diff_lists_files),
        (r#"^a Taco agent runs on a node on the branch "([^"]*)" with a scripted model$"#, taco_agent_runs),
        (r"^the nodes of the group are up with a scripted model and the tablet shows the agents panel$", taco_nodes_up),
        (r#"^the model will answer "([^"]*)"$"#, model_answers),
        (r#"^the model will run the command "([^"]*)"$"#, model_runs),
        (r#"^the model will create "([^"]*)" with "([^"]*)"$"#, model_creates),
        (r"^the model will go on writing until it is stopped$", model_goes_on),
        (r#"^the agent is given the task "([^"]*)"$"#, agent_given_task),
        (r"^the agent waits for an answer$", agent_waits_for_answer),
        (r#"^the model was told the output "([^"]*)"$"#, model_told),
        (r#"^the model got the task "([^"]*)"$"#, model_got_task),
        (r#"^the agent "([^"]*)" has said "([^"]*)"$"#, agent_said),
        (r"^the agent is writing$", agent_is_writing),
        (r"^the tablet cancels the agent's turn$", tablet_cancels),
        (r"^the agent is idle again after the cancel$", agent_idle_again),
        (r"^the model server saw the connection close$", model_saw_hang_up),
        (r"^the model has added two files on the agent's branch$", model_added_two_files),
        (r"^the tablet shows the agents panel$", tablet_shows_agents),
        (r#"^the agent opens "([^"]*)" at line (\d+) on the tablet$"#, agent_presents_open_file),
        (r#"^the agent highlights lines (\d+) to (\d+) of "([^"]*)" with label "([^"]*)"$"#, agent_presents_highlight),
        (r#"^the agent marks the panel "([^"]*)" with label "([^"]*)"$"#, agent_presents_mark_panel),
        (r#"^the tablet shows the highlight note "([^"]*)" by "([^"]*)"$"#, tablet_shows_highlight_note),
        (r#"^the tablet shows the mark note "([^"]*)" by "([^"]*)" on "([^"]*)"$"#, tablet_shows_mark_note),
        (r"^the user dismisses the marks on the tablet$", tablet_dismisses_marks),
        (r#"^the tablet shows no presentation notes by "([^"]*)"$"#, tablet_no_present_notes),
        (r#"^the agent proposes a local static page titled "([^"]*)" for "([^"]*)"$"#, agent_proposes_local_page),
        (r#"^the tablet shows the web proposal card by "([^"]*)" titled "([^"]*)"$"#, tablet_shows_web_proposal_card),
        (r"^the Web panel is not open on the tablet$", web_panel_not_open),
        (r"^the user opens the proposed web page on the tablet$", tablet_opens_proposed_page),
        (r"^the tablet shows the local static page URL in the Web address bar$", tablet_shows_local_url_in_address_bar),
        (r"^the user closes the web page on the tablet$", tablet_closes_web_page),
        (
            r#"^the agent requests ACP permission for presentation tool "([^"]*)" with '([^']*)'$"#,
            agent_present_perm_call,
        ),
        (r"^the node approval inbox has no pending requests$", node_inbox_empty),
        (r#"^the agent activity contains "([^"]*)"$"#, agent_activity_contains),
        (r#"^the agent calls MCP tool "([^"]*)" with '([^']*)'$"#, agent_calls_mcp_sync),
        (r#"^the agent starts MCP tool "([^"]*)" with '([^']*)'$"#, agent_starts_mcp_async),
        (r#"^the tablet shows a UI approval card for "([^"]*)" containing "([^"]*)"$"#, tablet_shows_ui_approval_card),
        (r"^the user allows the UI action once on the tablet$", tablet_allows_ui_action_once),
        (r"^the user allows the UI action for this session on the tablet$", tablet_allows_ui_action_session),
        (r#"^the agent finishes its MCP turn with "([^"]*)"$"#, agent_finishes_mcp_turn),
        (r#"^the tablet shows a UI action line by "([^"]*)" containing "([^"]*)"$"#, tablet_shows_ui_action_line),
        (r#"^the tablet editor "([^"]*)" contains "([^"]*)"$"#, tablet_editor_contains),
        (r"^the user undoes in the tablet editor$", tablet_editor_undo),
        (r#"^the agent "([^"]*)" is gone from the node and its worktree is removed$"#, agent_deleted_from_node),
    ];
    let mut c = c;
    for (pattern, run) in steps {
        c = c.given(None, re(pattern), run).when(None, re(pattern), run).then(None, re(pattern), run);
    }
    let last = re(r"^accepting a change merges it into the working branch$");
    c.given(None, last.clone(), accept_merges as Run).when(None, last.clone(), accept_merges as Run).then(
        None,
        last,
        accept_merges as Run,
    )
}
