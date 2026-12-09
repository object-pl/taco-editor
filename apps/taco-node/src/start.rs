//! Starting the node process of this device on behalf of an editor.
//!
//! On a desktop the node is the tray process (`taco-tray`, a node on Windows with a notification
//! icon; on Linux the same program or `taco-node run` without one). The editor does not host a
//! node: [`ensure`] looks whether the process answers on its local link ([`crate::ipc`]) and, if it
//! does not, starts the program and waits for it for a bounded time. Where the program is comes
//! from [`locate`]: an override in the environment, a program next to the editor (a build in
//! `target/`), the package folder that the installer's state file names, and the value the
//! installer wrote for the start at login.
//!
//! Everything that touches the system is behind a value or a trait ([`Sources`], [`Launcher`]), so
//! the decision (running, started, not installed, failed) is tested with fakes.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The environment variable that names the program to start, for a build that is not installed.
pub const PROGRAM_ENV: &str = "TACO_TRAY_EXE";

/// File written by the editor in the group directory with the PID of the node process it started,
/// so a newer build of the editor knows it owns that process and may safely restart it on version mismatch.
pub const OWNED_PID_FILE: &str = "editor-owned.pid";

/// Records that the editor started the local node process `pid`.
pub fn write_owned_pid(dir: &Path, pid: u32) {
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(dir.join(OWNED_PID_FILE), pid.to_string());
}

/// Returns `true` when `dir/editor-owned.pid` records `pid` as started by the editor.
pub fn is_owned_pid(dir: &Path, pid: u32) -> bool {
    std::fs::read_to_string(dir.join(OWNED_PID_FILE))
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .is_some_and(|saved| saved == pid)
}

