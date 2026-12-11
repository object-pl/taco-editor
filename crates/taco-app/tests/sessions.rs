//! Two instances of the application on two devices, one session remote, the real coordinator and
//! real device keys: alpha criteria 2 (a session closed on one device opens on the other in the
//! same state, within 10 s) and 7 (a device cut off mid-session ends on a `fork/` branch, nothing
//! overwritten), and pairing a second device by its code.
//!
//! The remote is a bare repository behind `git http-backend`, served by the Python wrapper of the
//! `taco-session` tests. Needs `git` and `python3` (the tests skip without them unless
//! `TACO_REQUIRE_GIT` is set). The cut-off device reaches the remote through a TCP proxy this file
//! runs, so the network can be cut and restored.

use std::io::{BufRead, BufReader};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use taco_app::identity::GroupDir;
use taco_app::{App, Dialog, HostPaths, Msg, Phase, WorkspaceSpec, ids, new_app};
use taco_platform::headless::HeadlessPlatform;
use taco_ui::widgets::InputState;
use taco_ui::{Button, Id, Keystroke, Modifiers, Role, TextInput, Ui};

// ---- scaffolding: directories, git, the server and the proxy ----

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        // Two tests can read the same clock value on Windows; the counter keeps the names apart.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-sess-{tag}-{}-{n}-{k}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.0.join(path)).unwrap().replace("\r\n", "\n")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn have(program: &str) -> bool {
    Command::new(program).arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A bare repository behind `git http-backend`.
struct Remote {
    child: Child,
    bare: PathBuf,
    port: u16,
    _root: TempDir,
}

impl Drop for Remote {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Remote {
    fn start() -> Option<Remote> {
        let py = ["python3", "python"].into_iter().find(|p| have(p));
        if !have("git") || py.is_none() {
            assert!(std::env::var_os("TACO_REQUIRE_GIT").is_none(), "git or python3 missing");
            eprintln!("skipped: git or python3 not found");
            return None;
        }
        let root = TempDir::new("remote");
        let bare = root.0.join("repo.git");
        assert!(
            Command::new("git")
                .args(["init", "--bare", "-q", "--initial-branch=main"])
                .arg(&bare)
                .status()
                .unwrap()
                .success()
        );
        git(&bare, &["config", "http.receivepack", "true"]);
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../taco-session/tests/support/http_backend.py");
        let mut child = Command::new(py.unwrap())
            .arg(script)
            .arg(&root.0)
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the http-backend wrapper");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let port = line.trim().parse().expect("the wrapper prints its port");
        Some(Remote { child, bare, port, _root: root })
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/repo.git", self.port)
    }

    fn group_refs(&self, group: &str) -> String {
        git(&self.bare, &["for-each-ref", "--format=%(refname)", &format!("refs/taco/{group}")])
    }
}

/// A TCP proxy in front of the remote: the network between one device and the remote.
struct Proxy {
    port: u16,
    up: Arc<AtomicBool>,
    conns: Arc<Mutex<Vec<TcpStream>>>,
}

impl Proxy {
    fn start(upstream: u16) -> Proxy {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let up = Arc::new(AtomicBool::new(true));
        let conns: Arc<Mutex<Vec<TcpStream>>> = Arc::default();
        let (flag, list) = (up.clone(), conns.clone());
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else { continue };
                if !flag.load(Ordering::Relaxed) {
                    let _ = client.shutdown(Shutdown::Both);
                    continue;
                }
                let Ok(server) = TcpStream::connect(("127.0.0.1", upstream)) else { continue };
                list.lock().unwrap().push(client.try_clone().unwrap());
                list.lock().unwrap().push(server.try_clone().unwrap());
                let (mut c1, mut s1) = (client.try_clone().unwrap(), server.try_clone().unwrap());
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut c1, &mut s1);
                    let _ = s1.shutdown(Shutdown::Both);
                });
                let (mut c2, mut s2) = (client, server);
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut s2, &mut c2);
                    let _ = c2.shutdown(Shutdown::Both);
                });
            }
        });
        Proxy { port, up, conns }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/repo.git", self.port)
    }

    /// The device loses the network: open connections drop and new ones are refused.
    fn cut(&self) {
        self.up.store(false, Ordering::Relaxed);
        for c in self.conns.lock().unwrap().drain(..) {
            let _ = c.shutdown(Shutdown::Both);
        }
    }

    fn restore(&self) {
        self.up.store(true, Ordering::Relaxed);
    }
}

const LIB: usize = 120;

fn lib_text() -> String {
    (1..=LIB).map(|i| format!("pub fn f{i}() -> u32 {{ {i} }}\n")).collect()
}

/// A project in the remote's `main` and two checkouts of it, one per device.
struct Project {
    a: TempDir,
    b: TempDir,
    _seed: TempDir,
}

