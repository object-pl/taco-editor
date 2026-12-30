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
use taco_platform::{FsEvent, FsEventKind};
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
    // An event of the file watcher with the file as it was is no change made by someone else.
    b.platform.emit(FsEvent { kind: FsEventKind::Modified, path: project.b.0.join("src/main.rs") });
    b.frames(40);
    assert!(!b.app.live().unwrap().buffer("src/main.rs").unwrap().conflict, "the file on disk did not change");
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

#[test]
fn a_conflict_brought_back_by_a_session_stays_until_the_person_decides() {
    let Some(remote) = Remote::start() else { return };
    let project = project(&remote);
    let (dev_a, dev_b) = (Device::new("cfg-a", &remote.url()), Device::new("cfg-b", &remote.url()));
    group(&dev_a, &dev_b);
    let mut a = start(&project.a.0, &dev_a);
    a.open_file("README.md");
    a.type_text("Notes from A. ");
    a.key("ctrl-s");
    a.wait("A's snapshot", 15, |h| h.app.session().is_some_and(|s| s.last_pushed.is_some()) && !h.unpushed());
    a.command("session.release");
    a.wait("the lease to be released", 15, |h| h.phase() == Some(Phase::Released));

    // The same file was changed on B, outside the session.
    std::fs::write(project.b.0.join("README.md"), "Written on B.\n").unwrap();
    let mut b = Harness::open(&project.b.0, dev_b.host());
    b.wait("the session to open on B", 20, |h| {
        h.phase() == Some(Phase::Open) && h.app.session().is_some_and(|s| s.restored.is_some())
    });
    assert_eq!(b.app.session().unwrap().restored.as_ref().unwrap().conflicts, ["README.md"]);
    let conflict = |b: &Harness| b.app.live().unwrap().buffer("README.md").unwrap().conflict;
    assert!(conflict(&b));
    b.platform.emit(FsEvent { kind: FsEventKind::Modified, path: project.b.0.join("README.md") });
    b.frames(40);
    assert!(conflict(&b), "an event of the file watcher took the mark off");
    b.open_file("README.md");
    b.key("ctrl-s");
    assert_eq!(project.b.read("README.md"), "Written on B.\n", "B's own change was overwritten without a question");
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

// ---- the recovery code of a new group ----

/// The words of the code the open dialog shows, read the way a screen reader gets them: "Read the
/// words aloud" puts them into the tree as "1 word, 2 word, ...". The words are hidden again after.
fn words_read_aloud(h: &mut Harness) -> Vec<String> {
    h.click(Id::new("code-aloud"));
    let value =
        h.ui.accessibility()
            .expect(Role::Group, "Recovery code, 12 words")
            .value()
            .expect("the words are the group's value after Read the words aloud")
            .to_owned();
    h.click(Id::new("code-aloud"));
    let words: Vec<String> =
        value.split(", ").map(|p| p.split_once(' ').expect("number and word").1.to_owned()).collect();
    assert_eq!(words.len(), 12, "{value}");
    words
}

/// The positions (0-based) of the two words the open dialog asks for.
fn asked_words(h: &Harness) -> [usize; 2] {
    match &h.app.dialog {
        Some(Dialog::CreateGroup(c)) => c.ask,
        _ => panic!("the recovery code dialog is not open"),
    }
}

fn type_into(h: &mut Harness, field: Id, text: &str) {
    h.click(field);
    h.type_text(text);
}

fn create_button_enabled(h: &Harness) -> bool {
    !h.ui.accessibility().expect(Role::Button, "Create the group").raw().is_disabled()
}

/// Goes through "Recovery code of the new group" as a person does: hears the words, ticks the box,
/// types the two words asked for, creates the group. Returns the words.
fn create_group_in_dialog(h: &mut Harness) -> Vec<String> {
    assert!(matches!(h.app.dialog, Some(Dialog::CreateGroup(_))), "the recovery code comes first");
    let words = words_read_aloud(h);
    let ask = asked_words(h);
    h.click(Id::new("code-written"));
    for (i, at) in ask.iter().enumerate() {
        type_into(h, Id::new("code-word").with(i), &words[*at]);
    }
    h.click(Id::new("code-create"));
    h.wait("the group to be created", 10, |h| matches!(h.app.dialog, Some(Dialog::Pair(_))));
    words
}

/// Every label, value and description of the tree, one per line.
fn tree_texts(h: &Harness) -> Vec<String> {
    let tree = h.ui.accessibility();
    tree.all().iter().flat_map(|n| [n.label(), n.value(), n.description()]).flatten().map(str::to_owned).collect()
}

#[test]
fn pair_a_device_without_a_group_shows_the_recovery_code_first_and_cancel_creates_nothing() {
    let device = plain_device("code-cancel");
    let (mut h, _folder) = open_plain(&device);
    let closes = close_buttons(&h);
    h.command("device.pair");
    assert!(matches!(h.app.dialog, Some(Dialog::CreateGroup(_))));
    assert!(!device.identity().has_group(), "nothing is written before the confirmation");
    let tree = h.ui.accessibility();
    tree.expect(Role::Dialog, "Recovery code of the new group");
    let block = tree.expect(Role::Group, "Recovery code, 12 words");
    assert_eq!(block.value(), None, "the words are not in the tree");
    assert!(block.description().is_some_and(|d| d.contains("Read the words aloud")));
    tree.expect(Role::Button, "Read the words aloud");
    tree.expect(Role::CheckBox, "I have written the 12 words down");
    tree.expect(Role::Button, "Cancel");
    assert!(!create_button_enabled(&h), "nothing to create before the box is ticked");
    audit_dialog(&h, "the recovery code dialog", closes);

    // The words are drawn, not in the tree: no node says "3. word" or "3 word".
    let words = words_read_aloud(&mut h);
    let texts = tree_texts(&h);
    for (i, w) in words.iter().enumerate() {
        let (drawn, spoken) = (format!("{}. {w}", i + 1), format!("{} {w}", i + 1));
        assert!(!texts.iter().any(|t| t.contains(&drawn) || t.contains(&spoken)), "word {} is in the tree", i + 1);
    }
    // While they are read aloud the button says how to take them out again.
    h.click(Id::new("code-aloud"));
    h.ui.accessibility().expect(Role::Button, "Hide the words from screen readers");
    h.click(Id::new("code-aloud"));

    // Ticked, and the words typed wrong: still nothing to create. The fields give no value to the tree.
    let ask = asked_words(&h);
    h.click(Id::new("code-written"));
    assert_eq!(
        h.ui.accessibility().expect(Role::CheckBox, "I have written the 12 words down").toggled(),
        Some(accesskit::Toggled::True)
    );
    type_into(&mut h, Id::new("code-word").with(0usize), "zzzz");
    let before = tree_texts(&h);
    type_into(&mut h, Id::new("code-word").with(1usize), &words[ask[1]]);
    assert!(!create_button_enabled(&h));
    let tree = h.ui.accessibility();
    assert_eq!(
        tree.expect(Role::PasswordInput, &format!("Word {}", ask[1] + 1)).value(),
        None,
        "the typed word is not in the tree"
    );
    let leaked: Vec<String> =
        tree_texts(&h).into_iter().filter(|t| t.contains(&words[ask[1]]) && !before.contains(t)).collect();
    assert!(leaked.is_empty(), "the typed word reached the tree: {leaked:?}");
    assert!(!tree_texts(&h).iter().any(|t| t.contains("zzzz")), "the typed text reached the tree");

    // Cancel creates nothing, also with the box ticked.
    h.click(Id::new("session-close"));
    assert!(h.app.dialog.is_none());
    assert!(!device.identity().has_group());
}

#[test]
fn the_group_is_created_from_the_code_shown_once_the_box_is_ticked_and_two_words_match() {
    let device = plain_device("code-confirm");
    let (mut h, _folder) = open_plain(&device);
    h.command("device.pair");
    let words = words_read_aloud(&mut h);
    let ask = asked_words(&h);
    // The two words are compared without regard to case and the spaces around them.
    type_into(&mut h, Id::new("code-word").with(0usize), &format!("  {} ", words[ask[0]].to_uppercase()));
    type_into(&mut h, Id::new("code-word").with(1usize), &words[ask[1]]);
    assert!(!create_button_enabled(&h), "the box is not ticked yet");
    // Backspace takes the last letter, and typing it again puts it back.
    h.key("backspace");
    assert!(!create_button_enabled(&h));
    let last = words[ask[1]].chars().last().unwrap().to_string();
    h.type_text(&last);
    h.click(Id::new("code-written"));
    assert!(create_button_enabled(&h), "{}", h.ui.accessibility().dump());
    h.click(Id::new("code-create"));
    h.wait("the pairing dialog", 10, |h| matches!(h.app.dialog, Some(Dialog::Pair(_))));
    let state = device.identity().read_state().unwrap();
    let code = taco_identity::RecoveryCode::parse(&words.join(" ")).unwrap();
    assert_eq!(state.group(), code.key().id(), "the group is the one of the words shown");
    assert!(h.status().contains("Created a device group"), "{}", h.status());
    dialog_code(&mut h);
}

#[test]
fn a_second_device_pairs_by_its_code_and_both_can_open_the_session() {
    let Some(remote) = Remote::start() else { return };
    let project = project(&remote);
    let (dev_a, dev_b) = (Device::new("cfg-a", &remote.url()), Device::new("cfg-b", &remote.url()));

    // Device A has no group yet: "Pair a device" shows the recovery code, makes the group once the
    // words are confirmed, and shows the pairing code.
    let mut a = Harness::open(&project.a.0, dev_a.host());
    assert!(a.app.session().is_none(), "no group, no session");
    a.command("device.pair");
    create_group_in_dialog(&mut a);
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
    device.identity().create_group("this-one").unwrap();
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
    device.identity().create_group("this-one").unwrap();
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
    device.identity().create_group("this-one").unwrap();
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
    create_group_in_dialog(&mut h);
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

/// The tablet again: a new key from the same machine, joining on a thread of its own while the test
/// drives the introducer's dialog.
fn tablet_again(tag: &str, code: String, raw: &'static str) -> (Device, Joining) {
    let device = plain_device(tag);
    let dir = device.identity();
    let joining = std::thread::spawn(move || taco_app::pair::join_from(&dir, &code, "Tablet", None, fake_machine(raw)));
    (device, joining)
}

const SAME_MACHINE: &str = "It is on the same machine as \"Fake Tab S9\", which is still in the group. If that entry \
                            is the old key of this machine, remove it with the recovery code.";

#[test]
fn a_device_from_the_same_machine_joins_and_the_dialog_says_the_earlier_entry_stays() {
    let (intro, old_id) = group_with_a_tablet("same-machine");
    let (mut a, _folder) = open_plain(&intro);
    let closes = close_buttons(&a);
    a.command("device.pair");
    let (again, joining) = tablet_again("same-machine-again", dialog_code(&mut a), "fake-tablet");
    a.wait("the join", 20, |h| matches!(&h.app.dialog, Some(Dialog::Pair(p)) if p.joined.is_some()));
    assert_eq!(joining.join().unwrap().unwrap(), 3, "nothing is replaced: the old entry stays");
    let new_id = again.identity().ensure_device().unwrap().id();
    let Some(Dialog::Pair(p)) = &a.app.dialog else { panic!("the pair dialog") };
    let joined = p.joined.clone().unwrap();
    assert_eq!(joined.same_machine.as_ref().map(|e| (e.name.as_str(), e.id)), Some(("Fake Tab S9", old_id)));
    a.frames(2);
    let tree = a.ui.accessibility();
    tree.expect(Role::Label, &format!("Device {} joined the group as \"Tablet\".", new_id.short()));
    tree.expect(Role::Label, SAME_MACHINE);
    tree.expect(Role::Button, "Done");
    audit_dialog(&a, "the pair dialog after a join", closes);
    let state = intro.identity().load().unwrap().state().read().unwrap().clone();
    assert!(state.admits(&old_id) && state.admits(&new_id));
    assert_eq!(state.name_of(&new_id).as_deref(), Some("Tablet"));
}

#[test]
fn a_device_without_a_machine_hint_joins_without_the_same_machine_line() {
    let (intro, old_id) = group_with_a_tablet("nohint");
    let (mut a, _folder) = open_plain(&intro);
    a.command("device.pair");
    // An earlier version sends no hint: nothing is said about another entry.
    let plain = plain_device("nohint-plain");
    let dir = plain.identity();
    let code = dialog_code(&mut a);
    let joining = std::thread::spawn(move || taco_app::pair::join_from(&dir, &code, "plain", None, |_| None));
    a.wait("the join", 20, |h| matches!(&h.app.dialog, Some(Dialog::Pair(p)) if p.joined.is_some()));
    assert_eq!(joining.join().unwrap().unwrap(), 3);
    assert!(intro.identity().load().unwrap().state().read().unwrap().admits(&old_id));
    let Some(Dialog::Pair(p)) = &a.app.dialog else { panic!("the pair dialog") };
    assert!(p.joined.as_ref().unwrap().same_machine.is_none());
    a.frames(2);
    assert!(!tree_texts(&a).iter().any(|t| t.contains("same machine")));
}

// ---- removing another device, and what the group dialogs say to a screen reader ----

/// A group made on this device ("desk") from a known recovery code: desk added fake-tab, fake-tab
/// added fake-phone, desk added old-vm; a list signed with the code removed old-vm; then desk added
/// fake-laptop, which is newer than that list.
struct CodeGroup {
    device: Device,
    code: taco_identity::RecoveryCode,
    desk: taco_identity::DeviceId,
    tab: taco_identity::DeviceId,
    phone: taco_identity::DeviceId,
    laptop: taco_identity::DeviceId,
}

impl CodeGroup {
    fn new(tag: &str) -> CodeGroup {
        use taco_identity::{DeviceKey, RecoveryCode};
        let device = plain_device(tag);
        let code = RecoveryCode::from_entropy([0x5a; 16]);
        device.identity().create_group_from(&code, "desk", |_| None).unwrap();
        let desk = device.identity().ensure_device().unwrap();
        let (tab, phone, vm, laptop) =
            (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
        let mut state = device.identity().read_state().unwrap();
        state.add_device(&desk, tab.id(), "fake-tab", 10).unwrap();
        state.add_device(&tab, phone.id(), "fake-phone", 11).unwrap();
        // Each joined device signs its own record, as pairing does: the names outlive the `Add` entries
        // that the list of the next epoch replaces.
        state.describe_self(&tab, "fake-tab", None, 11).unwrap();
        state.describe_self(&phone, "fake-phone", None, 11).unwrap();
        state.add_device(&desk, vm.id(), "old-vm", 12).unwrap();
        state.remove_with_code(&code.key(), &[vm.id()], 13).unwrap();
        state.add_device(&desk, laptop.id(), "fake-laptop", 14).unwrap();
        device.identity().save_state(&state).unwrap();
        CodeGroup { device, code, desk: desk.id(), tab: tab.id(), phone: phone.id(), laptop: laptop.id() }
    }

    /// The panel's rows: desk is this device; the others were seen a while ago.
    fn views(&self) -> Vec<taco_node::group::DeviceView> {
        let state = self.device.identity().read_state().unwrap();
        [self.desk, self.tab, self.phone, self.laptop]
            .into_iter()
            .map(|id| {
                let mut d = taco_node::group::DeviceView::named(&state.name_of(&id).unwrap());
                d.id = id.short();
                d.device = id.to_hex();
                d.this = id == self.desk;
                d.online = d.this;
                d.last_seen_secs = (!d.this).then_some(130);
                d
            })
            .collect()
    }

    fn words(&self) -> String {
        self.code.words().join(" ")
    }
}

/// A connector that takes member lists as the node does: it checks them against its copy of the
/// state, keeps the bytes for the test, drops the removed devices from the list it shows and answers
/// with their names. `hold` makes it wait until the test lets it go.
struct Recording {
    state: Mutex<taco_identity::GroupState>,
    devices: Mutex<Vec<taco_node::group::DeviceView>>,
    sent: Arc<Mutex<Vec<Vec<u8>>>>,
    hold: Option<Mutex<std::sync::mpsc::Receiver<()>>>,
    refuse: bool,
}

impl taco_node::group::GroupConnector for Recording {
    fn view(&self) -> taco_node::group::GroupView {
        let devices = self.devices.lock().unwrap().clone();
        taco_node::group::GroupView { group: "feedbeef".into(), devices, notes: Vec::new() }
    }

    fn remove(&self, lists: &[u8]) -> Result<Vec<String>, String> {
        if let Some(hold) = &self.hold {
            let _ = hold.lock().unwrap().recv_timeout(Duration::from_secs(30));
        }
        if self.refuse {
            return Err("group.state is read-only".into());
        }
        self.sent.lock().unwrap().push(lists.to_vec());
        let lists = taco_identity::MemberLists::from_bytes(lists).map_err(|e| e.to_string())?;
        let mut state = self.state.lock().unwrap();
        state.merge_member_lists(&lists).map_err(|e| e.to_string())?;
        let mut devices = self.devices.lock().unwrap();
        let gone: Vec<String> = devices
            .iter()
            .filter(|d| d.device.parse().is_ok_and(|id| state.is_removed(&id)))
            .map(|d| d.name.clone())
            .collect();
        devices.retain(|d| !gone.contains(&d.name));
        Ok(gone)
    }
}

struct Removal {
    h: Harness,
    group: CodeGroup,
    sent: Arc<Mutex<Vec<Vec<u8>>>>,
    _folder: TempDir,
}

fn open_removal(tag: &str, refuse: bool, hold: Option<std::sync::mpsc::Receiver<()>>) -> Removal {
    let group = CodeGroup::new(tag);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let connector = Recording {
        state: Mutex::new(group.device.identity().read_state().unwrap()),
        devices: Mutex::new(group.views()),
        sent: sent.clone(),
        hold: hold.map(Mutex::new),
        refuse,
    };
    let (mut h, folder) = open_plain(&group.device);
    h.app.set_group_connector(Arc::new(connector));
    h.key("ctrl-alt-g");
    h.wait("the group panel to read the group", 5, |h| h.ui.rect_of(Id::new("group-rename")).is_some());
    Removal { h, group, sent, _folder: folder }
}

/// Selects the row of `id` in the Group panel and opens "Remove ... from group...".
fn open_remove_for(h: &mut Harness, name: &str, id: taco_identity::DeviceId) {
    h.click(Id::new("group-devices").with(format!("{name}-{}", id.short()).as_str()));
    h.ui.accessibility().expect(Role::Button, &format!("Remove {name} from group..."));
    h.click(Id::new("group-remove"));
    assert!(matches!(h.app.dialog, Some(Dialog::Remove(_))), "{}", h.status());
}

fn check_box_of(h: &Harness, starts: &str) -> (bool, bool) {
    let tree = h.ui.accessibility();
    let node = tree
        .by_role(Role::CheckBox)
        .into_iter()
        .find(|n| n.label().is_some_and(|l| l.starts_with(starts)))
        .unwrap_or_else(|| panic!("no check box {starts}\n{}", tree.dump()));
    (node.toggled() == Some(accesskit::Toggled::True), node.raw().is_disabled())
}

fn remove_button(h: &Harness) -> (String, bool) {
    let tree = h.ui.accessibility();
    let node = tree
        .by_role(Role::Button)
        .into_iter()
        .find(|n| {
            n.label().is_some_and(|l| l.starts_with("Remove ") && (l.ends_with(" device") || l.ends_with(" devices")))
        })
        .unwrap_or_else(|| panic!("no remove button\n{}", tree.dump()));
    (node.label().unwrap().to_owned(), !node.raw().is_disabled())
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

const NOT_HEARD: &str = "This device has not heard another device of the group yet. A list signed now may miss \
                         devices added elsewhere since.";

/// Review 2, point 13: the old laptop X made the group and added this desk and a tablet; the desk
/// added a phone. Removing X ticks the tablet, and neither the desk nor the phone the desk paired.
#[test]
fn the_remove_dialog_keeps_the_devices_this_one_paired() {
    use taco_identity::{DeviceKey, GroupState, RecoveryCode};
    let device = plain_device("remove-subtree");
    let code = RecoveryCode::from_entropy([0x3c; 16]);
    let desk = device.identity().ensure_device().unwrap();
    let (x, phone, tablet, vm) =
        (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
    let mut state = GroupState::create(&code.key(), &x, "fake-old-laptop", 10).unwrap();
    state.add_device(&x, desk.id(), "desk", 11).unwrap();
    state.add_device(&desk, phone.id(), "fake-phone", 12).unwrap();
    state.add_device(&x, tablet.id(), "fake-tablet", 12).unwrap();
    state.add_device(&x, vm.id(), "old-vm", 12).unwrap();
    for (key, name) in [(&desk, "desk"), (&phone, "fake-phone"), (&tablet, "fake-tablet")] {
        state.describe_self(key, name, None, 13).unwrap();
    }
    // A use of the code puts everyone else into the list, so nothing is "added since".
    state.remove_with_code(&code.key(), &[vm.id()], 14).unwrap();
    device.identity().save_state(&state).unwrap();
    let views = [x.id(), desk.id(), phone.id(), tablet.id()]
        .into_iter()
        .map(|id| {
            let mut d = taco_node::group::DeviceView::named(&state.name_of(&id).unwrap());
            d.id = id.short();
            d.device = id.to_hex();
            d.this = id == desk.id();
            d.online = d.this;
            d.last_seen_secs = (!d.this).then_some(130);
            d
        })
        .collect();
    let connector = Recording {
        state: Mutex::new(state),
        devices: Mutex::new(views),
        sent: Arc::new(Mutex::new(Vec::new())),
        hold: None,
        refuse: false,
    };
    let (mut h, _folder) = open_plain(&device);
    h.app.set_group_connector(Arc::new(connector));
    h.key("ctrl-alt-g");
    h.wait("the group panel to read the group", 5, |h| h.ui.rect_of(Id::new("group-rename")).is_some());

    open_remove_for(&mut h, "fake-old-laptop", x.id());
    let Some(Dialog::Remove(r)) = &h.app.dialog else { unreachable!() };
    let listed: Vec<_> = r.entries.iter().map(|e| (e.id, e.reason)).collect();
    assert_eq!(
        listed,
        [(x.id(), taco_app::RemoveReason::Selected), (tablet.id(), taco_app::RemoveReason::AddedByLeaving)],
        "the phone this desk paired is not in the list"
    );
}

#[test]
fn the_remove_dialog_lists_what_leaves_and_what_was_added_since_the_last_list() {
    let Removal { mut h, group, sent, .. } = open_removal("remove-lists", false, None);
    let closes = close_buttons(&h);
    // Nothing is selected yet, then this device is: there is nothing to remove.
    assert!(h.ui.rect_of(Id::new("group-remove")).is_none());
    h.click(Id::new("group-devices").with(format!("desk-{}", group.desk.short()).as_str()));
    assert!(h.ui.rect_of(Id::new("group-remove")).is_none(), "this device leaves, it is not removed");
    h.command("group.remove");
    assert!(h.app.dialog.is_none());
    assert!(h.status().contains("Leave this group"), "{}", h.status());

    open_remove_for(&mut h, "fake-tab", group.tab);
    let Some(Dialog::Remove(r)) = &h.app.dialog else { unreachable!() };
    let listed: Vec<_> = r.entries.iter().map(|e| (e.id, e.reason, e.ticked)).collect();
    assert_eq!(
        listed,
        [
            (group.tab, taco_app::RemoveReason::Selected, true),
            (group.phone, taco_app::RemoveReason::AddedByLeaving, true),
            (group.laptop, taco_app::RemoveReason::AddedSinceList, false),
        ],
        "this device is never in the list"
    );
    let t = h.ui.accessibility();
    t.expect(Role::Dialog, "Remove a device from the group");
    let tab = format!("fake-tab, id {}, added by desk, last seen 2 min ago", group.tab.short());
    assert_eq!(check_box_of(&h, &tab), (true, true), "the selected device is ticked and stays ticked");
    let phone = format!(
        "fake-phone, id {}, added by fake-tab, last seen 2 min ago, added only by a device that leaves",
        group.phone.short()
    );
    assert_eq!(check_box_of(&h, &phone), (true, false), "a descendant is ticked and can be unticked");
    t.expect(Role::Label, "Added since the last list signed with the recovery code");
    let laptop = format!("fake-laptop, id {}", group.laptop.short());
    assert_eq!(check_box_of(&h, &laptop), (false, false));
    // The folder has no record of hearing the group: the dialog warns, and the person can go on.
    t.expect(Role::Label, NOT_HEARD);
    let field = t.expect(Role::PasswordInput, "Recovery code");
    assert_eq!(field.value(), None);
    assert!(field.is_focused(), "the focus starts in the code field");
    assert_eq!(remove_button(&h), ("Remove 2 devices".to_owned(), false), "no code, no removal");
    audit_dialog(&h, "the remove dialog", closes);

    // Unticking the descendant and ticking the newer device change the count.
    h.click(Id::new("remove-device").with(1usize));
    h.click(Id::new("remove-device").with(2usize));
    assert_eq!(check_box_of(&h, &phone), (false, false));
    assert!(check_box_of(&h, &laptop).0);
    // The selected device cannot be unticked.
    h.click(Id::new("remove-device").with(0usize));
    assert_eq!(check_box_of(&h, &tab), (true, true));
    assert_eq!(remove_button(&h).0, "Remove 2 devices");

    // Cancel sends nothing.
    h.click(Id::new("session-close"));
    assert!(h.app.dialog.is_none());
    assert!(sent.lock().unwrap().is_empty());
}

/// A browser has no identity folder: it takes no recovery code, so the panel offers no removal and
/// the command opens no code field.
#[test]
fn a_browser_offers_no_removal_and_takes_no_code() {
    let Removal { mut h, group, sent, .. } = open_removal("remove-browser", false, None);
    h.app.host.identity = None;
    h.click(Id::new("group-devices").with(format!("fake-tab-{}", group.tab.short()).as_str()));
    assert!(h.ui.rect_of(Id::new("group-remove")).is_none(), "no Remove button in a browser");
    h.command("group.remove");
    assert!(h.app.dialog.is_none(), "no dialog, no code field");
    assert!(h.status().contains("takes no recovery code"), "{}", h.status());
    assert!(h.ui.accessibility().by_role(Role::PasswordInput).is_empty());
    assert!(sent.lock().unwrap().is_empty());
}

#[test]
fn the_code_field_keeps_its_words_out_of_the_tree_and_a_wrong_code_sends_nothing() {
    let Removal { mut h, group, sent, .. } = open_removal("remove-wrong", false, None);
    open_remove_for(&mut h, "fake-tab", group.tab);
    let before = tree_texts(&h);
    let words = group.code.words();
    h.type_text(&words[..5].join(" "));
    let tree = h.ui.accessibility();
    let field = tree.expect(Role::PasswordInput, "Recovery code");
    assert_eq!(field.value(), None, "the typed words are not the field's value");
    assert_eq!(field.description(), Some("5 of 12 words recognized."));
    h.ui.accessibility().expect(Role::Status, "5 of 12 words recognized.");
    // "Show the words" draws them; the tree still does not have them.
    h.click(Id::new("remove-code-show"));
    assert_eq!(h.ui.accessibility().expect(Role::Switch, "Show the words").toggled(), Some(accesskit::Toggled::True));
    let leaked: Vec<String> = tree_texts(&h)
        .into_iter()
        .filter(|t| !before.contains(t) && words[..5].iter().any(|w| t.contains(w)))
        .collect();
    assert!(leaked.is_empty(), "typed words reached the tree: {leaked:?}");
    // Copy and cut take nothing out of the field.
    h.click(Id::new("remove-code"));
    let copies = h.ui.cx.clipboard_writes();
    h.key("ctrl-c");
    h.key("ctrl-x");
    assert_eq!(h.ui.cx.clipboard_writes(), copies, "nothing was copied");
    assert_eq!(
        h.ui.accessibility().expect(Role::PasswordInput, "Recovery code").description(),
        Some("5 of 12 words recognized."),
        "cut removed nothing"
    );
    // Backspace takes the last letter; a word that is not on the list is named.
    h.type_text(" zzzz");
    h.ui.accessibility().expect(Role::Status, "Word 6 is not on the list of recovery words.");
    for _ in 0..5 {
        h.key("backspace");
    }
    h.ui.accessibility().expect(Role::Status, "5 of 12 words recognized.");

    // The code of another group: refused while it is typed, the button stays off, Enter sends nothing.
    for _ in 0..words[..5].join(" ").len() {
        h.key("backspace");
    }
    let other = taco_identity::RecoveryCode::from_entropy([0x11; 16]);
    h.type_text(&other.words().join(" "));
    h.ui.accessibility().expect(Role::Status, "This is not the recovery code of this group.");
    assert!(!remove_button(&h).1);
    h.click(Id::new("remove-confirm"));
    h.key("enter");
    h.frames(5);
    assert!(sent.lock().unwrap().is_empty(), "a wrong code sends nothing");
    assert!(matches!(&h.app.dialog, Some(Dialog::Remove(r)) if r.pending.is_none()));
}

#[test]
fn the_right_code_signs_a_list_without_the_ticked_devices_and_hands_it_to_the_node() {
    let Removal { mut h, group, sent, .. } = open_removal("remove-right", false, None);
    let mut expected = group.device.identity().read_state().unwrap();
    open_remove_for(&mut h, "fake-tab", group.tab);
    // fake-phone stays, fake-laptop goes with fake-tab.
    h.click(Id::new("remove-device").with(1usize));
    h.click(Id::new("remove-device").with(2usize));
    h.click(Id::new("remove-code"));
    h.type_text(&group.words());
    h.ui.accessibility().expect(Role::Status, "12 of 12 words recognized.");
    assert_eq!(remove_button(&h), ("Remove 2 devices".to_owned(), true));
    h.click(Id::new("remove-confirm"));
    h.wait("the removal", 10, |h| h.app.dialog.is_none());

    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 1, "one list went to the node");
    let lists = taco_identity::MemberLists::from_bytes(&sent[0]).unwrap();
    assert!(expected.merge_member_lists(&lists).unwrap(), "the lists change the group");
    assert!(expected.is_removed(&group.tab) && expected.is_removed(&group.laptop));
    assert!(expected.admits(&group.desk) && expected.admits(&group.phone));
    assert!(
        h.status().contains("Removed fake-tab, fake-laptop from the group"),
        "the names the node gave back: {}",
        h.status()
    );
    let rows: Vec<String> =
        h.ui.accessibility().by_role(Role::TreeItem).into_iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert!(!rows.iter().any(|l| l.starts_with("fake-tab") || l.starts_with("fake-laptop")), "{rows:?}");
    assert!(rows.iter().any(|l| l.starts_with("fake-phone")), "{rows:?}");
}

#[test]
fn the_window_keeps_drawing_while_the_node_takes_the_list() {
    let (release, hold) = std::sync::mpsc::channel();
    let Removal { mut h, group, sent, .. } = open_removal("remove-slow", false, Some(hold));
    open_remove_for(&mut h, "fake-tab", group.tab);
    h.type_text(&group.words());
    h.click(Id::new("remove-confirm"));
    // The connector waits; the frames go on and say what is happening.
    let started = Instant::now();
    h.frames(20);
    assert!(started.elapsed() < Duration::from_secs(5), "the frames did not wait for the node");
    h.ui.accessibility().expect(Role::Status, "Removing...");
    assert!(matches!(&h.app.dialog, Some(Dialog::Remove(r)) if r.pending.is_some()));
    assert!(!remove_button(&h).1, "no second removal while one runs");
    // The field was emptied when the removal started.
    assert_eq!(
        h.ui.accessibility().expect(Role::PasswordInput, "Recovery code").description(),
        Some("0 of 12 words recognized.")
    );
    release.send(()).unwrap();
    h.wait("the removal", 10, |h| h.app.dialog.is_none());
    assert_eq!(sent.lock().unwrap().len(), 1);
}

#[test]
fn the_remove_dialog_warns_only_when_this_device_has_not_heard_the_group_for_a_week() {
    let Removal { mut h, group, .. } = open_removal("remove-stale", false, None);
    let now = taco_app::identity::unix_now();
    group.device.identity().mark_seen(now - 60).unwrap();
    open_remove_for(&mut h, "fake-tab", group.tab);
    assert!(!tree_texts(&h).iter().any(|t| t.contains("A list signed now")), "heard a minute ago: no warning");
    h.click(Id::new("session-close"));

    group.device.identity().mark_seen(now - 8 * 24 * 3600).unwrap();
    h.command("group.remove");
    let warning = tree_texts(&h)
        .into_iter()
        .find(|t| t.starts_with("This device last heard the group on "))
        .expect("the warning with the date");
    assert!(warning.ends_with("A list signed now may miss devices added elsewhere since."), "{warning}");
}

#[test]
fn a_failed_removal_keeps_the_dialog_with_the_reason_as_a_status() {
    let Removal { mut h, group, sent, .. } = open_removal("remove-fails", true, None);
    let closes = close_buttons(&h);
    open_remove_for(&mut h, "fake-tab", group.tab);
    h.type_text(&group.words());
    h.click(Id::new("remove-confirm"));
    h.wait("the failure", 10, |h| matches!(&h.app.dialog, Some(Dialog::Remove(r)) if r.error.is_some()));
    h.frames(2);
    h.ui.accessibility().expect(Role::Status, "Removing failed: group.state is read-only");
    assert_eq!(remove_button(&h), ("Remove 2 devices".to_owned(), false), "the code has to be typed again");
    audit_dialog(&h, "the failed removal", closes);
    assert!(sent.lock().unwrap().is_empty());
}

#[test]
fn a_pair_dialog_that_cannot_start_says_why_in_the_tree_and_has_one_close() {
    let device = plain_device("pair-fails");
    device.identity().create_group("this-one").unwrap();
    let (mut h, _folder) = open_plain(&device);
    h.app.set_pair_starter(Arc::new(|_, _| Err(std::io::Error::other("no address to listen on"))));
    let closes = close_buttons(&h);
    h.command("device.pair");
    h.wait("the pairing to fail", 10, |h| matches!(&h.app.dialog, Some(Dialog::Pair(p)) if p.host.ready().is_none() && !matches!(p.host, taco_app::PairState::Preparing(_))));
    h.frames(2);
    let t = h.ui.accessibility();
    t.expect(Role::Dialog, "Pair a device");
    t.expect(Role::Status, "Cannot start pairing: no address to listen on");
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
