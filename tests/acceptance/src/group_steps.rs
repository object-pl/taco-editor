//! Scenarios about the devices of a group (`tests/features/group_devices.feature`): removing a device
//! in the Group panel and with `taco-node group remove`, what the removed device and a third device
//! see afterwards, and the removed machine pairing again.
//!
//! Three real nodes (`taco_node_runner::node::Node`) of one group run in the test process on
//! loopback, without a relay, each with its own group folder and a `peers.txt` that names the other
//! two. The editor of a device gets the group connector of that device's node, as it does from the
//! node it talks to. `taco-node` is the binary of the workspace: `TACO_NODE_BIN`, else the one beside
//! the test binaries, built on demand. Whether a node admits a device is asked the way that device
//! would ask: a call with the device's key from an endpoint of the test to the node's address.
//!
//! | Step | Meaning |
//! |------|---------|
//! | `Given three nodes of one group run on this machine: "a", "b" and "c"` | group folders, `peers.txt`, three nodes; "a" created the group and the scene keeps its recovery code |
//! | `Given the editor of "a" shows the Group panel` | the editor with the group connector of "a"'s node, Ctrl+Alt+G |
//! | `Then the dialog names "b" with its short id` | a dialog whose text holds the name and the first eight hex characters of the id |
//! | `When "taco-node group list" runs on the group folder of "a"` | the binary with `--group-dir` of "a" |
//! | `When "taco-node group remove b --yes --recovery-code-stdin" runs on the group folder of "a" with the recovery code on standard input` | the same, with the code of the group and a line break written to its standard input |
//! | `When I type the recovery code of the group into the password input "Recovery code"` | clicks the field and types the 12 words the group was created with |
//! | `When I type the recovery code of another group into the password input "Recovery code"` / `... with the recovery code of another group on standard input` | a code made for the step, valid but of no group of the scenario |
//! | `Given "b" has added a device "d" that "a" knows of` | a key made for "d", added with an `Add` of "b" (through the node of "b"); waits until `group.state` of "a" admits it |
//! | `Then the device "d" is ticked to leave` / `is not ticked to leave` / `When I untick the device "d"` | the check box whose label starts with "d, " |
//! | `Then the dialog says "x"` | the text of the dialog holds it |
//! | `Then the button "x" is not enabled` | the button is there and disabled |
//! | `Then the group of "a" is still at epoch 1` | `group.state` of "a" |
//! | `Then the command fails and its error contains "x"` | exit status and stderr |
//! | `Then the output of the command lists "b" under "Removed with the recovery code:" and not among the members` | the short id of "b" only after that heading |
//! | `Then the command succeeds and its output contains "x"` / `the output of the command names "b" with its short id` | exit status and stdout |
//! | `Then "a" refuses "b" because it is not a member of the group` / `within 20 seconds "a" refuses ...` | a call with "b"'s key ends with `NetError::Refused` "not a member of the group" |
//! | `Then "a" answers "b"` | a call with "b"'s key is handled: `Ok` or the node's own error answer |
//! | `When "b" leaves the group` | `taco_node_runner::node::leave_group`: the node stops, the membership files go, the key stays |
//! | `When "b" joins the group with a code that "a" shows` | `PairHost` of "a" on loopback, `join_from` on "b" |
//! | `Then "b" is in the group again under a new key` | the join succeeded, "b" has another id, `taco-node group list` of "a" names it |

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Command;
use std::time::{Duration, Instant};

use cucumber::step::Context;
use futures::future::LocalBoxFuture;
use taco_app::identity::GroupDir;
use taco_app::pair::{PairHost, join_from};
use taco_automation::{ActionKind, Target};
use taco_identity::{DeviceId, DeviceKey};
use taco_net::{NetConfig, NetError, PeerAddr, RelayChoice};
use taco_node_runner::node::{Node, leave_group};

use crate::encrypted::{Entered, Side, Strategy, TempDir, chunk, group_of, make_side, runtime};
use crate::headless::HeadlessDriver;
use crate::ports::free_port;
use crate::project::Project;
use crate::world::TacoWorld;