fn project(remote: &Remote) -> Project {
    let seed = TempDir::new("seed");
    git(&seed.0, &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(seed.0.join("src")).unwrap();
    std::fs::write(seed.0.join("README.md"), "# Demo\n\nA small project.\n").unwrap();
    std::fs::write(seed.0.join("src/main.rs"), "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
    std::fs::write(seed.0.join("src/lib.rs"), lib_text()).unwrap();
    git(&seed.0, &["add", "."]);
    git(&seed.0, &["commit", "-q", "-m", "seed"]);
    git(&seed.0, &["push", "-q", &remote.url(), "main"]);
    let (a, b) = (TempDir::new("dev-a"), TempDir::new("dev-b"));
    for d in [&a, &b] {
        // git clones into an empty folder; removing it first races with Windows, which may
        // still be deleting it when git creates it again.
        git(&seed.0, &["clone", "-q", &remote.url(), d.0.to_str().unwrap()]);
    }
    Project { a, b, _seed: seed }
}

/// The relay setting of every test device: none. "Pair a device" advertises the machine's own
/// address, and with a relay it would also start an endpoint on the public relay; the tests stay on
/// this machine and pair over the local network path.
const NO_RELAY: &str = "[network]\nrelay = \"none\"\n";

/// One device: a configuration folder with the machine settings and an identity folder.
struct Device {
    config: TempDir,
}

impl Device {
    fn new(tag: &str, remote_url: &str) -> Device {
        let config = TempDir::new(tag);
        std::fs::write(
            config.0.join("machine.toml"),
            format!("auto_save = false\n{NO_RELAY}[lsp]\nrust = \"off\"\n[session]\nremote = \"{remote_url}\"\n"),
        )
        .unwrap();
        Device { config }
    }

    fn identity(&self) -> GroupDir {
        GroupDir::new(self.config.0.join("identity"))
    }

    fn host(&self) -> HostPaths {
        HostPaths {
            group: None,
            machine: Some(self.config.0.join("machine.toml")),
            identity: Some(self.config.0.join("identity")),
        }
    }
}

/// Two devices of one group, enrolled by hand.
fn group(a: &Device, b: &Device) {
    a.identity().create_group("device-a").unwrap();
    let b_key = b.identity().ensure_device().unwrap();
    a.identity().enroll(b_key.id(), "device-b").unwrap();
    std::fs::copy(a.identity().path().join("group.state"), b.identity().path().join("group.state")).unwrap();
}

// ---- the application, driven ----

struct Harness {
    ui: Ui,
    app: App,
    now: f64,
    platform: HeadlessPlatform,
}

impl Harness {
    fn open(folder: &Path, host: HostPaths) -> Harness {
        let (mut ui, app) = new_app(false, vec![WorkspaceSpec::local(folder).unwrap()], host);
        ui.set_viewport(1280.0, 800.0, 1.0);
        let mut h = Harness { ui, app, now: 0.0, platform: HeadlessPlatform::default() };
        h.frames(3);
        h
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.now += 0.05;
            self.ui.set_time(self.now);
            self.app.service(&mut self.ui.cx, &mut self.platform);
            let app = &mut self.app;
            self.ui.frame(self.now, &mut |cx| app.view(cx));
        }
    }

    /// Runs frames in real time until `done` holds: the session thread works in real time.
    fn wait(&mut self, what: &str, secs: u64, done: impl Fn(&Harness) -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if done(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
            self.frames(1);
        }
        panic!("timed out waiting for {what}; status: {}\n{}", self.status(), self.ui.accessibility().dump());
    }

    fn status(&self) -> String {
        self.ui
            .accessibility()
            .find(Role::Status, "Status")
            .and_then(|n| n.value().map(str::to_owned))
            .unwrap_or_default()
    }

    fn phase(&self) -> Option<Phase> {
        self.app.session().map(|s| s.phase.clone())
    }

    fn command(&mut self, id: &str) {
        self.app.run_command(&mut self.ui.cx, id);
        self.frames(3);
    }

    fn open_file(&mut self, path: &str) {
        self.app.handle(&mut self.ui.cx, Msg::Open(path.to_owned()));
        self.frames(3);
    }

    fn type_text(&mut self, s: &str) {
        self.ui.text_input(&TextInput::Insert(s.into()));
        self.frames(3);
    }

    fn key(&mut self, keys: &str) {
        self.ui.key_down(&Keystroke::parse(keys).unwrap(), None);
        self.frames(3);
    }

    fn click(&mut self, id: Id) {
        let r = self.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}\n{}", self.ui.accessibility().dump()));
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        self.ui.pointer_down(x, y, Button::Primary, Modifiers::NONE, false);
        self.ui.pointer_up(x, y, Button::Primary, Modifiers::NONE, false);
        self.frames(3);
    }

    fn text_of(&self, path: &str) -> String {
        let b = self.app.live().and_then(|l| l.buffer(path)).unwrap_or_else(|| panic!("{path} is not open"));
        self.ui.cx.read(&b.editor, |e| e.doc.text())
    }

    fn caret_of(&self, path: &str) -> (usize, usize) {
        let b = self.app.live().and_then(|l| l.buffer(path)).unwrap();
        self.ui.cx.read(&b.editor, |e| {
            let c = e.doc.selections().primary().head;
            let line = e.doc.rope().char_to_line(c);
            (line, c - e.doc.rope().line_to_char(line))
        })
    }

    fn scroll_to_line(&mut self, path: &str, line: f64) {
        let b = self.app.live().and_then(|l| l.buffer(path)).unwrap();
        let editor = b.editor;
        self.ui.cx.update(&editor, |e, _| {
            let lh = e.view.metrics.line_height as f64;
            e.view.scroll_to(e.doc.rope(), line * lh, 0.0);
        });
        self.frames(3);
    }

    fn scroll_of(&self, path: &str) -> f64 {
        let b = self.app.live().and_then(|l| l.buffer(path)).unwrap();
        self.ui.cx.read(&b.editor, |e| e.view.scroll_top() / e.view.metrics.line_height as f64)
    }

    fn tab_ids(&self) -> Vec<String> {
        self.app.live().map(|l| l.panes[0].files.clone()).unwrap_or_default()
    }

    fn unpushed(&self) -> bool {
        self.app.session().and_then(|s| s.status.as_ref()).is_none_or(|s| s.unpushed)
    }
}

/// Opens the device on a checkout and waits until its session is open.
fn start(folder: &Path, device: &Device) -> Harness {
    let mut h = Harness::open(folder, device.host());
    h.wait("the session to open", 20, |h| h.phase() == Some(Phase::Open));
    h
}

// ---- criterion 2: a session closed on one device opens on the other in the same state ----

#[test]
fn a_session_closed_on_one_device_opens_on_the_other_in_the_same_state_within_ten_seconds() {
    let Some(remote) = Remote::start() else { return };
    let project = project(&remote);
    let (dev_a, dev_b) = (Device::new("cfg-a", &remote.url()), Device::new("cfg-b", &remote.url()));
    group(&dev_a, &dev_b);

    // Device A: three tabs, an unsaved edit, a saved edit, a caret and a scrolled file.
    let mut a = start(&project.a.0, &dev_a);
    a.open_file("src/main.rs");
    a.type_text("// written on device A, never saved\n");
    a.open_file("README.md");
    a.type_text("Notes from A. ");
    a.key("ctrl-s");
    a.open_file("src/lib.rs");
    a.scroll_to_line("src/lib.rs", 40.0);
    a.open_file("src/main.rs");
    let a_main = a.text_of("src/main.rs");
    let a_caret = a.caret_of("src/main.rs");
    let a_scroll = a.scroll_of("src/lib.rs");
    assert!(a_scroll >= 39.0, "the scroll took effect: {a_scroll}");
    assert_eq!(project.a.read("src/main.rs"), "fn main() {\n    println!(\"hello\");\n}\n", "main.rs is unsaved");
    assert!(project.a.read("README.md").starts_with("Notes from A. "), "README.md is saved");

    // The snapshot after 1.5 s without typing reaches the remote with nobody asking for it.
    a.wait("the idle snapshot to reach the remote", 15, |h| {
        h.app.session().is_some_and(|s| s.last_pushed.is_some()) && !h.unpushed()
    });
    assert_eq!(a.app.session().unwrap().status.as_ref().unwrap().state, taco_session::LeaseState::Held);
    assert!(a.status().contains("Session: held"), "{}", a.status());

    // "Release session" from the palette; the status bar says so.
    a.command("session.release");
    a.wait("the lease to be released", 15, |h| h.phase() == Some(Phase::Released));
    assert!(a.status().contains("Session: released"), "{}", a.status());
    let released = Instant::now();

    // Device B opens the same project and finds the state without being told anything.
    let mut b = Harness::open(&project.b.0, dev_b.host());
    b.wait("the session to open on B", 20, |h| {
        h.phase() == Some(Phase::Open) && h.app.session().is_some_and(|s| s.restored.is_some())
    });
    let handover = released.elapsed();
    let opened_after = b.app.session().unwrap().opened_after.unwrap();
    eprintln!("handover A released -> B restored: {handover:?} (B's open itself: {opened_after:?})");
    assert!(handover < Duration::from_secs(10), "handover took {handover:?}");

    let summary = b.app.session().unwrap().restored.clone().unwrap();
    assert_eq!(summary.unsaved_buffers, 1, "{summary:?}");
    assert_eq!(summary.tabs, 3, "{summary:?}");
    assert!(summary.conflicts.is_empty());
    // Files: the saved one is on disk, the unsaved one is a modified buffer, not a file.
    assert!(project.b.read("README.md").starts_with("Notes from A. "));
    assert_eq!(project.b.read("src/main.rs"), "fn main() {\n    println!(\"hello\");\n}\n");
    assert_eq!(b.text_of("src/main.rs"), a_main);
    assert!(b.app.dirty_count(&b.ui.cx) >= 1, "the restored buffer is a modified one");
    // Tabs in A's order, the same active tab, the same caret and scroll.
    assert_eq!(b.tab_ids(), a.tab_ids());
    assert_eq!(b.app.active_buffer_id(&b.ui.cx).as_deref(), Some("src/main.rs"));
    assert_eq!(b.caret_of("src/main.rs"), a_caret);
    assert!((b.scroll_of("src/lib.rs") - a_scroll).abs() < 1.0, "{} vs {a_scroll}", b.scroll_of("src/lib.rs"));
    assert!(b.status().contains("Session: held"), "{}", b.status());

    // B can work on it: an edit and a save are snapshots, and A, released, is read-only.
    b.type_text("// and more on B\n");
    b.wait("B's edit to be pushed", 15, |h| !h.unpushed());
    let a_edit_refused = {
        a.open_file("src/main.rs");
        let before = a.text_of("src/main.rs");
        a.type_text("x");
        a.text_of("src/main.rs") == before
    };
    assert!(a_edit_refused, "a released device takes no input");
    let refs = remote.group_refs(&dev_a.identity().load().unwrap().state().read().unwrap().group().to_hex());
    assert!(refs.contains("/lease") && refs.contains("/session") && refs.contains("/wip/main"), "{refs}");
}