/// Stops an editor-owned local node process: asks for a clean IPC shutdown first, then falls back
/// to terminating `pid` if an older node does not understand `Op::Shutdown`.
pub fn stop_owned_node(dir: &Path, pid: u32) {
    use crate::ipc::{ENDPOINT_FILE, Endpoint, ProbeStatus, probe_status, request_shutdown};
    let _ = request_shutdown(dir);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if probe_status(dir) == ProbeStatus::Unreachable {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    terminate_pid(pid);
    let kill_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < kill_deadline {
        if probe_status(dir) == ProbeStatus::Unreachable {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if Endpoint::read(dir).is_ok_and(|e| e.pid == pid) && probe_status(dir) == ProbeStatus::Unreachable {
        let _ = std::fs::remove_file(dir.join(ENDPOINT_FILE));
    }
}

#[cfg(unix)]
fn terminate_pid(pid: u32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let Ok(raw) = i32::try_from(pid) else { return };
    if raw <= 1 {
        return;
    }
    // SAFETY: sending SIGTERM to an owned child/detached node process recorded by this editor.
    let _ = unsafe { kill(raw, 15) };
    std::thread::sleep(Duration::from_millis(400));
    // SAFETY: follow-up SIGKILL if the stale process ignored SIGTERM (harmless ESRCH if already exited).
    let _ = unsafe { kill(raw, 9) };
}

#[cfg(windows)]
fn terminate_pid(pid: u32) {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .status();
}

#[cfg(not(any(unix, windows)))]
fn terminate_pid(_pid: u32) {}

/// The names the node program has on this system, the first found wins.
pub fn program_names() -> &'static [&'static str] {
    if cfg!(windows) { &["taco-tray.exe"] } else { &["taco-tray", "taco-node"] }
}

/// Where the program may be, as plain values.
#[derive(Clone, Debug, Default)]
pub struct Sources {
    /// `TACO_TRAY_EXE`.
    pub env_override: Option<PathBuf>,
    /// The program that asks (the editor): a node program next to it is the one of its build.
    pub own_exe: Option<PathBuf>,
    /// Install folders of the installer, each with a `state.json` and a `packages` folder.
    pub roots: Vec<PathBuf>,
    /// The command line the installer wrote for the start at login (the `TacoNode` value of the
    /// `Run` key); empty where there is none.
    pub login_command: Option<String>,
}

impl Sources {
    /// The real system's values.
    pub fn detect() -> Sources {
        let own_exe = std::env::current_exe().ok();
        let mut roots = Vec::new();
        // An editor started from the install folder knows its root: <root>/packages/taco-editor/<version>/taco.
        if let Some(root) = own_exe.as_deref().and_then(|e| e.ancestors().nth(4)) {
            roots.push(root.to_owned());
        }
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        if cfg!(windows) {
            roots.extend(var("LOCALAPPDATA").map(|d| d.join("Programs").join("Taco")));
        } else {
            let data = var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local").join("share")));
            roots.extend(data.map(|d| d.join("taco")));
        }
        Sources { env_override: var(PROGRAM_ENV), own_exe, roots, login_command: login_command() }
    }
}

/// The program of a command line as the `Run` key holds it: quoted, or a path that ends in `.exe`.
pub fn program_of_command(command: &str) -> Option<PathBuf> {
    let command = command.trim();
    if let Some(rest) = command.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some(PathBuf::from(&rest[..end]));
    }
    let lower = command.to_lowercase();
    let end = lower.find(".exe").map(|i| i + 4).unwrap_or_else(|| command.find(' ').unwrap_or(command.len()));
    (end > 0).then(|| PathBuf::from(&command[..end]))
}

/// The version of a package that `state.json` calls current.
fn current_version(state: &str, package: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(state).ok()?;
    v.pointer(&format!("/packages/{package}/current/version"))?.as_str().map(str::to_owned)
}

/// The node program, if there is one. `is_file` and `read` stand for the file system.
pub fn locate(
    src: &Sources,
    is_file: &dyn Fn(&Path) -> bool,
    read: &dyn Fn(&Path) -> Option<String>,
) -> Option<PathBuf> {
    if let Some(p) = src.env_override.as_ref().filter(|p| is_file(p)) {
        return Some(p.clone());
    }
    // An editor of the install starts the program from `<root>/stable`: the installer keeps the current
    // version's program there, at a path that no update changes, so that what the firewall allowed once
    // (inbound traffic to the program, by its path) stays allowed.
    if let Some(own) = src.own_exe.as_deref() {
        for root in src.roots.iter().filter(|r| own.starts_with(r.join("packages"))) {
            for name in program_names() {
                let p = root.join("stable").join(name);
                if is_file(&p) {
                    return Some(p);
                }
            }
        }
    }
    if let Some(dir) = src.own_exe.as_deref().and_then(Path::parent) {
        for name in program_names() {
            let p = dir.join(name);
            if is_file(&p) {
                return Some(p);
            }
        }
    }
    for root in &src.roots {
        let Some(version) = read(&root.join("state.json")).and_then(|s| current_version(&s, "taco-node")) else {
            continue;
        };
        for name in program_names() {
            let p = root.join("packages").join("taco-node").join(&version).join(name);
            if is_file(&p) {
                return Some(p);
            }
        }
    }
    src.login_command.as_deref().and_then(program_of_command).filter(|p| is_file(p))
}

/// [`locate`] on the real file system.
pub fn locate_here() -> Option<PathBuf> {
    locate(&Sources::detect(), &|p| p.is_file(), &|p| std::fs::read_to_string(p).ok())
}

#[cfg(windows)]
fn login_command() -> Option<String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, REG_SZ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };

    let wide = |t: &str| -> Vec<u16> { OsStr::new(t).encode_wide().chain(std::iter::once(0)).collect() };
    let key_name = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let value_name = wide("TacoNode");
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: plain calls of the registry API with buffers that live through the call.
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, key_name.as_ptr(), 0, KEY_READ, &mut key) != ERROR_SUCCESS {
            return None;
        }
        let (mut size, mut kind) = (0u32, 0u32);
        let first =
            RegQueryValueExW(key, value_name.as_ptr(), std::ptr::null(), &mut kind, std::ptr::null_mut(), &mut size);
        let value = if first != ERROR_SUCCESS || kind != REG_SZ || size < 2 {
            None
        } else {
            let mut buf = vec![0u16; (size as usize).div_ceil(2)];
            let second = RegQueryValueExW(
                key,
                value_name.as_ptr(),
                std::ptr::null(),
                &mut kind,
                buf.as_mut_ptr().cast(),
                &mut size,
            );
            (second == ERROR_SUCCESS).then(|| {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                String::from_utf16_lossy(&buf[..len])
            })
        };
        RegCloseKey(key);
        value
    }
}

#[cfg(not(windows))]
fn login_command() -> Option<String> {
    None
}

/// Starts the node program.
pub trait Launcher {
    /// Starts `exe` for the group directory `dir` and returns without waiting for it to end.
    fn launch(&self, exe: &Path, dir: &Path) -> io::Result<()>;
}