/// What the scenarios of the feature keep between steps.
pub struct GroupScene {
    /// First: the nodes stop before their folders are removed.
    nodes: Vec<Option<Node>>,
    host: Option<PairHost>,
    names: Vec<String>,
    ports: Vec<u16>,
    /// The id a device had before it left, once it has.
    old_ids: Vec<Option<DeviceId>>,
    /// Exit status, stdout and stderr of the last `taco-node` run.
    output: Option<(bool, String, String)>,
    joined: Option<Result<usize, String>>,
    /// The recovery code the first device created the group with, as its 12 words.
    code: String,
    /// Devices without a node or a folder, added by a device of the scene: name and key.
    extra: Vec<(String, DeviceKey)>,
    dirs: Vec<TempDir>,
}

impl GroupScene {
    fn index(&self, name: &str) -> usize {
        self.names.iter().position(|n| n == name).unwrap_or_else(|| panic!("no device {name:?} in {:?}", self.names))
    }

    fn dir(&self, name: &str) -> GroupDir {
        GroupDir::new(self.dirs[self.index(name)].path())
    }

    /// The device key a device holds now (a device that paired again holds a new one).
    fn key(&self, name: &str) -> DeviceKey {
        if let Some((_, key)) = self.extra.iter().find(|(n, _)| n == name) {
            return DeviceKey::from_secret_bytes(key.secret_bytes());
        }
        self.dir(name).ensure_device().expect("the device key")
    }

    fn address(&self, name: &str) -> PeerAddr {
        let at = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.ports[self.index(name)]);
        PeerAddr { device: self.key(name).id(), relay: None, direct: vec![at] }
    }
}

fn scene(w: &mut TacoWorld) -> &mut GroupScene {
    w.group.as_mut().expect("this step needs: Given three nodes of one group run on this machine")
}

fn taco_node() -> std::path::PathBuf {
    crate::agents::built_binary("TACO_NODE_BIN", "taco-node-runner", "taco-node")
}

/// One call with the key of `from` to the node of `to`, from an endpoint of the test.
fn call(s: &GroupScene, to: &str, from: &str) -> Result<(), NetError> {
    let key = s.key(from);
    let target = s.address(to);
    let rt = runtime();
    let probe: Entered<Side> = {
        let side = rt.block_on(async {
            // The probe serves nobody: its own list matters only for calls to it.
            let (_, state) = group_of(&[(&key, "probe")]);
            let net = NetConfig::default().with_relay(RelayChoice::None).with_bind("127.0.0.1:0".parse().unwrap());
            make_side("probe", DeviceKey::from_secret_bytes(key.secret_bytes()), state, &net, Strategy::Any, false)
                .await
        });
        Entered::new(side, &rt)
    };
    probe.net.set_peers(vec![target.clone()]);
    let net = probe.net.clone();
    let outcome = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(20), net.output(&target.device, chunk("group-devices", 0)))
            .await
            .unwrap_or_else(|_| Err(NetError::Io("no answer in time".into())))
    });
    drop(probe);
    drop(rt);
    outcome
}

fn refused_not_member(outcome: &Result<(), NetError>) -> bool {
    matches!(outcome, Err(NetError::Refused(why)) if why.contains("not a member of the group"))
}