// ---- criterion 7: a device cut off mid-session ends on a fork branch, nothing overwritten ----

#[test]
fn a_device_cut_off_mid_session_ends_on_a_fork_branch_and_nothing_is_overwritten() {
    let Some(remote) = Remote::start() else { return };
    let project = project(&remote);
    let proxy = Proxy::start(remote.port);
    let (dev_a, dev_b) = (Device::new("cfg-a", &proxy.url()), Device::new("cfg-b", &remote.url()));
    group(&dev_a, &dev_b);
    let group_id = dev_a.identity().load().unwrap().state().read().unwrap().group().to_hex();

    // A works and its work reaches the remote.
    let mut a = start(&project.a.0, &dev_a);
    a.open_file("src/main.rs");
    a.type_text("// A: before the network went away\n");
    a.wait("A's first snapshot", 15, |h| h.app.session().is_some_and(|s| s.last_pushed.is_some()) && !h.unpushed());

    // The network of A goes away; A keeps typing, and the snapshot waits in its queue.
    proxy.cut();
    a.type_text("// A: typed offline, only on A\n");
    let a_offline = a.text_of("src/main.rs");
    a.wait("A to notice it is offline", 30, |h| {
        h.app.session().and_then(|s| s.status.as_ref()).is_some_and(|s| !s.online) && h.status().contains("offline")
    });

    // B opens the project: the session is held, so B gets the choice and takes it.
    let mut b = Harness::open(&project.b.0, dev_b.host());
    b.wait("B to learn that the session is held", 20, |h| matches!(h.phase(), Some(Phase::Busy(_))));
    assert!(matches!(b.app.dialog, Some(Dialog::Choice)), "the wait-or-take choice is on screen");
    let t = b.ui.accessibility();
    for label in ["Wait", "Take session", "Open fork"] {
        t.expect(Role::Button, label);
    }
    b.click(Id::new("session-take"));
    b.wait("B to take the session", 20, |h| h.phase() == Some(Phase::Open));
    assert!(b.text_of("src/main.rs").contains("A: before the network went away"), "B has A's last pushed state");
    assert!(!b.text_of("src/main.rs").contains("typed offline"), "the offline text never reached the remote");
    b.type_text("// B: written after taking the session\n");
    let b_text = b.text_of("src/main.rs");
    let wip_ref = format!("refs/taco/{group_id}/wip/main");
    b.wait("B's snapshot on the remote", 20, |_| {
        git(&remote.bare, &["show", &format!("{wip_ref}:src/main.rs")]).contains("B: written after")
    });
    let wip_before = git(&remote.bare, &["rev-parse", &format!("refs/taco/{group_id}/wip/main")]);

    // The network of A comes back. A's queued push meets a changed lease: A is cut, its work is
    // saved on a fork branch, and it carries on there.
    proxy.restore();
    a.wait("A to be cut and forked", 60, |h| {
        h.app.session().and_then(|s| s.status.as_ref()).is_some_and(|s| s.state == taco_session::LeaseState::Forked)
    });
    let fork = a.app.session().unwrap().fork.clone().expect("the fork branch is named");
    assert!(fork.starts_with("fork/"), "{fork}");
    assert!(a.status().contains("Session: on fork/"), "{}", a.status());
    assert!(matches!(a.app.dialog, Some(Dialog::Notice(_))), "A is told it was cut off");

    // A's work is on the fork branch, and B's is where it was.
    let on_fork = git(&remote.bare, &["show", &format!("{fork}:src/main.rs")]);
    assert!(on_fork.contains("A: typed offline, only on A"), "{on_fork}");
    assert!(on_fork.contains("A: before the network went away"), "{on_fork}");
    assert_eq!(git(&remote.bare, &["rev-parse", &format!("refs/taco/{group_id}/wip/main")]), wip_before);
    let on_wip = git(&remote.bare, &["show", &format!("refs/taco/{group_id}/wip/main:src/main.rs")]);
    assert_eq!(on_wip.replace("\r\n", "\n") + "\n", b_text.replace("\r\n", "\n"));
    // A's own file on A is what A typed: the cut did not touch the buffer.
    assert_eq!(a.text_of("src/main.rs"), a_offline);
    // A keeps working on the fork: a further edit lands on the branch, not on B's chain.
    a.type_text("// A: after the fork\n");
    a.wait("the edit to reach the fork branch", 30, |_| {
        git(&remote.bare, &["show", &format!("{fork}:src/main.rs")]).contains("A: after the fork")
    });
    assert!(!a.unpushed(), "a fork has nothing else to push");
    let on_fork = git(&remote.bare, &["show", &format!("{fork}:src/main.rs")]);
    assert!(on_fork.contains("A: after the fork"), "{on_fork}");
    assert_eq!(git(&remote.bare, &["rev-parse", &format!("refs/taco/{group_id}/wip/main")]), wip_before);
}

// ---- pairing ----

/// The code of the pair dialog, once the host has started (it starts on a thread of its own).
fn dialog_code(h: &mut Harness) -> String {
    h.wait("the pairing code", 10, |h| h.ui.accessibility().find(Role::Group, "Pairing code").is_some());
    h.ui.accessibility().expect(Role::Group, "Pairing code").value().expect("the code is the group's value").to_owned()
}

