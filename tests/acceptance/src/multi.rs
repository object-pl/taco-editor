//! Scenarios with more than one application instance: a desktop and a tablet that belong to one
//! group, each with its own checkout of one project, its own identity folder and machine
//! settings, and one session remote.
//!
//! The remote is a bare repository behind `git http-backend` (the Python wrapper of the
//! `taco-session` tests), started on a loopback port. The desktop reaches it through a TCP proxy,
//! so a scenario can cut the desktop off the network and restore it. Both devices are
//! [`HeadlessDriver`]s: `I am on the tablet` makes the tablet the device the existing steps act on
//! (and starts its application), so `I open "..." from the file tree`, `I type "..."` and every
//! assertion work on either device. A device is started when a step first needs it.
//!
//! | Step | Meaning |
//! |------|---------|
//! | `Given the desktop and the tablet belong to one group` | remote, project, group, two devices (not started) |
//! | `Given I am on the desktop` / `the tablet` | acts on that device, starting it |
//! | `Given the desktop has two tabs open, ...` | main.rs with unsaved text, lib.rs with the caret on line 12 |
//! | `When the desktop closes the session` | the desktop's application is closed: last snapshot, release |
//! | `When the tablet takes the session` | starts the tablet, takes the session if another device holds it |
//! | `When the desktop reconnects` | the desktop's network comes back; it learns it was cut off |
//! | `Then within 10 seconds the tablet shows ...` | the same tabs, the unsaved text and the caret |
//! | `Given the desktop holds the session and is cut off ...` | unsaved work pushed, then more typed offline |
//! | `Then the desktop's unsaved work is on a branch ...` | the fork branch on the remote, nothing overwritten |
//! | `Given a buffer has unsaved text and a snapshot was taken` | on the desktop |
//! | `When the app process is killed and started again` | the application stops without any code running |
//! | `Given two devices have the same file open` / `When both save different text` | the tablet took the session |
//! | `Then one text is on the working branch and the other is on a fork branch` | on the remote |

use std::io::{BufRead, BufReader};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cucumber::step::Context;
use futures::future::LocalBoxFuture;
use taco_app::HostPaths;
use taco_app::identity::GroupDir;
use taco_automation::{ActionKind, Target};

use crate::driver::Driver;
use crate::headless::HeadlessDriver;
use crate::project::Project;
use crate::world::TacoWorld;

/// A temporary folder, removed on drop.
struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Temp {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        // Two tests can read the same clock value on Windows; the counter keeps the names apart.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-multi-{tag}-{}-{n}-{k}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temporary folder");
        Temp(dir)
    }
}

impl Drop for Temp {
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
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A bare repository behind `git http-backend`.
struct Remote {
    child: Child,
    bare: PathBuf,
    port: u16,
    _root: Temp,
}

impl Drop for Remote {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Remote {
    fn start() -> Remote {
        let py = ["python3", "python"].into_iter().find(|p| have(p));
        assert!(have("git") && py.is_some(), "multi-device scenarios need git and python3");
        let root = Temp::new("remote");
        let bare = root.0.join("repo.git");
        assert!(
            Command::new("git")
                .args(["init", "--bare", "-q", "--initial-branch=main"])
                .arg(&bare)
                .status()
                .expect("run git")
                .success()
        );
        git(&bare, &["config", "http.receivepack", "true"]);
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/taco-session/tests/support/http_backend.py");
        let mut child = Command::new(py.unwrap())
            .arg(script)
            .arg(&root.0)
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the http-backend wrapper");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).expect("the wrapper's port");
        let port = line.trim().parse().expect("the wrapper prints its port");
        Remote { child, bare, port, _root: root }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/repo.git", self.port)
    }

    fn show(&self, spec: &str) -> Option<String> {
        let out = Command::new("git").arg("--git-dir").arg(&self.bare).args(["show", spec]).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"))
    }