/// Calls until `done` holds for the outcome or `wait` is over.
fn call_until(
    w: &mut TacoWorld,
    wait: Duration,
    to: &str,
    from: &str,
    what: &str,
    done: fn(&Result<(), NetError>) -> bool,
) {
    let deadline = Instant::now() + wait;
    loop {
        let outcome = call(scene(w), to, from);
        if done(&outcome) {
            return;
        }
        if Instant::now() >= deadline {
            panic!("{to} {what} {from}: the last call ended with {outcome:?}");
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The subtree of the first dialog in the tree, as text.
fn dialog_text(t: &taco_automation::TreeSnapshot) -> Option<String> {
    let start = t.nodes.iter().position(|n| taco_automation::TreeSnapshot::same_role(&n.role, "dialog"))?;
    let depth = t.nodes[start].depth;
    let mut text = String::new();
    for (i, n) in t.nodes.iter().enumerate().skip(start) {
        if i > start && n.depth <= depth {
            break;
        }
        for part in [&n.label, &n.value, &n.text, &n.description].into_iter().flatten() {
            text.push_str(part);
            text.push('\n');
        }
    }
    Some(text)
}

macro_rules! step {
    ($name:ident, |$w:ident, $a:ident| $body:block) => {
        fn $name<'a>($w: &'a mut TacoWorld, ctx: Context) -> LocalBoxFuture<'a, ()> {
            Box::pin(async move {
                let $a: Vec<String> = ctx.matches.iter().skip(1).map(|(_, m)| m.to_string()).collect();
                let _ = &$a;
                $body
            })
        }
    };
}

step!(three_nodes, |w, a| {
    let names: Vec<String> = a.clone();
    let dirs: Vec<TempDir> = names.iter().map(|n| TempDir::new(&format!("group-{n}"))).collect();
    let groups: Vec<GroupDir> = dirs.iter().map(|d| GroupDir::new(d.path())).collect();
    let code = groups[0].create_group(&names[0]).expect("a group").to_text().to_string();
    for (g, name) in groups.iter().zip(&names).skip(1) {
        let key = g.ensure_device().expect("a device key");
        groups[0].enroll(key.id(), name).expect("enroll the device");
    }
    for g in &groups[1..] {
        std::fs::copy(groups[0].path().join("group.state"), g.path().join("group.state")).expect("group.state");
    }
    let ids: Vec<DeviceId> = groups.iter().map(|g| g.ensure_device().expect("the device key").id()).collect();
    let ports: Vec<u16> = names.iter().map(|_| free_port()).collect();
    for (i, g) in groups.iter().enumerate() {
        let peers: String =
            (0..names.len()).filter(|j| *j != i).map(|j| format!("{} addr=127.0.0.1:{}\n", ids[j], ports[j])).collect();
        std::fs::write(g.path().join("peers.txt"), peers).expect("peers.txt");
    }
    let nodes = groups
        .iter()
        .zip(&names)
        .zip(&ports)
        .map(|((g, name), port)| {
            let config = crate::tasks_steps::node_config(g.path(), name, *port, "");
            Some(Node::start(config).unwrap_or_else(|e| panic!("the node of {name} starts: {e}")))
        })
        .collect();
    w.group = Some(GroupScene {
        nodes,
        host: None,
        old_ids: vec![None; names.len()],
        names,
        ports,
        output: None,
        joined: None,
        code,
        extra: Vec::new(),
        dirs,
    });
});

step!(editor_shows_group_panel, |w, a| {
    let (connector, dir) = {
        let s = scene(w);
        let i = s.index(&a[0]);
        let node = s.nodes[i].as_ref().expect("the device's node runs");
        (node.group_connector(), s.dirs[i].path().to_owned())
    };
    w.driver = None;
    let project = Project::demo_in_temp();
    let mut host = crate::project::quiet_host();
    host.identity = Some(dir);
    let connectors = taco_app::Connectors { group: Some(connector), ..taco_app::Connectors::default() };
    let d = HeadlessDriver::start_with_connectors(project.dir(), host, connectors);
    w.project = Some(project);
    w.driver = Some(Box::new(d));
    w.eventually("the file tree to list README.md", |t| t.find("tree item", "README.md").map(|_| ()));
    w.driver().key("ctrl-alt-g").expect("show the group");
    w.eventually("the row of this device in the Group panel", |t| {
        t.by_role("tree item")
            .iter()
            .find(|n| n.label.as_deref().is_some_and(|l| l.contains("(this device)")))
            .map(|_| ())
    });
});

step!(dialog_names_device, |w, a| {
    let (name, short) = (a[0].clone(), scene(w).key(&a[0]).id().short());
    w.eventually(&format!("a dialog that names {name:?} and {short}"), |t| {
        dialog_text(t).filter(|text| text.contains(&name) && text.contains(&short)).map(|_| ())
    });
});

/// Runs `taco-node` with `args`, `extra` and `--group-dir dir`, standard output and error in pipes,
/// and `input` on standard input (an empty one when `None`).
pub(crate) fn run_node_command(
    args: &str,
    extra: &[std::ffi::OsString],
    dir: &std::path::Path,
    input: Option<&str>,
) -> (bool, String, String) {
    use std::io::Write as _;
    use std::process::Stdio;
    let mut child = Command::new(taco_node())
        .args(args.split_whitespace())
        .args(extra)
        .arg("--group-dir")
        .arg(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("taco-node runs");
    let mut stdin = child.stdin.take().expect("the standard input of taco-node");
    if let Some(text) = input {
        // A command that refuses before it reads closes its end; that is its answer, not a failure here.
        let _ = stdin.write_all(text.as_bytes());
    }
    drop(stdin);
    let out = child.wait_with_output().expect("taco-node ends");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

step!(run_taco_node, |w, a| {
    let dir = scene(w).dir(&a[1]).path().to_owned();
    scene(w).output = Some(run_node_command(&a[0], &[], &dir, None));
});

step!(run_taco_node_with_code, |w, a| {
    let (dir, code) = (scene(w).dir(&a[1]).path().to_owned(), scene(w).code.clone());
    scene(w).output = Some(run_node_command(&a[0], &[], &dir, Some(&format!("{code}\n"))));
});

/// A valid recovery code of a group that no device of the scenario is in.
fn code_of_another_group() -> String {
    taco_identity::RecoveryCode::generate().to_text().to_string()
}

step!(run_taco_node_with_other_code, |w, a| {
    let dir = scene(w).dir(&a[1]).path().to_owned();
    let code = code_of_another_group();
    scene(w).output = Some(run_node_command(&a[0], &[], &dir, Some(&format!("{code}\n"))));
});

/// The last `taco-node` run of the scenario: of the recovery code scenarios, else of the group's.
pub(crate) fn last_output(w: &mut TacoWorld) -> (bool, String, String) {
    if let Some(out) = w.recovery.as_ref().and_then(|r| r.output.clone()) {
        return out;
    }
    w.group.as_ref().and_then(|g| g.output.clone()).expect("a taco-node run")
}

step!(command_fails_with, |w, a| {
    let (ok, stdout, stderr) = last_output(w);
    assert!(!ok, "taco-node succeeded:\n{stdout}\n{stderr}");
    assert!(stderr.contains(&a[0]), "the error output of taco-node lacks {:?}:\n{stderr}", a[0]);
});

step!(type_other_code, |w, a| {
    let code = code_of_another_group();
    w.eventually(&format!("the {} {:?}", a[0], a[1]), |t| t.find(&a[0], &a[1]).map(|_| ()));
    w.driver().act(&Target::find(&a[0], &a[1]), ActionKind::Click).expect("click the field");
    w.driver().text(&code).expect("type the code");
});

step!(has_added_device, |w, a| {
    let (by, name, knows) = (a[0].clone(), a[1].clone(), a[2].clone());
    let key = DeviceKey::generate();
    let id = key.id();
    scene(w).dir(&by).enroll(id, &name).unwrap_or_else(|e| panic!("{by} adds {name}: {e}"));
    scene(w).extra.push((name.clone(), key));
    let dir = scene(w).dir(&knows);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if dir.read_state().is_ok_and(|s| s.admits(&id)) {
            return;
        }
        if Instant::now() >= deadline {
            panic!("{knows} did not learn within 30 seconds that {by} added {name}");
        }
        std::thread::sleep(Duration::from_millis(250));
    }
});

/// The check box of a device in the dialog of a removal: its label starts with the name.
fn device_box<'t>(t: &'t taco_automation::TreeSnapshot, name: &str) -> Option<&'t taco_automation::protocol::NodeInfo> {
    let prefix = format!("{name}, ");
    t.by_role("check box").into_iter().find(|n| n.label.as_deref().is_some_and(|l| l.starts_with(&prefix)))
}