#[test]
fn a_second_device_pairs_by_its_code_and_both_can_open_the_session() {
    let Some(remote) = Remote::start() else { return };
    let project = project(&remote);
    let (dev_a, dev_b) = (Device::new("cfg-a", &remote.url()), Device::new("cfg-b", &remote.url()));

    // Device A has no group yet: "Pair a device" makes one and shows the code.
    let mut a = Harness::open(&project.a.0, dev_a.host());
    assert!(a.app.session().is_none(), "no group, no session");
    a.command("device.pair");
    assert!(matches!(a.app.dialog, Some(Dialog::Pair(_))));
    let code = dialog_code(&mut a);
    assert!(code.starts_with("taco-pair:1:"), "{code}");
    // The QR code is drawn as an image next to it.
    a.ui.accessibility().expect(Role::Image, "Pairing QR code");
    a.wait("A's session to open once it has a group", 20, |h| h.phase() == Some(Phase::Open));
    a.open_file("src/main.rs");
    a.type_text("// from A before pairing\n");
    a.wait("A's snapshot", 15, |h| !h.unpushed());

    // Device B is not in a group: it joins by typing the code into the dialog.
    let mut b = Harness::open(&project.b.0, dev_b.host());
    assert!(b.app.session().is_none());
    b.command("device.join");
    let Some(Dialog::Join(j)) = &b.app.dialog else { panic!("the join dialog is not open") };
    let input = j.input;
    b.ui.cx.update(&input, |i, _| *i = InputState::new(&code));
    b.frames(2);
    b.click(Id::new("join-submit"));
    b.wait("B to join the group", 20, |h| h.app.dialog.is_none());
    // The introducer sees the new device in its dialog and in the signed list on disk.
    a.wait("A to see the device join", 10, |h| matches!(&h.app.dialog, Some(Dialog::Pair(p)) if p.joined.is_some()));
    assert_eq!(dev_a.identity().load().unwrap().members().len(), 2);
    assert_eq!(dev_b.identity().load().unwrap().members().len(), 2);

    // B, now in the group, finds the session held by A and waits for it.
    b.wait("B to find the session held", 20, |h| matches!(h.phase(), Some(Phase::Busy(_))));
    b.click(Id::new("session-wait"));
    a.click(Id::new("session-close"));
    a.command("session.release");
    a.wait("A's release", 15, |h| h.phase() == Some(Phase::Released));
    b.wait("B's session", 30, |h| {
        h.phase() == Some(Phase::Open) && h.app.session().is_some_and(|s| s.restored.is_some())
    });
    assert_eq!(b.text_of("src/main.rs").lines().next(), Some("// from A before pairing"));
    let _ = ids::tabs();
}

// ---- scanning the pairing code, copying it, leaving the group ----

/// A device whose configuration has no session remote: pairing and leaving need none.
fn plain_device(tag: &str) -> Device {
    let config = TempDir::new(tag);
    std::fs::write(config.0.join("machine.toml"), format!("auto_save = false\n{NO_RELAY}[lsp]\nrust = \"off\"\n"))
        .unwrap();
    Device { config }
}

fn open_plain(device: &Device) -> (Harness, TempDir) {
    let folder = TempDir::new("plain-project");
    std::fs::write(folder.0.join("README.md"), "# Demo\n").unwrap();
    (Harness::open(&folder.0, device.host()), folder)
}

/// A device that has a group and shows a pairing code on loopback, for the scanning device to join.
fn introducer(tag: &str) -> (Device, taco_app::pair::PairHost) {
    let device = plain_device(tag);
    device.identity().create_group("intro").unwrap();
    let identity = device.identity().load().unwrap();
    let host = taco_app::pair::PairHost::start(&identity, std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 0, 300)
        .unwrap();
    (device, host)
}

fn join_error(h: &Harness) -> Option<String> {
    match &h.app.dialog {
        Some(Dialog::Join(j)) => j.error.clone(),
        _ => None,
    }
}

#[test]
fn the_join_dialog_offers_the_scanner_only_where_the_platform_has_one() {
    let device = plain_device("scan-offer");
    let (mut without, _f1) = open_plain(&device);
    without.command("device.join");
    assert!(without.ui.rect_of(Id::new("join-submit")).is_some());
    assert!(without.ui.rect_of(Id::new("join-scan")).is_none(), "no camera view on this platform");

    let (mut with, _f2) = open_plain(&device);
    with.platform = HeadlessPlatform::default().with_qr_scanner();
    with.command("device.join");
    with.ui.accessibility().expect(Role::Button, "Scan QR code");
    assert!(with.ui.rect_of(Id::new("join-submit")).is_some(), "the typed path stays");
}

#[test]
fn a_scanned_pairing_code_joins_like_a_typed_one() {
    let (intro, host) = introducer("scan-intro");
    let device = plain_device("scan-joiner");
    let (mut b, _folder) = open_plain(&device);
    b.platform = HeadlessPlatform::default().with_qr_scanner();
    let scans = b.platform.qr_scans.clone();
    b.command("device.join");
    b.click(Id::new("join-scan"));
    assert_eq!(scans.opened.get(), 1, "the camera screen was opened once");
    assert!(scans.is_open());
    // A second press while the screen is open does not open another.
    b.click(Id::new("join-scan"));
    assert_eq!(scans.opened.get(), 1);
    assert!(scans.answer(taco_platform::QrScan::Code(host.code().to_owned())));
    b.wait("the scanned code to join the group", 20, |h| h.app.dialog.is_none());
    assert_eq!(device.identity().load().unwrap().members().len(), 2);
    assert_eq!(intro.identity().load().unwrap().members().len(), 2);
    assert!(b.status().contains("Joined the group"), "{}", b.status());
}

#[test]
fn the_scanner_ends_with_one_clear_line_for_each_thing_that_goes_wrong() {
    use taco_platform::QrScan;
    let device = plain_device("scan-errors");
    let (mut b, _folder) = open_plain(&device);
    b.platform = HeadlessPlatform::default().with_qr_scanner();
    let scans = b.platform.qr_scans.clone();
    b.command("device.join");

    let cases = [
        (QrScan::PermissionDenied, "Camera access is denied"),
        (QrScan::NoCamera, "This device has no camera"),
        (QrScan::Failed("camera in use".into()), "The camera did not work: camera in use"),
    ];
    for (answer, line) in cases {
        b.click(Id::new("join-scan"));
        assert!(scans.answer(answer));
        b.frames(3);
        let error = join_error(&b).expect("a line is shown");
        assert!(error.contains(line), "{error}");
        assert!(error.to_lowercase().contains("type the code"), "{error}");
        assert!(matches!(b.app.dialog, Some(Dialog::Join(_))), "the dialog stays for the typed path");
    }

    // Going back from the camera is not an error, and clears an earlier line.
    b.click(Id::new("join-scan"));
    assert!(scans.answer(QrScan::Cancelled));
    b.frames(3);
    assert_eq!(join_error(&b), None);

    // A code that is not a pairing code: the join says so, and nothing is created.
    b.click(Id::new("join-scan"));
    assert!(scans.answer(QrScan::Code("taco-pair:1:not-a-code".into())));
    b.wait("the join to refuse the code", 10, |h| join_error(h).is_some());
    assert!(!device.identity().has_group());
    assert!(matches!(b.app.dialog, Some(Dialog::Join(_))));
}