    /// Branches under `refs/heads/fork/`.
    fn forks(&self) -> Vec<String> {
        git(&self.bare, &["for-each-ref", "--format=%(refname)", "refs/heads/fork"])
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The working chain of the session: `refs/taco/<group>/wip/main`.
    fn wip(&self) -> Option<String> {
        git(&self.bare, &["for-each-ref", "--format=%(refname)", "refs/taco"])
            .lines()
            .find(|r| r.ends_with("/wip/main"))
            .map(str::to_owned)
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
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the proxy");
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

/// One device: its checkout, its configuration folder and, once started, its application.
pub struct Device {
    pub name: &'static str,
    driver: Option<HeadlessDriver>,
    checkout: Temp,
    config: Temp,
    /// The way to run tasks on the group, for a device whose application has a node (set before
    /// the application starts).
    pub launcher: Option<std::sync::Arc<dyn taco_node::launch::TaskLauncher>>,
}

impl Device {
    fn new(name: &'static str, remote_url: &str, project: &Path) -> Device {
        let checkout = Temp::new(name);
        std::fs::remove_dir_all(&checkout.0).expect("an empty checkout folder");
        git(project, &["clone", "-q", project.to_str().unwrap(), checkout.0.to_str().unwrap()]);
        let config = Temp::new(&format!("{name}-config"));
        std::fs::write(
            config.0.join("machine.toml"),
            format!("auto_save = false\n[lsp]\nrust = \"off\"\n[session]\nremote = \"{remote_url}\"\n"),
        )
        .expect("machine settings");
        Device { name, driver: None, checkout, config, launcher: None }
    }

    pub(crate) fn identity(&self) -> GroupDir {
        GroupDir::new(self.config.0.join("identity"))
    }

    fn host(&self) -> HostPaths {
        HostPaths {
            group: None,
            machine: Some(self.config.0.join("machine.toml")),
            identity: Some(self.config.0.join("identity")),
        }
    }

    fn start(&mut self) {
        if self.driver.is_none() {
            self.driver = Some(HeadlessDriver::start_with_group(&self.checkout.0, self.host(), self.launcher.clone()));
        }
    }
}

pub struct Multi {
    // The devices go first: closing an application releases its lease on the remote, which has to
    // be there still.
    pub devices: Vec<Device>,
    proxy: Proxy,
    remote: Remote,
    _origin: Temp,
    /// When the desktop closed, for the handover time.
    closed_at: Option<Instant>,
}

impl Multi {
    /// The folder of the device `name` and the session remote its settings name.
    pub(crate) fn device_dir(&self, name: &str) -> std::path::PathBuf {
        self.devices[self.index(name)].checkout.0.clone()
    }

    pub(crate) fn device(&mut self, name: &str) -> &mut Device {
        let i = self.index(name);
        &mut self.devices[i]
    }

    pub fn driver(&mut self, i: usize) -> Option<&mut dyn Driver> {
        self.devices[i].driver.as_mut().map(|d| d as &mut dyn Driver)
    }

    fn index(&self, name: &str) -> usize {
        self.devices.iter().position(|d| d.name == name).unwrap_or_else(|| panic!("no device {name}"))
    }
}

const DESKTOP: &str = "desktop";
const TABLET: &str = "tablet";
/// No line break: the accessibility value of an editor is the line the caret is on.
const UNSAVED: &str = "// unsaved on the desktop";

fn lib_text() -> String {
    (1..=40).map(|i| format!("pub fn f{i}() -> u32 {{ {i} }}\n")).collect()
}

/// A project in the remote's `main`, a group of two devices with a checkout each.
fn setup(w: &mut TacoWorld) {
    let remote = Remote::start();
    let origin = Temp::new("origin");
    git(&origin.0, &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(origin.0.join("src")).unwrap();
    std::fs::write(origin.0.join("README.md"), "# Demo\n\nA small project.\n").unwrap();
    std::fs::write(origin.0.join("src/main.rs"), "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
    std::fs::write(origin.0.join("src/lib.rs"), lib_text()).unwrap();
    git(&origin.0, &["add", "."]);
    git(&origin.0, &["commit", "-q", "-m", "seed"]);
    git(&origin.0, &["push", "-q", &remote.url(), "main"]);
    let proxy = Proxy::start(remote.port);
    let desktop = Device::new(DESKTOP, &proxy.url(), &origin.0);
    let tablet = Device::new(TABLET, &remote.url(), &origin.0);
    desktop.identity().create_group("desktop").expect("a group");
    let tablet_key = tablet.identity().ensure_device().expect("a device key");
    desktop.identity().enroll(tablet_key.id(), "tablet").expect("enroll the tablet");
    std::fs::copy(desktop.identity().path().join("group.state"), tablet.identity().path().join("group.state"))
        .expect("the signed device list");
    w.driver = None;
    w.current_device = None;
    w.multi = Some(Multi { devices: vec![desktop, tablet], proxy, remote, _origin: origin, closed_at: None });
}

pub(crate) fn multi(w: &mut TacoWorld) -> &mut Multi {
    w.multi.as_mut().expect("Given the desktop and the tablet belong to one group")
}

/// Makes `name` the device the steps act on, starting its application.
pub(crate) fn switch(w: &mut TacoWorld, name: &str) {
    let m = multi(w);
    let i = m.index(name);
    m.devices[i].start();
    let dir = m.devices[i].checkout.0.clone();
    w.current_device = Some(i);
    w.project = Some(Project::existing(&dir));
    w.eventually("the file tree to list README.md", |t| t.find("tree item", "README.md").map(|_| ()));
}

fn status_text(t: &taco_automation::TreeSnapshot) -> String {
    t.by_role("status").iter().filter_map(|n| n.value.clone()).collect::<Vec<_>>().join(" ")
}

fn wait_status(w: &mut TacoWorld, secs: u64, what: &str, want: &str) {
    let keep = w.settings.wait;
    w.settings.wait = Duration::from_secs(secs);
    w.eventually(what, |t| status_text(t).contains(want).then_some(()));
    w.settings.wait = keep;
}

/// The desktop or tablet is working when its session is held here.
pub(crate) fn wait_held(w: &mut TacoWorld) {
    w.eventually("the session to be held on this device", |t| {
        let s = status_text(t);
        (s.contains("Session: held") && !s.contains("another device")).then_some(())
    });
}

fn open_file(w: &mut TacoWorld, path: &str) {
    let parts: Vec<&str> = path.split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        let node = w.eventually(&format!("the tree item {part:?}"), |t| t.find("tree item", part).cloned());
        if !last && node.expanded == Some(true) {
            continue;
        }
        w.driver().act(&Target::find("tree item", *part), ActionKind::Click).expect("click the tree item");
    }
}

fn all_pushed(w: &mut TacoWorld) {
    // The status line shows the age of the last snapshot once one reached the remote, and
    // "unpushed" while something waits.
    w.eventually("a snapshot on the remote", |t| {
        let s = status_text(t);
        (s.contains(", snapshot") && !s.contains("unpushed")).then_some(())
    });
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

step!(one_group, |w, a| {
    setup(w);
});

step!(i_am_on, |w, a| {
    switch(w, &a[0]);
});

step!(desktop_two_tabs, |w, a| {
    switch(w, DESKTOP);
    wait_held(w);
    open_file(w, "src/lib.rs");
    open_file(w, "src/main.rs");
    w.driver().text(UNSAVED).expect("type text");
    w.eventually("the tab main.rs", |t| t.find("tab", "main.rs").map(|_| ()));
    w.driver().act(&Target::find("tab", "lib.rs"), ActionKind::Click).expect("click the tab");
    w.driver().act(&Target::find("multiline text input", "src/lib.rs"), ActionKind::Focus).expect("focus the editor");
    w.driver().key("ctrl-home").expect("press keys");
    for _ in 0..11 {
        w.driver().key("down").expect("press keys");
    }
    w.eventually("the caret on line 12", |t| status_text(t).contains("Ln 12,").then_some(()));
    // The snapshot after 1.5 s without typing has gone out.
    all_pushed(w);
});

step!(desktop_closes, |w, a| {
    let m = multi(w);
    let i = m.index(DESKTOP);
    m.closed_at = Some(Instant::now());
    // Closing the application takes the last snapshot and releases the lease.
    m.devices[i].driver = None;
    if w.current_device == Some(i) {
        w.current_device = None;
    }
});

step!(tablet_takes, |w, a| {
    tablet_takes_steps(w);
});

fn tablet_takes_steps(w: &mut TacoWorld) {
    switch(w, TABLET);
    let keep = w.settings.wait;
    w.settings.wait = Duration::from_secs(30);
    let held_elsewhere = w.eventually("the session to open or to be held elsewhere", |t| {
        let s = status_text(t);
        if s.contains("another device") { Some(true) } else { s.contains("Session: held").then_some(false) }
    });
    if held_elsewhere {
        w.driver().act(&Target::find("button", "Take session"), ActionKind::Click).expect("take the session");
        w.eventually("the tablet to hold the session", |t| {
            let s = status_text(t);
            (s.contains("Session: held") && !s.contains("another device")).then_some(())
        });
    }
    w.settings.wait = keep;
}

step!(tablet_shows, |w, a| {
    switch(w, TABLET);
    wait_held(w);
    for tab in ["main.rs", "lib.rs"] {
        w.eventually(&format!("the tab {tab}"), |t| t.find("tab", tab).map(|_| ()));
    }
    w.eventually("exactly two tabs", |t| (t.by_role("tab").len() == 2).then_some(()));
    // The tab that was active on the desktop is the active one here, with the caret where it was.
    w.eventually("the caret on line 12", |t| status_text(t).contains("Ln 12,").then_some(()));
    w.eventually("lib.rs to be the selected tab", |t| {
        t.find("tab", "lib.rs").filter(|n| n.selected == Some(true)).map(|_| ())
    });
    w.driver().act(&Target::find("tab", "main.rs"), ActionKind::Click).expect("click the tab");
    w.eventually("the unsaved text on the tablet", |t| {
        t.find("multiline text input", "src/main.rs")
            .filter(|n| n.value.as_deref().is_some_and(|v| v.contains("// unsaved on the desktop")))
            .map(|_| ())
    });
    let took = multi(w).closed_at.map(|t| t.elapsed());
    if let Some(took) = took {
        eprintln!("handover: the desktop closed, the tablet showed the state {took:?} later");
        assert!(took < Duration::from_secs(10), "the handover took {took:?}");
    }
    // The text was never saved on the tablet either: it is a modified buffer, not a file.
    let on_disk = w.project.as_ref().and_then(|p| p.read("src/main.rs")).unwrap_or_default();
    assert!(!on_disk.contains("unsaved on the desktop"), "the unsaved text must not be on disk: {on_disk:?}");
});

step!(desktop_cut_off, |w, a| {
    switch(w, DESKTOP);
    wait_held(w);
    open_file(w, "src/main.rs");
    w.driver().text("// desktop, before the network went away\n").expect("type text");
    all_pushed(w);
    multi(w).proxy.cut();
    w.driver().text("// desktop, typed offline\n").expect("type text");
    wait_status(w, 40, "the desktop to notice it is offline", "offline");
});

step!(desktop_reconnects, |w, a| {
    multi(w).proxy.restore();
    switch(w, DESKTOP);
    wait_status(w, 60, "the desktop to be cut off and put on a fork branch", "Session: on fork/");
});

step!(fork_has_desktop_work, |w, a| {
    let (remote_forks, fork_text, wip_text) = {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let m = multi(w);
            let forks = m.remote.forks();
            let fork_text = forks.first().and_then(|f| m.remote.show(&format!("{f}:src/main.rs")));
            let wip_text = m.remote.wip().and_then(|r| m.remote.show(&format!("{r}:src/main.rs")));
            if fork_text.is_some() || Instant::now() > deadline {
                break (forks, fork_text, wip_text);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    assert!(
        remote_forks.iter().all(|f| f.starts_with("refs/heads/fork/")) && !remote_forks.is_empty(),
        "no fork branch on the remote: {remote_forks:?}"
    );
    let fork_text = fork_text.expect("the fork branch has main.rs");
    assert!(fork_text.contains("desktop, typed offline"), "the offline work is on the fork: {fork_text}");
    assert!(fork_text.contains("desktop, before the network went away"), "{fork_text}");
    // Nothing overwritten: the working chain still has what the tablet took over, and not the
    // desktop's offline text.
    let wip_text = wip_text.expect("the working chain has main.rs");
    assert!(wip_text.contains("desktop, before the network went away"), "{wip_text}");
    assert!(!wip_text.contains("typed offline"), "the offline text must not be on the working chain: {wip_text}");
});

step!(unsaved_and_snapshot, |w, a| {
    switch(w, DESKTOP);
    wait_held(w);
    open_file(w, "src/main.rs");
    w.driver().text("// unsaved, then the process is killed").expect("type text");
    all_pushed(w);
});

step!(killed_and_started, |w, a| {
    let m = multi(w);
    let i = m.index(DESKTOP);
    // A killed process runs no code: nothing is released and nothing is saved. The application is
    // forgotten, the way the operating system forgets a process; its thread idles on and is
    // cut off by the new instance's lease.
    if let Some(d) = m.devices[i].driver.take() {
        std::mem::forget(d);
    }
    w.current_device = None;
    switch(w, DESKTOP);
});

step!(buffer_has_text, |w, a| {
    wait_held(w);
    w.eventually("the tab main.rs", |t| t.find("tab", "main.rs").map(|_| ()));
    w.eventually("the unsaved text", |t| {
        t.find("multiline text input", "src/main.rs")
            .filter(|n| n.value.as_deref().is_some_and(|v| v.contains("// unsaved, then the process is killed")))
            .map(|_| ())
    });
});

step!(same_file_open, |w, a| {
    switch(w, DESKTOP);
    wait_held(w);
    open_file(w, "README.md");
    // The tablet takes the session: the desktop is not told until its next write.
    tablet_takes_steps(w);
    open_file(w, "README.md");
});

step!(both_save, |w, a| {
    switch(w, TABLET);
    w.driver().text("tablet text ").expect("type text");
    w.driver().key("ctrl-s").expect("save");
    switch(w, DESKTOP);
    w.driver().text("desktop text ").expect("type text");
    w.driver().key("ctrl-s").expect("save");
});

step!(one_on_branch_one_on_fork, |w, a| {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let m = multi(w);
        let forks = m.remote.forks();
        let fork_text = forks.first().and_then(|f| m.remote.show(&format!("{f}:README.md"))).unwrap_or_default();
        let wip_text = m.remote.wip().and_then(|r| m.remote.show(&format!("{r}:README.md"))).unwrap_or_default();
        if fork_text.contains("desktop text") && wip_text.contains("tablet text") {
            assert!(!fork_text.contains("tablet text") && !wip_text.contains("desktop text"));
            return;
        }
        assert!(
            Instant::now() < deadline,
            "expected one text on each branch; fork: {fork_text:?}, working branch: {wip_text:?}, forks: {forks:?}"
        );
        // The desktop's application has to run to push its save.
        w.driver().wait(Duration::from_millis(100));
    }
});

/// The step definitions of the multi-device scenarios, added to the library's collection.
pub fn add(c: cucumber::step::Collection<TacoWorld>) -> cucumber::step::Collection<TacoWorld> {
    use regex::Regex;
    type Run = for<'a> fn(&'a mut TacoWorld, Context) -> LocalBoxFuture<'a, ()>;
    let re = |p: &str| Regex::new(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let q = r#"((?:[^"\\]|\\.)*)"#;
    let _ = q;
    let steps: [(&str, Run); 14] = [
        (r"^the desktop and the tablet belong to one group$", one_group),
        (r"^I am on the (desktop|tablet)$", i_am_on),
        (r"^the desktop has two tabs open, one with unsaved text, and the caret on line 12$", desktop_two_tabs),
        (r"^the desktop closes the session$", desktop_closes),
        (r"^the tablet takes the session$", tablet_takes),
        (
            r"^within 10 seconds the tablet shows the same two tabs, the unsaved text and the caret on line 12$",
            tablet_shows,
        ),
        (r"^the desktop holds the session and is cut off from the network$", desktop_cut_off),
        (r"^the desktop reconnects$", desktop_reconnects),
        (
            r#"^the desktop's unsaved work is on a branch named "fork/" and nothing was overwritten$"#,
            fork_has_desktop_work,
        ),
        (r"^a buffer has unsaved text and a snapshot was taken$", unsaved_and_snapshot),
        (r"^the app process is killed and started again$", killed_and_started),
        (r"^the buffer opens with the unsaved text$", buffer_has_text),
        (r"^two devices have the same file open$", same_file_open),
        (r"^both save different text$", both_save),
    ];
    let mut c = c;
    for (pattern, run) in steps {
        c = c.given(None, re(pattern), run).when(None, re(pattern), run).then(None, re(pattern), run);
    }
    c.then(
        None,
        re(r"^one text is on the working branch and the other is on a fork branch$"),
        one_on_branch_one_on_fork as Run,
    )
}