step!(device_ticked, |w, a| {
    let (name, want) = (a[0].clone(), if a[1] == "is" { "true" } else { "false" });
    w.eventually(&format!("the check box of {name:?} toggled {want}"), |t| {
        device_box(t, &name).filter(|n| n.toggled.as_deref() == Some(want)).map(|_| ())
    });
});

step!(untick_device, |w, a| {
    let name = a[0].clone();
    let id = w.eventually(&format!("the check box of {name:?}"), |t| device_box(t, &name).map(|n| n.id.clone()));
    w.driver().act(&Target::id(id), ActionKind::Click).expect("untick");
});

step!(dialog_says, |w, a| {
    let want = a[0].clone();
    w.eventually(&format!("a dialog that says {want:?}"), |t| dialog_text(t).filter(|x| x.contains(&want)).map(|_| ()));
});

step!(button_not_enabled, |w, a| {
    let label = a[0].clone();
    w.eventually(&format!("the button {label:?}, not enabled"), |t| {
        t.find("button", &label).filter(|n| n.disabled).map(|_| ())
    });
});

step!(still_at_epoch, |w, a| {
    let want: u64 = a[1].parse().expect("an epoch");
    let state = scene(w).dir(&a[0]).read_state().expect("the group state");
    assert_eq!(state.epoch(), want, "the epoch of the group of {}", a[0]);
});