#[test]
fn the_pairing_dialog_copies_the_code_next_to_the_qr_code() {
    let device = plain_device("copy-code");
    let (mut a, _folder) = open_plain(&device);
    a.command("device.pair");
    let code = dialog_code(&mut a);
    a.ui.accessibility().expect(Role::Image, "Pairing QR code");
    a.ui.accessibility().expect(Role::Button, "Copy code");
    a.click(Id::new("pair-copy"));
    assert_eq!(a.ui.cx.clipboard(), code);
    a.ui.accessibility().expect(Role::Button, "Copied");
    // The test device has no relay: the code names the local network only, and nothing was started
    // on a relay.
    let hints = taco_identity::PairingOffer::decode(&code).unwrap().hints;
    assert!(hints.iter().all(|h| h.starts_with("lan=")), "{hints:?}");
}

/// A start of the pairing host that waits until the test lets it go, then starts the host with
/// `start`. It says on `started` how many relay endpoints ran once the host was up.
fn held_starter(
    start: impl Fn(&taco_app::identity::Identity, &taco_app::pair::HostOptions) -> std::io::Result<taco_app::pair::PairHost>
    + Send
    + Sync
    + 'static,
) -> (taco_app::PairStarter, std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<usize>) {
    let (release, held) = std::sync::mpsc::channel::<()>();
    let (started_tx, started) = std::sync::mpsc::channel();
    let held = Mutex::new(held);
    let starter: taco_app::PairStarter = Arc::new(move |identity, options| {
        let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(30));
        let host = start(identity, options);
        let _ = started_tx.send(taco_pair::net::live_endpoints());
        host
    });
    (starter, release, started)
}

#[test]
fn the_pair_dialog_opens_at_once_and_shows_the_code_when_the_host_is_ready() {
    let device = plain_device("preparing");
    let (mut a, _folder) = open_plain(&device);
    let (starter, release, _started) = held_starter(taco_app::pair::PairHost::start_with);
    a.app.set_pair_starter(starter);
    a.command("device.pair");
    // The dialog is there while the host still starts: it says so, to a screen reader as well.
    assert!(matches!(&a.app.dialog, Some(Dialog::Pair(p)) if matches!(p.host, taco_app::PairState::Preparing(_))));
    let tree = a.ui.accessibility();
    tree.expect(Role::Status, taco_app::PREPARING);
    assert!(tree.find(Role::Group, "Pairing code").is_none());
    assert!(tree.find(Role::Image, "Pairing QR code").is_none());
    tree.expect(Role::Button, "Close");
    a.frames(5);
    a.ui.accessibility().expect(Role::Status, taco_app::PREPARING);

    release.send(()).unwrap();
    let code = dialog_code(&mut a);
    assert!(code.starts_with("taco-pair:1:"));
    let tree = a.ui.accessibility();
    tree.expect(Role::Image, "Pairing QR code");
    tree.expect(Role::Button, "Copy code");
    assert!(tree.find(Role::Status, taco_app::PREPARING).is_none());
}

#[test]
fn closing_the_pair_dialog_while_it_prepares_closes_the_relay_endpoint() {
    // A relay in this process; the host the dialog starts is attached to it.
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let (_map, relay_url, _server) = rt.block_on(iroh::test_utils::run_relay_server()).unwrap();
    let url = relay_url.to_string();
    let (starter, release, started) = held_starter(move |identity, options| {
        let net = taco_app::pair::NetPaths {
            relay: Some(url.clone()),
            relay_only: true,
            endpoint: Some(|b| b.ca_tls_config(iroh::tls::CaTlsConfig::insecure_skip_verify())),
            idle_timeout: None,
        };
        let options = taco_app::pair::HostOptions { net: Some(net), ..options.clone() };
        taco_app::pair::PairHost::start_with(identity, &options)
    });
    let device = plain_device("preparing-closed");
    let (mut a, _folder) = open_plain(&device);
    a.app.set_pair_starter(starter);
    a.command("device.pair");
    a.ui.accessibility().expect(Role::Status, taco_app::PREPARING);
    a.click(Id::new("session-close"));
    assert!(a.app.dialog.is_none());

    // The start finishes after the dialog is gone: its endpoint ran, and goes away with the host.
    release.send(()).unwrap();
    let running = started.recv_timeout(Duration::from_secs(20)).expect("the host started");
    assert!(running >= 1, "the relay endpoint was up");
    let end = Instant::now() + Duration::from_secs(10);
    while taco_pair::net::live_endpoints() > 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(taco_pair::net::live_endpoints(), 0, "the endpoint of the closed dialog was closed");
    drop(rt);
}

/// A group connector over a real identity folder, as the node's connectors are: leaving removes the
/// membership files.
struct FolderGroup {
    dir: GroupDir,
    devices: usize,
}

impl taco_node::group::GroupConnector for FolderGroup {
    fn view(&self) -> taco_node::group::GroupView {
        if !self.dir.has_group() {
            return taco_node::group::GroupView::default();
        }
        let mut devices = Vec::new();
        for i in 0..self.devices {
            let mut d = taco_node::group::DeviceView::named(&format!("dev-{i}"));
            d.id = format!("{i:08x}");
            d.this = i == 0;
            d.online = true;
            devices.push(d);
        }
        taco_node::group::GroupView { group: "feedbeef".into(), devices, notes: Vec::new() }
    }

    fn leave(&self) -> Result<(), String> {
        self.dir.leave().map_err(|e| e.to_string())
    }
}

fn open_with_group(device: &Device, devices: usize) -> (Harness, TempDir) {
    let (mut h, folder) = open_plain(device);
    h.app.set_group_connector(Arc::new(FolderGroup { dir: device.identity(), devices }));
    h.key("ctrl-alt-g");
    h.wait("the group panel to read the group", 5, |h| h.ui.rect_of(Id::new("group-leave")).is_some());
    (h, folder)
}

#[test]
fn leaving_the_group_asks_first_then_forgets_the_group_and_offers_create_and_join_again() {
    let device = plain_device("leave-group");
    device.identity().create_group("this-one").unwrap();
    let id = device.identity().load().unwrap().device_id();
    let (mut h, _folder) = open_with_group(&device, 3);

    // The button opens a confirmation that names what stays; cancelling changes nothing.
    h.click(Id::new("group-leave"));
    let Some(Dialog::Leave(l)) = &h.app.dialog else { panic!("no leave dialog") };
    assert_eq!(l.others, 2);
    h.ui.accessibility().expect(Role::Button, "Leave this group");
    h.click(Id::new("session-close"));
    assert!(h.app.dialog.is_none());
    assert!(device.identity().has_group(), "cancelling leaves the group alone");

    // Confirming removes the membership, closes the dialog and the panel offers Pair and Join.
    h.command("group.leave");
    h.click(Id::new("leave-confirm"));
    h.wait("the device to leave", 10, |h| h.app.dialog.is_none());
    assert!(!device.identity().has_group());
    assert!(device.identity().has_device(), "the device key stays");
    assert!(h.status().contains("Left the group"), "{}", h.status());
    h.wait("the panel to offer a group again", 5, |h| h.ui.rect_of(Id::new("group").with("device.pair")).is_some());
    h.ui.accessibility().expect(Role::Button, "Join a group");

    // Leaving again says there is nothing to leave; the same device creates a new group.
    h.command("group.leave");
    assert!(h.app.dialog.is_none());
    assert!(h.status().contains("not in a group"), "{}", h.status());
    h.command("device.pair");
    assert!(matches!(h.app.dialog, Some(Dialog::Pair(_))));
    assert_eq!(device.identity().load().unwrap().device_id(), id, "the same device, a new group");
}