/// The arguments the node program is started with: its group directory (the editor and the node must
/// share one) and the wish to wait for a group, so that pairing from the editor can create it.
pub fn launch_args(dir: &Path) -> Vec<std::ffi::OsString> {
    vec!["run".into(), "--group-dir".into(), dir.as_os_str().to_owned(), "--wait-for-group".into()]
}

/// Starts the program as a process of its own that outlives the editor: no console, no window of
/// its own on Windows beyond the tray icon, no standard handles of the editor.
pub struct SystemLauncher;

impl Launcher for SystemLauncher {
    fn launch(&self, exe: &Path, dir: &Path) -> io::Result<()> {
        use std::process::{Command, Stdio};
        let mut command = Command::new(exe);
        command.args(launch_args(dir));
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
            command.creation_flags(0x0000_0008 | 0x0000_0200 | 0x0800_0000);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        // The child is not waited for; the editor ends without it.
        let child = command.spawn()?;
        write_owned_pid(dir, child.id());
        Ok(())
    }
}

/// How the editor found the node process of this device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It was running and answers.
    Running,
    /// It was not running; the editor started it and it answers now.
    Started,
    /// The node package is not installed (no program was found).
    NotInstalled,
    /// A node process not owned by the editor is running an incompatible version.
    VersionMismatch { node: String, editor: String },
    /// The program was found but could not be started, or did not answer in time.
    Failed(String),
}

impl Outcome {
    pub fn is_up(&self) -> bool {
        matches!(self, Outcome::Running | Outcome::Started)
    }

    /// One sentence for the Group panel, or `None` when all is well.
    pub fn note(&self) -> Option<String> {
        match self {
            Outcome::Running | Outcome::Started => None,
            Outcome::NotInstalled => Some(
                "The Taco node is not installed on this device, so the editor runs without a group. \
                 Install the taco-node package with the Taco installer."
                    .to_owned(),
            ),
            Outcome::VersionMismatch { node, editor } => {
                Some(format!("The Taco node on this machine is version {node}, the editor is {editor}; restart Taco"))
            }
            Outcome::Failed(why) => Some(format!("The Taco node of this device could not be started: {why}")),
        }
    }
}

/// How long to wait for a started program, and how often to look.
#[derive(Clone, Copy, Debug)]
pub struct Wait {
    pub total: Duration,
    pub poll: Duration,
}

impl Default for Wait {
    fn default() -> Self {
        Wait { total: Duration::from_secs(5), poll: Duration::from_millis(100) }
    }
}

/// Makes sure the node process answers. `reachable` asks it ([`crate::ipc::probe`]), `locate` finds
/// the program, `launcher` starts it. Blocks for at most `wait.total` after a start.
pub fn ensure(
    dir: &Path,
    reachable: &dyn Fn() -> bool,
    locate: &dyn Fn() -> Option<PathBuf>,
    launcher: &dyn Launcher,
    wait: Wait,
) -> Outcome {
    if reachable() {
        return Outcome::Running;
    }
    let Some(exe) = locate() else { return Outcome::NotInstalled };
    if let Err(e) = launcher.launch(&exe, dir) {
        return Outcome::Failed(format!("{}: {e}", exe.display()));
    }
    let deadline = Instant::now() + wait.total;
    loop {
        if reachable() {
            return Outcome::Started;
        }
        if Instant::now() >= deadline {
            return Outcome::Failed(format!(
                "{} did not answer within {} s; see node.log in {}",
                exe.display(),
                wait.total.as_secs(),
                dir.display()
            ));
        }
        std::thread::sleep(wait.poll);
    }
}