step!(lists_removed, |w, a| {
    let heading = "Removed with the recovery code:";
    let short = scene(w).key(&a[0]).id().short();
    let (ok, stdout, stderr) = last_output(w);
    assert!(ok, "taco-node failed:\n{stdout}\n{stderr}");
    let (members, removed) = stdout.split_once(heading).unwrap_or_else(|| panic!("no {heading:?} in:\n{stdout}"));
    assert!(!members.contains(&short), "{} ({short}) is listed among the members:\n{stdout}", a[0]);
    assert!(removed.lines().any(|l| l.contains(&short)), "{} ({short}) is not listed as removed:\n{stdout}", a[0]);
});

step!(type_recovery_code, |w, a| {
    let code = scene(w).code.clone();
    w.eventually(&format!("the {} {:?}", a[0], a[1]), |t| t.find(&a[0], &a[1]).map(|_| ()));
    w.driver().act(&Target::find(&a[0], &a[1]), ActionKind::Click).expect("click the field");
    w.driver().text(&code).expect("type the code");
});

step!(command_output_contains, |w, a| {
    let (ok, stdout, stderr) = last_output(w);
    assert!(ok, "taco-node failed:\n{stdout}\n{stderr}");
    assert!(stdout.contains(&a[0]), "the output of taco-node lacks {:?}:\n{stdout}", a[0]);
});

step!(command_names_device, |w, a| {
    let short = scene(w).key(&a[0]).id().short();
    let (_, stdout, _) = scene(w).output.clone().expect("a taco-node run");
    assert!(
        stdout.contains(&a[0]) && stdout.contains(&short),
        "the output does not name {:?} ({short}):\n{stdout}",
        a[0]
    );
});

step!(refuses, |w, a| {
    let wait = w.settings.wait;
    call_until(w, wait, &a[0], &a[1], "refuses as not a member", refused_not_member);
});

step!(refuses_within, |w, a| {
    let wait = Duration::from_secs(a[0].parse().expect("seconds"));
    call_until(w, wait, &a[1], &a[2], "refuses as not a member", refused_not_member);
});

step!(answers, |w, a| {
    let wait = w.settings.wait;
    call_until(w, wait, &a[0], &a[1], "answers", |o| matches!(o, Ok(()) | Err(NetError::Remote(_))));
});

step!(leaves, |w, a| {
    let s = scene(w);
    let i = s.index(&a[0]);
    s.old_ids[i] = Some(s.key(&a[0]).id());
    let node = s.nodes[i].take();
    leave_group(s.dirs[i].path(), node).expect("the device leaves its group");
});

step!(joins_with_code, |w, a| {
    let s = scene(w);
    let identity = s.dir(&a[1]).load().expect("the identity of the device that shows the code");
    let host = PairHost::start(&identity, IpAddr::V4(Ipv4Addr::LOCALHOST), 0, 120).expect("the pairing port");
    // No machine hint: the host would only ask about it, and the machine of the test is every device.
    s.joined = Some(join_from(&s.dir(&a[0]), host.code(), &a[0], None, |_| None).map_err(|e| e.to_string()));
    s.host = Some(host);
});