#[test]
fn a_device_that_is_alone_in_its_group_is_told_that_leaving_deletes_it() {
    let device = plain_device("leave-alone");
    device.identity().create_group("only").unwrap();
    let (mut h, _folder) = open_with_group(&device, 1);
    h.command("group.leave");
    let Some(Dialog::Leave(l)) = &h.app.dialog else { panic!("no leave dialog") };
    assert_eq!(l.others, 0, "nobody else holds the group");
}

#[test]
fn a_failed_leave_keeps_the_dialog_with_the_reason_and_the_group() {
    struct Refusing;
    impl taco_node::group::GroupConnector for Refusing {
        fn view(&self) -> taco_node::group::GroupView {
            let mut d = taco_node::group::DeviceView::named("me");
            d.this = true;
            d.id = "0a0b0c0d".into();
            taco_node::group::GroupView { group: "feedbeef".into(), devices: vec![d], notes: Vec::new() }
        }
        fn leave(&self) -> Result<(), String> {
            Err("group.state was not removed".into())
        }
    }
    let device = plain_device("leave-fails");
    let (mut h, _folder) = open_plain(&device);
    h.app.set_group_connector(Arc::new(Refusing));
    h.key("ctrl-alt-g");
    h.wait("the panel", 5, |h| h.ui.rect_of(Id::new("group-leave")).is_some());
    h.click(Id::new("group-leave"));
    h.click(Id::new("leave-confirm"));
    h.wait("the failure", 10, |h| matches!(&h.app.dialog, Some(Dialog::Leave(l)) if l.error.is_some()));
    let Some(Dialog::Leave(l)) = &h.app.dialog else { unreachable!() };
    assert_eq!(l.error.as_deref(), Some("Leaving failed: group.state was not removed"));
    assert!(l.pending.is_none(), "the person can try again or cancel");
    h.ui.accessibility().expect(Role::Button, "Cancel");
}

/// A connector that keeps the name it was given, as the node does through its signed record.
struct Renaming {
    name: Arc<Mutex<String>>,
    refuse: bool,
}

impl taco_node::group::GroupConnector for Renaming {
    fn view(&self) -> taco_node::group::GroupView {
        let mut me = taco_node::group::DeviceView::named(&self.name.lock().unwrap());
        me.this = true;
        me.id = "2e26c48b".into();
        me.online = true;
        let mut other = taco_node::group::DeviceView::named("fake-desk");
        other.id = "42669a2f".into();
        taco_node::group::GroupView { group: "feedbeef".into(), devices: vec![me, other], notes: Vec::new() }
    }

    fn rename(&self, name: &str) -> Result<(), String> {
        if self.refuse {
            return Err("machine.toml is read-only".into());
        }
        *self.name.lock().unwrap() = name.to_owned();
        Ok(())
    }
}

fn open_renaming(tag: &str, refuse: bool) -> (Harness, TempDir, Arc<Mutex<String>>) {
    let name = Arc::new(Mutex::new("tablet".to_owned()));
    let device = plain_device(tag);
    let (mut h, folder) = open_plain(&device);
    h.app.set_group_connector(Arc::new(Renaming { name: name.clone(), refuse }));
    h.key("ctrl-alt-g");
    h.wait("the group panel to read the group", 5, |h| h.ui.rect_of(Id::new("group-rename")).is_some());
    (h, folder, name)
}

#[test]
fn the_group_panel_shows_name_and_short_id_and_renames_this_device() {
    let (mut h, _folder, name) = open_renaming("rename-device", false);
    // Two devices with the generic name would look alike; the id tells them apart.
    h.ui.accessibility().expect(Role::TreeItem, "tablet (this device), id 2e26c48b, online");
    h.ui.accessibility().expect(Role::TreeItem, "fake-desk, id 42669a2f, offline, not seen yet");

    h.click(Id::new("group-rename"));
    let Some(Dialog::Rename(r)) = &h.app.dialog else { panic!("no rename dialog") };
    let input = r.input;
    assert_eq!(h.ui.cx.read(&input, |i| i.text.clone()), "tablet", "the field starts with the current name");
    h.ui.cx.update(&input, |i, _| *i = InputState::new("  Fake Tab S9 "));
    h.frames(2);
    h.click(Id::new("rename-submit"));
    h.wait("the rename to finish", 10, |h| h.app.dialog.is_none());
    assert_eq!(*name.lock().unwrap(), "Fake Tab S9", "the name is cleaned before it is sent");
    assert!(h.status().contains("Fake Tab S9"), "{}", h.status());
    h.wait("the panel to show the new name", 10, |h| {
        h.ui.accessibility().find(Role::TreeItem, "Fake Tab S9 (this device), id 2e26c48b, online").is_some()
    });
}

#[test]
fn an_empty_name_is_not_sent_and_a_refusal_keeps_the_dialog() {
    let (mut h, _folder, name) = open_renaming("rename-refused", true);
    h.command("device.rename");
    let Some(Dialog::Rename(r)) = &h.app.dialog else { panic!("no rename dialog") };
    let input = r.input;
    h.ui.cx.update(&input, |i, _| *i = InputState::new("   "));
    h.frames(2);
    h.click(Id::new("rename-submit"));
    let Some(Dialog::Rename(r)) = &h.app.dialog else { panic!("the dialog closed") };
    assert_eq!(r.error.as_deref(), Some("Type a name first"));
    assert!(r.pending.is_none());

    h.ui.cx.update(&input, |i, _| *i = InputState::new("Fake Tab"));
    h.frames(2);
    h.click(Id::new("rename-submit"));
    h.wait("the refusal", 10, |h| matches!(&h.app.dialog, Some(Dialog::Rename(r)) if r.error.is_some()));
    let Some(Dialog::Rename(r)) = &h.app.dialog else { unreachable!() };
    assert_eq!(r.error.as_deref(), Some("Renaming failed: machine.toml is read-only"));
    assert_eq!(*name.lock().unwrap(), "tablet", "nothing changed");
}

// ---- the same machine joins again with a new key ----

/// The hint of the fake machine `raw` in the group of the code the joining device was given.
fn fake_machine(
    raw: &'static str,
) -> impl FnOnce(&taco_identity::GroupId) -> Option<taco_identity::MachineHint> + Send {
    move |group| taco_identity::MachineHint::derive(group, raw)
}