/// Like [`ensure`], checking the local node's protocol and build version. On mismatch: restarts
/// the node automatically when the editor owns it (`editor_owned`), otherwise returns
/// [`Outcome::VersionMismatch`] without terminating an externally managed node.
#[allow(clippy::too_many_arguments, reason = "injectable probes and launcher for deterministic unit tests")]
pub fn ensure_compatible(
    dir: &Path,
    probe: &dyn Fn() -> crate::ipc::ProbeStatus,
    stop_owned: &dyn Fn(u32),
    locate: &dyn Fn() -> Option<PathBuf>,
    launcher: &dyn Launcher,
    wait: Wait,
    editor_version: &str,
    editor_protocol: u32,
) -> Outcome {
    use crate::ipc::{ProbeStatus, format_version_label};
    match probe() {
        ProbeStatus::Compatible => return Outcome::Running,
        ProbeStatus::Mismatch { pid, node_protocol, node_version, editor_owned } => {
            let node_label = format_version_label(node_version.as_deref(), node_protocol);
            let editor_label = format_version_label(Some(editor_version), editor_protocol);
            if !editor_owned {
                return Outcome::VersionMismatch { node: node_label, editor: editor_label };
            }
            stop_owned(pid);
            let stop_deadline = Instant::now() + wait.total;
            while probe() != ProbeStatus::Unreachable {
                if Instant::now() >= stop_deadline {
                    return Outcome::VersionMismatch { node: node_label, editor: editor_label };
                }
                std::thread::sleep(wait.poll);
            }
        }
        ProbeStatus::Unreachable => {}
    }
    let Some(exe) = locate() else { return Outcome::NotInstalled };
    if let Err(e) = launcher.launch(&exe, dir) {
        return Outcome::Failed(format!("{}: {e}", exe.display()));
    }
    let deadline = Instant::now() + wait.total;
    loop {
        match probe() {
            ProbeStatus::Compatible => return Outcome::Started,
            ProbeStatus::Mismatch { node_protocol, node_version, .. } if Instant::now() >= deadline => {
                return Outcome::VersionMismatch {
                    node: format_version_label(node_version.as_deref(), node_protocol),
                    editor: format_version_label(Some(editor_version), editor_protocol),
                };
            }
            _ if Instant::now() >= deadline => {
                return Outcome::Failed(format!(
                    "{} did not answer within {} s; see node.log in {}",
                    exe.display(),
                    wait.total.as_secs(),
                    dir.display()
                ));
            }
            _ => std::thread::sleep(wait.poll),
        }
    }
}

/// Decides when the editor starts the node program again after it went away: one attempt at a time,
/// and not more often than `gap`, so a program that cannot run is not started in a loop.
pub struct Supervisor {
    last: std::sync::Mutex<Option<Instant>>,
    gap: Duration,
}

impl Supervisor {
    pub fn new(gap: Duration) -> Self {
        Supervisor { last: std::sync::Mutex::new(None), gap }
    }