step!(member_again, |w, a| {
    let s = scene(w);
    let i = s.index(&a[0]);
    match s.joined.as_ref().expect("a join was tried") {
        Ok(_) => {}
        Err(e) => panic!("{} did not join: {e}", a[0]),
    }
    let now = s.key(&a[0]).id();
    let before = s.old_ids[i].expect("the device left first");
    assert_ne!(now, before, "{} joined under its old key", a[0]);
    let introducer = s.names[0].clone();
    let dir = s.dir(&introducer).path().to_owned();
    let out =
        Command::new(taco_node()).args(["group", "list", "--group-dir"]).arg(&dir).output().expect("taco-node runs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "taco-node group list failed: {}", String::from_utf8_lossy(&out.stderr));
    assert!(
        stdout.lines().any(|l| l.contains(&a[0]) && l.contains(&now.short())),
        "{introducer} does not list {} under its new id {}:\n{stdout}",
        a[0],
        now.short()
    );
});

/// The step definitions of the group devices feature, added to the collection.
pub fn add(c: cucumber::step::Collection<TacoWorld>) -> cucumber::step::Collection<TacoWorld> {
    use regex::Regex;
    type Run = for<'a> fn(&'a mut TacoWorld, Context) -> LocalBoxFuture<'a, ()>;
    let re = |p: &str| Regex::new(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let n = r#""([^"]+)""#;
    let steps: Vec<(String, Run)> = vec![
        (format!(r"^three nodes of one group run on this machine: {n}, {n} and {n}$"), three_nodes),
        (format!(r"^the editor of {n} shows the Group panel$"), editor_shows_group_panel),
        (format!(r"^the dialog names {n} with its short id$"), dialog_names_device),
        (format!(r#"^"taco-node ([^"]+)" (?:runs|ran) on the group folder of {n}$"#), run_taco_node),
        (
            format!(
                r#"^"taco-node ([^"]+)" (?:runs|ran) on the group folder of {n} with the recovery code on standard input$"#
            ),
            run_taco_node_with_code,
        ),
        (r#"^I type the recovery code of the group into the (.+?) "([^"]+)"$"#.into(), type_recovery_code),
        (r#"^I type the recovery code of another group into the (.+?) "([^"]+)"$"#.into(), type_other_code),
        (
            format!(
                r#"^"taco-node ([^"]+)" (?:runs|ran) on the group folder of {n} with the recovery code of another group on standard input$"#
            ),
            run_taco_node_with_other_code,
        ),
        (r#"^the command fails and its error contains "([^"]+)"$"#.into(), command_fails_with),
        (format!(r"^{n} has added a device {n} that {n} knows of$"), has_added_device),
        (format!(r"^the device {n} (is|is not) ticked to leave$"), device_ticked),
        (format!(r"^I untick the device {n}$"), untick_device),
        (format!(r"^the dialog says {n}$"), dialog_says),
        (format!(r"^the button {n} is not enabled$"), button_not_enabled),
        (format!(r"^the group of {n} is still at epoch (\d+)$"), still_at_epoch),
        (
            format!(
                r#"^the output of the command lists {n} under "Removed with the recovery code:" and not among the members$"#
            ),
            lists_removed,
        ),
        (r#"^the command succeeds and its output contains "([^"]+)"$"#.into(), command_output_contains),
        (format!(r"^the output of the command names {n} with its short id$"), command_names_device),
        (format!(r"^{n} refuses {n} because it is not a member of the group$"), refuses),
        (format!(r"^within (\d+) seconds {n} refuses {n} because it is not a member of the group$"), refuses_within),
        (format!(r"^{n} answers {n}$"), answers),
        (format!(r"^{n} leaves the group$"), leaves),
        (format!(r"^{n} joins the group with a code that {n} shows$"), joins_with_code),
        (format!(r"^{n} is in the group again under a new key$"), member_again),
    ];
    let mut c = c;
    for (pattern, run) in steps {
        c = c.given(None, re(&pattern), run).when(None, re(&pattern), run).then(None, re(&pattern), run);
    }
    c
}