/// A device with a group and a tablet `Fake Tab S9` in it that came from the fake machine
/// `fake-tablet`. The device shows no code yet.
fn group_with_a_tablet(tag: &str) -> (Device, taco_identity::DeviceId) {
    let device = plain_device(&format!("{tag}-intro"));
    device.identity().create_group("intro").unwrap();
    let host = taco_app::pair::PairHost::start(
        &device.identity().load().unwrap(),
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        0,
        300,
    )
    .unwrap();
    let tablet = plain_device(&format!("{tag}-old"));
    taco_app::pair::join_from(&tablet.identity(), host.code(), "Fake Tab S9", None, fake_machine("fake-tablet"))
        .unwrap();
    let id = tablet.identity().ensure_device().unwrap().id();
    (device, id)
}

type Joining = std::thread::JoinHandle<std::io::Result<usize>>;

/// The tablet again: a new key from the same machine, joining on a thread of its own because the
/// introducer's dialog has to answer first.
fn tablet_again(tag: &str, code: String, raw: &'static str) -> (Device, Joining) {
    let device = plain_device(tag);
    let dir = device.identity();
    let joining = std::thread::spawn(move || taco_app::pair::join_from(&dir, &code, "Tablet", None, fake_machine(raw)));
    (device, joining)
}

fn question_shown(h: &Harness) -> bool {
    matches!(&h.app.dialog, Some(Dialog::Pair(p)) if p.question.is_some())
}

#[test]
fn the_pair_dialog_asks_before_it_replaces_an_earlier_device_and_replace_is_the_default() {
    let (intro, old_id) = group_with_a_tablet("replace");
    let (mut a, _folder) = open_plain(&intro);
    a.command("device.pair");
    let (again, joining) = tablet_again("replace-again", dialog_code(&mut a), "fake-tablet");
    a.wait("the question", 20, question_shown);
    let tree = a.ui.accessibility();
    tree.expect(Role::Button, "Replace");
    tree.expect(Role::Button, "Add as new device");
    assert!(
        tree.find(Role::Button, "Replace").is_some_and(|n| n.is_focused()),
        "the focus is on Replace: {:?}",
        tree.focused().label()
    );
    let Some(Dialog::Pair(p)) = &a.app.dialog else { panic!("the pair dialog") };
    let q = p.question.clone().unwrap();
    assert_eq!((q.old.name.as_str(), q.old.id), ("Fake Tab S9", old_id));
    assert_eq!(q.new_name, "Tablet");

    a.click(Id::new("pair-replace"));
    a.wait("the join", 20, |h| matches!(&h.app.dialog, Some(Dialog::Pair(p)) if p.joined.is_some()));
    assert_eq!(joining.join().unwrap().unwrap(), 2);
    let new_id = again.identity().ensure_device().unwrap().id();
    let state = intro.identity().load().unwrap().state().read().unwrap().clone();
    assert!(state.is_revoked(&old_id) && state.admits(&new_id));
    assert_eq!(state.name_of(&new_id).as_deref(), Some("Fake Tab S9"), "the new key has the old name");
    assert_eq!(state.members().unwrap().len(), 2);
    let tree = a.ui.accessibility();
    tree.expect(Role::Button, "Close");
    assert!(tree.find(Role::Button, "Replace").is_none());
}

#[test]
fn the_pair_dialog_adds_the_device_as_a_new_one_when_the_answer_is_no() {
    let (intro, old_id) = group_with_a_tablet("keep");
    let (mut a, _folder) = open_plain(&intro);
    a.command("device.pair");
    let (again, joining) = tablet_again("keep-again", dialog_code(&mut a), "fake-tablet");
    a.wait("the question", 20, question_shown);
    a.click(Id::new("pair-add-new"));
    a.wait("the join", 20, |h| matches!(&h.app.dialog, Some(Dialog::Pair(p)) if p.joined.is_some()));
    assert_eq!(joining.join().unwrap().unwrap(), 3);
    let new_id = again.identity().ensure_device().unwrap().id();
    let state = intro.identity().load().unwrap().state().read().unwrap().clone();
    assert!(state.admits(&old_id) && state.admits(&new_id));
    assert_eq!(state.name_of(&new_id).as_deref(), Some("Tablet"));
}

#[test]
fn the_pair_dialog_asks_nothing_for_a_device_without_a_hint() {
    let (intro, old_id) = group_with_a_tablet("nohint");
    let (mut a, _folder) = open_plain(&intro);
    a.command("device.pair");
    // An earlier version sends no hint: the join goes through without a question.
    let plain = plain_device("nohint-plain");
    let dir = plain.identity();
    let code = dialog_code(&mut a);
    let joining = std::thread::spawn(move || taco_app::pair::join_from(&dir, &code, "plain", None, |_| None));
    a.wait("the join", 20, |h| matches!(&h.app.dialog, Some(Dialog::Pair(p)) if p.joined.is_some()));
    assert_eq!(joining.join().unwrap().unwrap(), 3);
    assert!(intro.identity().load().unwrap().state().read().unwrap().admits(&old_id));
}

// ---- removing another device, and what the group dialogs say to a screen reader ----

/// A connector that removes a device from the list it shows, as the node does with a signed revocation.
struct Removing {
    devices: Arc<Mutex<Vec<taco_node::group::DeviceView>>>,
    removed: Arc<Mutex<Vec<String>>>,
    refuse: bool,
}

const FAKE_TAB_ID: &str = "42669a2f00000000000000000000000000000000000000000000000000000001";

impl taco_node::group::GroupConnector for Removing {
    fn view(&self) -> taco_node::group::GroupView {
        let devices = self.devices.lock().unwrap().clone();
        taco_node::group::GroupView { group: "feedbeef".into(), devices, notes: Vec::new() }
    }

    fn remove(&self, device: &str) -> Result<String, String> {
        if self.refuse {
            return Err("group.state is read-only".into());
        }
        self.removed.lock().unwrap().push(device.to_owned());
        let mut devices = self.devices.lock().unwrap();
        let name = devices.iter().find(|d| d.device == device).map(|d| d.name.clone()).unwrap_or_default();
        devices.retain(|d| d.device != device);
        Ok(name)
    }
}

fn open_removing(tag: &str, refuse: bool) -> (Harness, TempDir, Arc<Mutex<Vec<String>>>) {
    let mut me = taco_node::group::DeviceView::named("desk");
    me.this = true;
    me.id = "2e26c48b".into();
    me.device = format!("2e26c48b{}", "0".repeat(56));
    me.online = true;
    let mut tab = taco_node::group::DeviceView::named("fake-tab");
    tab.id = "42669a2f".into();
    tab.device = FAKE_TAB_ID.into();
    tab.last_seen_secs = Some(130);
    let removed = Arc::new(Mutex::new(Vec::new()));
    let connector = Removing { devices: Arc::new(Mutex::new(vec![me, tab])), removed: removed.clone(), refuse };
    let device = plain_device(tag);
    let (mut h, folder) = open_plain(&device);
    h.app.set_group_connector(Arc::new(connector));
    h.key("ctrl-alt-g");
    h.wait("the group panel to read the group", 5, |h| h.ui.rect_of(Id::new("group-rename")).is_some());
    (h, folder, removed)
}