    /// Runs `attempt` unless the node answers (`reachable`), or an attempt was made less than `gap`
    /// ago. Callers that come while an attempt runs wait for it and then find the node answering.
    pub fn revive(&self, reachable: &dyn Fn() -> bool, attempt: &dyn Fn() -> Outcome) -> Option<Outcome> {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if reachable() || last.is_some_and(|t| t.elapsed() < self.gap) {
            return None;
        }
        let outcome = attempt();
        *last = Some(Instant::now());
        Some(outcome)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    fn files(paths: &[&str]) -> BTreeSet<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    fn find(src: &Sources, present: &BTreeSet<PathBuf>, texts: &BTreeMap<PathBuf, String>) -> Option<PathBuf> {
        locate(src, &|p| present.contains(p), &|p| texts.get(p).cloned())
    }

    const STATE: &str =
        r#"{"packages":{"taco-node":{"current":{"version":"1.2.3"}},"taco-editor":{"current":{"version":"9"}}}}"#;

    #[test]
    fn the_override_wins_and_must_exist() {
        let src = Sources { env_override: Some("/dev/tray".into()), ..Sources::default() };
        assert_eq!(find(&src, &files(&["/dev/tray"]), &BTreeMap::new()), Some("/dev/tray".into()));
        assert_eq!(find(&src, &files(&[]), &BTreeMap::new()), None);
    }

    #[test]
    fn a_program_next_to_the_editor_is_the_one_of_its_build() {
        let name = program_names()[0];
        let sibling = format!("/build/{name}");
        let src = Sources { own_exe: Some("/build/taco".into()), ..Sources::default() };
        assert_eq!(find(&src, &files(&[&sibling]), &BTreeMap::new()), Some(sibling.into()));
    }

    #[test]
    fn the_state_file_names_the_package_folder() {
        let name = program_names()[0];
        let program = format!("/root/packages/taco-node/1.2.3/{name}");
        let old = format!("/root/packages/taco-node/1.0.0/{name}");
        let src = Sources { roots: vec!["/nowhere".into(), "/root".into()], ..Sources::default() };
        let texts = BTreeMap::from([(PathBuf::from("/root/state.json"), STATE.to_owned())]);
        assert_eq!(find(&src, &files(&[&program, &old]), &texts), Some(program.clone().into()));
        // The current version's program is missing: the old folder is not used.
        assert_eq!(find(&src, &files(&[&old]), &texts), None);
        // No state file, no guess.
        assert_eq!(find(&src, &files(&[&program]), &BTreeMap::new()), None);
    }

    #[test]
    fn an_installed_editor_starts_the_program_of_the_stable_folder() {
        let name = program_names()[0];
        let stable = format!("/root/stable/{name}");
        let sibling = format!("/root/packages/taco-editor/9/{name}");
        let versioned = format!("/root/packages/taco-node/1.2.3/{name}");
        let texts = BTreeMap::from([(PathBuf::from("/root/state.json"), STATE.to_owned())]);
        let installed = Sources {
            own_exe: Some("/root/packages/taco-editor/9/taco".into()),
            roots: vec!["/root".into()],
            ..Sources::default()
        };
        assert_eq!(find(&installed, &files(&[&stable, &sibling, &versioned]), &texts), Some(stable.clone().into()));
        // Without the stable program the one next to the editor is used, as before.
        assert_eq!(find(&installed, &files(&[&sibling, &versioned]), &texts), Some(sibling.clone().into()));
        // A build outside the install keeps the program of its own build.
        let build = Sources { own_exe: Some("/build/taco".into()), roots: vec!["/root".into()], ..Sources::default() };
        let own = format!("/build/{name}");
        assert_eq!(find(&build, &files(&[&stable, &own]), &texts), Some(own.into()));
    }

    #[test]
    fn the_login_value_is_the_last_resort() {
        let src = Sources {
            login_command: Some(r#""C:\Taco\packages\taco-node\1\taco-tray.exe" --x"#.to_owned()),
            ..Sources::default()
        };
        let found = find(&src, &files(&[r"C:\Taco\packages\taco-node\1\taco-tray.exe"]), &BTreeMap::new());
        assert_eq!(found, Some(PathBuf::from(r"C:\Taco\packages\taco-node\1\taco-tray.exe")));
        assert_eq!(find(&src, &files(&[]), &BTreeMap::new()), None);
    }

    #[test]
    fn a_node_that_went_away_is_started_again_but_not_in_a_loop() {
        let supervisor = Supervisor::new(Duration::from_millis(80));
        let attempts = Cell::new(0);
        let attempt = || {
            attempts.set(attempts.get() + 1);
            Outcome::Failed("cannot run".into())
        };
        assert_eq!(supervisor.revive(&|| true, &attempt), None);
        assert_eq!(attempts.get(), 0);
        assert_eq!(supervisor.revive(&|| false, &attempt), Some(Outcome::Failed("cannot run".into())));
        assert_eq!(supervisor.revive(&|| false, &attempt), None);
        assert_eq!(attempts.get(), 1);
        std::thread::sleep(Duration::from_millis(120));
        assert!(supervisor.revive(&|| false, &attempt).is_some());
        assert_eq!(attempts.get(), 2);
    }

    #[test]
    fn the_program_is_started_for_the_group_directory_of_the_editor_and_waits_for_a_group() {
        let args = launch_args(Path::new("/g/node"));
        assert_eq!(args, ["run", "--group-dir", "/g/node", "--wait-for-group"]);
        // The command line accepts what the editor passes.
        let parsed = crate::cli::parse(args.iter().map(|a| a.to_string_lossy().into_owned()).collect()).unwrap();
        assert_eq!(parsed.get("group-dir"), Some("/g/node"));
        assert!(parsed.switches.iter().any(|s| s == "wait-for-group"));
    }

    #[test]
    fn a_command_line_gives_its_program() {
        assert_eq!(program_of_command(r#""C:\a b\t.exe" run"#), Some(PathBuf::from(r"C:\a b\t.exe")));
        assert_eq!(program_of_command(r"C:\a b\t.exe run"), Some(PathBuf::from(r"C:\a b\t.exe")));
        assert_eq!(program_of_command("/usr/bin/node run"), Some(PathBuf::from("/usr/bin/node")));
        assert_eq!(program_of_command(""), None);
    }

    /// A launcher that records what it was asked and makes the node "answer" after `after` looks.
    struct Fake {
        launched: RefCell<Vec<(PathBuf, PathBuf)>>,
        fail: bool,
    }

    impl Launcher for Fake {
        fn launch(&self, exe: &Path, dir: &Path) -> io::Result<()> {
            self.launched.borrow_mut().push((exe.to_owned(), dir.to_owned()));
            if self.fail { Err(io::Error::other("refused")) } else { Ok(()) }
        }
    }

    fn fake(fail: bool) -> Fake {
        Fake { launched: RefCell::new(Vec::new()), fail }
    }

    const FAST: Wait = Wait { total: Duration::from_millis(60), poll: Duration::from_millis(5) };

    #[test]
    fn a_node_that_answers_is_not_started_again() {
        let launcher = fake(false);
        let out = ensure(Path::new("/g"), &|| true, &|| panic!("not looked for"), &launcher, FAST);
        assert_eq!(out, Outcome::Running);
        assert!(launcher.launched.borrow().is_empty());
        assert!(out.note().is_none());
    }

    #[test]
    fn a_node_that_is_not_running_is_started_and_waited_for() {
        let launcher = fake(false);
        let looks = Cell::new(0);
        let reachable = || {
            looks.set(looks.get() + 1);
            // Down at the first look, up once the program was started and looked at twice.
            looks.get() > 3
        };
        let out = ensure(Path::new("/g"), &reachable, &|| Some("/p/tray".into()), &launcher, FAST);
        assert_eq!(out, Outcome::Started);
        assert_eq!(*launcher.launched.borrow(), vec![(PathBuf::from("/p/tray"), PathBuf::from("/g"))]);
    }

    #[test]
    fn no_program_means_not_installed_and_the_editor_says_so() {
        let launcher = fake(false);
        let out = ensure(Path::new("/g"), &|| false, &|| None, &launcher, FAST);
        assert_eq!(out, Outcome::NotInstalled);
        assert!(launcher.launched.borrow().is_empty());
        assert!(out.note().unwrap().contains("not installed"));
        assert!(!out.is_up());
    }

    #[test]
    fn a_program_that_will_not_start_or_never_answers_is_a_failure_with_a_reason() {
        let out = ensure(Path::new("/g"), &|| false, &|| Some("/p/tray".into()), &fake(true), FAST);
        assert!(matches!(&out, Outcome::Failed(why) if why.contains("refused")), "{out:?}");
        let started = Instant::now();
        let out = ensure(Path::new("/g"), &|| false, &|| Some("/p/tray".into()), &fake(false), FAST);
        assert!(matches!(&out, Outcome::Failed(why) if why.contains("did not answer")), "{out:?}");
        assert!(started.elapsed() < Duration::from_secs(2), "the wait is bounded");
        assert!(out.note().unwrap().contains("could not be started"));
    }

    #[test]
    fn ensure_compatible_restarts_editor_owned_stale_node_and_reports_unowned_mismatch() {
        use crate::ipc::ProbeStatus;

        // 1. Unowned node with older protocol -> reports VersionMismatch and never stops/restarts it.
        let stopped = Cell::new(0u32);
        let launcher = fake(false);
        let out = ensure_compatible(
            Path::new("/g"),
            &|| ProbeStatus::Mismatch {
                pid: 4242,
                node_protocol: 1,
                node_version: Some("0.1.0".into()),
                editor_owned: false,
            },
            &|pid| stopped.set(pid),
            &|| Some("/p/taco-node".into()),
            &launcher,
            FAST,
            "0.2.0",
            2,
        );
        assert_eq!(stopped.get(), 0, "must not stop a node not owned by the editor");
        assert!(launcher.launched.borrow().is_empty());
        assert_eq!(
            out.note().as_deref(),
            Some(
                "The Taco node on this machine is version 0.1.0 (protocol 1), the editor is 0.2.0 (protocol 2); restart Taco"
            )
        );

        // 2. Editor-owned stale node -> stops old PID, launches new binary, waits for Compatible.
        let stage = Cell::new(0u8);
        let stopped_pid = Cell::new(0u32);
        let launcher = fake(false);
        let out = ensure_compatible(
            Path::new("/g"),
            &|| match stage.get() {
                0 => ProbeStatus::Mismatch { pid: 7777, node_protocol: 1, node_version: None, editor_owned: true },
                1 => {
                    stage.set(2);
                    ProbeStatus::Unreachable
                }
                _ => ProbeStatus::Compatible,
            },
            &|pid| {
                stopped_pid.set(pid);
                stage.set(1);
            },
            &|| Some("/p/taco-node".into()),
            &launcher,
            FAST,
            "0.0.0",
            2,
        );
        assert_eq!(stopped_pid.get(), 7777);
        assert_eq!(out, Outcome::Started);
        assert_eq!(*launcher.launched.borrow(), vec![(PathBuf::from("/p/taco-node"), PathBuf::from("/g"))]);
    }
}