/// The buttons named "Close" in the whole window: the dialog's own header adds one.
fn close_buttons(h: &Harness) -> usize {
    h.ui.accessibility().by_role(Role::Button).iter().filter(|n| n.label() == Some("Close")).count()
}

/// The accessibility tree is consistent, every control is named, and the open dialog has one "Close".
fn audit_dialog(h: &Harness, what: &str, closes_without_dialog: usize) {
    let t = h.ui.accessibility();
    t.validate().unwrap_or_else(|e| panic!("{what}: the tree is inconsistent: {e}"));
    assert!(t.audit().is_empty(), "{what}: {:?}", t.audit());
    assert!(h.ui.audit_accessibility().is_empty(), "{what}: {:?}", h.ui.audit_accessibility());
    assert_eq!(close_buttons(h), closes_without_dialog + 1, "{what}: one Close, the header's\n{}", t.dump());
}

#[test]
fn removing_another_device_asks_with_its_name_id_and_last_seen_then_removes_it() {
    let (mut h, _folder, removed) = open_removing("remove-device", false);
    let closes = close_buttons(&h);
    // Nothing is selected yet, then this device is: there is nothing to remove.
    assert!(h.ui.rect_of(Id::new("group-remove")).is_none());
    h.click(Id::new("group-devices").with("desk-2e26c48b"));
    assert!(h.ui.rect_of(Id::new("group-remove")).is_none(), "this device leaves, it is not removed");
    h.command("group.remove");
    assert!(h.app.dialog.is_none());
    assert!(h.status().contains("Leave this group"), "{}", h.status());

    // Another device: the button names it, and the confirmation names it, its id and when it was last seen.
    h.click(Id::new("group-devices").with("fake-tab-42669a2f"));
    h.ui.accessibility().expect(Role::Button, "Remove fake-tab from group...");
    h.click(Id::new("group-remove"));
    let Some(Dialog::Remove(r)) = &h.app.dialog else { panic!("no remove dialog") };
    assert_eq!((r.device.as_str(), r.name.as_str(), r.short.as_str()), (FAKE_TAB_ID, "fake-tab", "42669a2f"));
    assert_eq!(r.seen, "last seen 2 min ago");
    let t = h.ui.accessibility();
    t.expect(Role::Dialog, "Remove a device from the group");
    t.expect(Role::Label, "Remove \"fake-tab\" (id 42669a2f), last seen 2 min ago?");
    let what = t
        .by_role(Role::Label)
        .into_iter()
        .filter_map(|n| n.label().map(str::to_owned))
        .find(|l| l.starts_with("fake-tab loses access"))
        .expect("the dialog says what happens");
    for words in ["sessions", "agents", "address list", "pair it again"] {
        assert!(what.contains(words), "{what}");
    }
    t.expect(Role::Button, "Remove from group");
    t.expect(Role::Button, "Cancel");
    assert_eq!(h.ui.cx.focused_id(), Some(Id::new("session-close")), "Enter does not remove: Cancel has the focus");
    audit_dialog(&h, "the remove dialog", closes);

    // Cancel removes nothing.
    h.click(Id::new("session-close"));
    assert!(h.app.dialog.is_none());
    assert!(removed.lock().unwrap().is_empty());

    // The palette command acts on the same selection; confirming removes the device by its whole id.
    h.command("group.remove");
    h.click(Id::new("remove-confirm"));
    h.wait("the removal", 10, |h| h.app.dialog.is_none());
    assert_eq!(*removed.lock().unwrap(), [FAKE_TAB_ID.to_owned()]);
    assert!(h.status().contains("Removed fake-tab from the group"), "{}", h.status());
    let rows: Vec<String> =
        h.ui.accessibility().by_role(Role::TreeItem).into_iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert!(!rows.iter().any(|l| l.starts_with("fake-tab")), "the removed device is not listed: {rows:?}");
    assert!(h.ui.rect_of(Id::new("group-remove")).is_none());
}

#[test]
fn a_failed_removal_keeps_the_dialog_with_the_reason_as_a_status() {
    let (mut h, _folder, removed) = open_removing("remove-fails", true);
    let closes = close_buttons(&h);
    h.click(Id::new("group-devices").with("fake-tab-42669a2f"));
    h.click(Id::new("group-remove"));
    h.click(Id::new("remove-confirm"));
    h.wait("the failure", 10, |h| matches!(&h.app.dialog, Some(Dialog::Remove(r)) if r.error.is_some()));
    h.frames(2);
    h.ui.accessibility().expect(Role::Status, "Removing failed: group.state is read-only");
    h.ui.accessibility().expect(Role::Button, "Remove from group");
    audit_dialog(&h, "the failed removal", closes);
    assert!(removed.lock().unwrap().is_empty());
}

#[test]
fn a_pair_dialog_that_cannot_start_says_why_in_the_tree_and_has_one_close() {
    // A device that joined a group holds no group key, so it cannot pair others.
    let device = plain_device("pair-no-key");
    device.identity().create_group("joined").unwrap();
    std::fs::remove_file(device.identity().path().join("group.key")).unwrap();
    let (mut h, _folder) = open_plain(&device);
    let closes = close_buttons(&h);
    h.command("device.pair");
    h.wait("the pairing to fail", 10, |h| matches!(&h.app.dialog, Some(Dialog::Pair(p)) if p.host.ready().is_none() && !matches!(p.host, taco_app::PairState::Preparing(_))));
    h.frames(2);
    let t = h.ui.accessibility();
    t.expect(Role::Dialog, "Pair a device");
    t.expect(Role::Status, "Cannot start pairing: this device has no group key to enroll others with");
    t.expect(Role::Button, "OK");
    audit_dialog(&h, "the pair dialog that failed", closes);
    h.click(Id::new("session-close"));
    assert!(h.app.dialog.is_none());
}

#[test]
fn the_join_rename_and_leave_dialogs_have_one_close_and_say_their_text_in_the_tree() {
    let device = plain_device("dialogs-a11y");
    device.identity().create_group("this-one").unwrap();
    let (mut h, _folder) = open_with_group(&device, 2);
    let closes = close_buttons(&h);

    h.command("device.join");
    h.ui.accessibility()
        .expect(Role::Label, "Type or paste the pairing code shown by \"Pair a device\" on the other device.");
    h.ui.accessibility().expect(Role::Button, "Cancel");
    h.click(Id::new("join-submit"));
    h.frames(2);
    h.ui.accessibility().expect(Role::Status, "Paste the pairing code first");
    audit_dialog(&h, "the join dialog", closes);
    h.click(Id::new("session-close"));

    h.command("device.rename");
    h.ui.accessibility().expect(
        Role::Label,
        "The new name is shown for this device on every device of the group. Other devices cannot change it.",
    );
    audit_dialog(&h, "the rename dialog", closes);
    h.click(Id::new("session-close"));

    h.command("group.leave");
    assert!(
        h.ui.accessibility()
            .by_role(Role::Label)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.starts_with("The node of this device stops"))),
        "{}",
        h.ui.accessibility().dump()
    );
    audit_dialog(&h, "the leave dialog", closes);
    h.click(Id::new("session-close"));
    assert!(h.app.dialog.is_none());
}
