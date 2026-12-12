//! The tray without an operating system: which node runs, what the menu says and what each
//! command does. The system under it is two small traits, [`Os`] (dialogs, clipboard, opening a
//! file, the login entry, the window of "Pair a device") and [`Backend`] (the tray icon with its
//! menu and the events from it). Windows implements them in `win.rs`, Linux in `linux.rs`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use taco_node_runner::cli::{self, Args};
use taco_node_runner::ipc::{Hub, IpcServer, LeaveRequest, Services};
use taco_node_runner::log::Logger;
use taco_node_runner::node::{Node, leave_group};

use crate::autostart::{self, AutostartStore};
use crate::menu::{self, Command, Entry, Flags};
use crate::pairing;
use crate::paths::{self, MACHINE_TEMPLATE};
use crate::view;

/// The title of the boxes the tray shows.
pub const TITLE: &str = "Taco node";

/// What the operating system provides. Every method may be called from any thread.
pub trait Os: Send + Sync {
    /// An error with nowhere else to go (the tray has no console).
    fn error(&self, text: &str);
    /// A message that needs no answer.
    fn info(&self, title: &str, text: &str);
    /// A question with Yes and No; true for Yes.
    fn ask(&self, title: &str, text: &str) -> bool;
    fn clipboard_get(&self) -> Option<String>;
    /// Opens a text file in the editor the system prefers.
    fn open_file(&self, path: &Path) -> Result<(), String>;
    fn open_folder(&self, path: &Path) -> Result<(), String>;
    /// One tray per group directory; false if another process holds the name.
    fn first_instance(&self, group_dir: &Path) -> bool;
    /// The command that starts this program at login, for `exe` and the arguments the user gave.
    fn login_command(&self, exe: &Path, args: &[String]) -> String;
    /// Where that command is kept.
    fn login_store(&self) -> Box<dyn AutostartStore>;
    /// Pairs a device: starts the listener for a code of the group in `dir`, shows the code in a window and
    /// returns when the window is closed (the listener stops with it).
    fn pair_a_device(&self, dir: &Path, log: &Logger);
}

/// What a click or the system asked for since the last call.
#[derive(Default)]
pub struct Pump {
    pub commands: Vec<Command>,
    /// The tray was asked to end by the system (not by the menu).
    pub quit: bool,
}

/// The tray icon and its menu.
pub trait Backend {
    /// Shows the tooltip and the entries. Called about once a second; a backend rebuilds its menu
    /// only when the entries differ from the last call.
    fn show(&mut self, tooltip: &str, entries: &[Entry]);
    /// Waits up to `timeout` for events and returns what happened.
    fn pump(&mut self, timeout: Duration) -> Pump;
}

pub enum Ended {
    Exit(ExitCode),
    /// The tray icon could not be made (the text says why); nothing was started.
    NoTray(String),
}

/// The node, or why it is not running: `Err(None)` while this device has no group, which is how a
/// fresh install starts at login; the tray then waits in the menu instead of a message box.
type Started = Result<Node, Option<String>>;

/// What the editor is told while the node does not run for lack of a group.
const NO_GROUP: &str = "this device is not in a group yet";

pub fn run(os: Arc<dyn Os>, make_backend: impl FnOnce(&Logger) -> Result<Box<dyn Backend>, String>) -> Ended {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("run") {
        args.remove(0);
    }
    // What the login entry starts again: the arguments as the user gave them.
    let login_args = args.clone();
    if !args.iter().any(|a| a == "--group-dir")
        && let Some(dir) = paths::default_group_dir()
    {
        args.extend(["--group-dir".to_owned(), dir.to_string_lossy().into_owned()]);
    }
    args.insert(0, "run".to_owned());
    let parsed: Args = match cli::parse(args) {
        Ok(a) => a,
        Err(e) => {
            os.error(&format!("The arguments are wrong: {e}"));
            return Ended::Exit(ExitCode::from(2));
        }
    };
    let dir = match parsed.group_dir() {
        Ok(g) => g,
        Err(e) => {
            os.error(&format!("No group directory: {e}"));
            return Ended::Exit(ExitCode::from(2));
        }
    };
    let group_dir: PathBuf = dir.path().to_owned();
    if !os.first_instance(&group_dir) {
        return Ended::Exit(ExitCode::SUCCESS);
    }

    let log = match Logger::file(&group_dir.join("node.log")) {
        Ok(l) => l,
        Err(e) => {
            os.error(&format!("Cannot write the log in {}: {e}", group_dir.display()));
            return Ended::Exit(ExitCode::FAILURE);
        }
    };
    log.say("tray: starting");
    let mut backend = match make_backend(&log) {
        Ok(b) => b,
        Err(e) => {
            log.say(format!("tray: no tray icon: {e}"));
            return Ended::NoTray(e);
        }
    };

    let start = || -> Started {
        if !group_dir.join("device.key").exists() || !group_dir.join("group.state").exists() {
            return Err(None);
        }
        let mut config = cli::run_config(&parsed).map_err(Some)?;
        config.log = log.clone();
        config.output = Arc::new(|_| {});
        Node::start(config).map_err(|e| Some(e.to_string()))
    };
    let say_start = |node: &Started| match node {
        Ok(_) => log.say("tray: the node started"),
        Err(None) => log.say("tray: no group on this device yet"),
        Err(Some(e)) => log.say(format!("tray: the node did not start: {e}")),
    };
    // The local link of the editor: it answers whether or not the node runs, so the editor can tell a
    // tray that is there from one that is not, and why there is no group.
    let hub = Hub::new(NO_GROUP);
    let server = match IpcServer::start(&group_dir, hub.clone()) {
        Ok(s) => Some(s),
        Err(e) => {
            log.say(format!("tray: the local link for the editor did not start: {e}"));
            None
        }
    };
    let machine_path = dir.machine_settings_path();
    let mut node = start();
    say_start(&node);
    sync_hub(&hub, &node);
    let pairing_active = Arc::new(AtomicBool::new(false));
    let mut state_stamp = state_stamp_of(&group_dir);

    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("taco-tray"));
    let login_command = os.login_command(&exe, &login_args);
    let mut login_store = os.login_store();
    let mut login_on = autostart::is_on(login_store.as_ref(), &login_command);
    let mut paused = false;

    let log_path = group_dir.join("node.log");
    let mut refresh = true;
    let mut last_refresh = Instant::now();
    let mut stopped_said = false;
    // The first pass does not wait for events: the menu is filled at once.
    let mut wait = Duration::ZERO;
    'outer: loop {
        let pump = backend.pump(wait);
        wait = Duration::from_millis(250);
        if pump.quit || hub.shutdown_requested() {
            break;
        }
        // Someone wants this device out of its group: the person in the menu (`Some(None)`) or the
        // editor over the local link (`Some(Some(request))`, which waits for the answer).
        let mut leave_now: Option<Option<LeaveRequest>> = None;
        let mut want_start = false;
        for command in pump.commands {
            refresh = true;
            match command {
                Command::Quit => break 'outer,
                Command::Action if node.is_err() => {
                    if matches!(node, Err(None)) {
                        // The window shows the recovery code and creates the group once the person
                        // wrote it down; the node starts when group.state appears (below).
                        show_code_window(&os, group_dir.clone(), log.clone(), pairing_active.clone());
                        continue;
                    }
                    want_start = true;
                }
                Command::Action => {}
                Command::NewWindow => {
                    let started =
                        std::env::current_exe().map_err(|e| e.to_string()).and_then(|exe| crate::editor::start(&exe));
                    if let Err(e) = started {
                        log.say(format!("tray: no new editor window: {e}"));
                        os.error(&format!("Cannot start Taco: {e}"));
                    }
                }
                Command::Pair => show_pairing(&os, group_dir.clone(), log.clone(), pairing_active.clone()),
                Command::Join => join_from_clipboard(&os, group_dir.clone(), log.clone()),
                Command::Leave => {
                    if matches!(node, Err(None)) {
                        os.info("Taco: leave the group", "This device is not in a group.");
                    } else if os.ask("Taco: leave the group", &pairing::leave_text()) {
                        leave_now = Some(None);
                    }
                }
                Command::Pause => {
                    if let Ok(n) = &node {
                        paused = !paused;
                        n.set_paused(paused);
                    }
                }
                Command::Login => {
                    let want = !login_on;
                    match autostart::set(login_store.as_mut(), &login_command, want) {
                        Ok(on) => {
                            login_on = on;
                            log.say(format!("tray: start at login {}", if on { "on" } else { "off" }));
                        }
                        Err(e) => {
                            log.say(format!("tray: start at login: {e}"));
                            os.error(&format!("Start at login did not change: {e}"));
                        }
                    }
                }
                Command::Exclusions => {
                    if !machine_path.exists() {
                        let _ = std::fs::write(&machine_path, MACHINE_TEMPLATE);
                    }
                    open(&*os, &machine_path);
                }
                Command::Dir => {
                    if let Err(e) = os.open_folder(&group_dir) {
                        os.error(&format!("Cannot open {}: {e}", group_dir.display()));
                    }
                }
                Command::Log => open(&*os, &log_path),
            }
        }
        if leave_now.is_none() {
            leave_now = hub.take_leave().map(Some);
        }
        if let Some(request) = leave_now {
            let old = std::mem::replace(&mut node, Err(None));
            let answer = leave_group(&group_dir, old.ok());
            match &answer {
                Ok(()) => log.say("tray: this device left its group (the device key stays)"),
                Err(e) => {
                    log.say(format!("tray: leaving the group failed: {e}"));
                    if request.is_none() {
                        os.error(&format!("Leaving the group failed: {e}"));
                    }
                    // The membership files are still there: the node runs again.
                    node = start();
                    say_start(&node);
                }
            }
            sync_hub(&hub, &node);
            paused = false;
            // What the removal did to `group.state` is not a group that appeared.
            state_stamp = state_stamp_of(&group_dir);
            stopped_said = false;
            refresh = true;
            if let Some(request) = request {
                request.answer(answer);
            }
        }
        // A group that appeared on disk (the editor paired this device, or this one joined) starts the node.
        if node.is_err() {
            let stamp = state_stamp_of(&group_dir);
            if stamp != state_stamp {
                state_stamp = stamp;
                want_start |= stamp.is_some() && group_dir.join("device.key").exists();
            }
        }
        if want_start && node.is_err() {
            node = start();
            say_start(&node);
            sync_hub(&hub, &node);
            if node.is_ok() {
                stopped_said = false;
                paused = false;
            }
            refresh = true;
        }
        if refresh || last_refresh.elapsed() >= Duration::from_millis(1000) {
            refresh = false;
            last_refresh = Instant::now();
            let model = match &node {
                Ok(n) => {
                    let mut model = view::describe(&n.status());
                    if n.is_finished() {
                        hub.withdraw("the node of this device has stopped");
                        model.tooltip = "Taco node has stopped, see the log".to_owned();
                        model.info.insert(0, "The node has stopped: see the log".to_owned());
                        if !stopped_said {
                            stopped_said = true;
                            log.say("tray: the node thread ended");
                        }
                    }
                    model
                }
                Err(why) => view::not_running(why.as_deref()),
            };
            let (info, tooltip) = (model.info, model.tooltip);
            let flags = Flags {
                action: node.is_err().then(|| action_text(&node)),
                running: node.is_ok(),
                paused: node.is_ok() && paused,
                login: login_on,
            };
            backend.show(&tooltip, &menu::entries(&info, &flags));
        }
    }
    log.say("tray: quitting");
    hub.withdraw("the tray is quitting");
    drop(server);
    drop(backend);
    if let Ok(n) = node
        && let Err(e) = n.stop()
    {
        log.say(format!("tray: the node ended with an error: {e}"));
    }
    Ended::Exit(ExitCode::SUCCESS)
}

fn open(os: &dyn Os, path: &Path) {
    if let Err(e) = os.open_file(path) {
        os.error(&format!("Cannot open {}: {e}", path.display()));
    }
}

fn device_name() -> String {
    taco_pair::naming::device_name()
}

/// "Pair a device": shows the QR code and the code for another device in a window of its own, on a
/// thread of its own so that the tray keeps running while the window is open. The listener lives as
/// long as the window and the code.
fn show_pairing(os: &Arc<dyn Os>, dir: PathBuf, log: Logger, active: Arc<AtomicBool>) {
    if active.swap(true, Ordering::SeqCst) {
        os.info("Taco: pair a device", "A pairing code is shown already. Close its window first.");
        return;
    }
    let os = os.clone();
    let on_thread = os.clone();
    let spawned = std::thread::Builder::new().name("taco-pairing".into()).spawn({
        let active = active.clone();
        move || {
            let os = on_thread;
            os.pair_a_device(&dir, &log);
            active.store(false, Ordering::SeqCst);
        }
    });
    if spawned.is_err() {
        active.store(false, Ordering::SeqCst);
        os.error("The pairing could not start a thread.");
    }
}

/// "Create a group on this device": the window of the recovery code, on a thread of its own so that
/// the menu stays live. It shares the flag of the pairing window: one window of the group at a time.
fn show_code_window(os: &Arc<dyn Os>, dir: PathBuf, log: Logger, active: Arc<AtomicBool>) {
    if active.swap(true, Ordering::SeqCst) {
        os.info("Taco: create a group", "A window of the group is open already. Close it first.");
        return;
    }
    let spawned = std::thread::Builder::new().name("taco-code-window".into()).spawn({
        let active = active.clone();
        move || {
            if !crate::codekit::run_in_process(&dir, &log) {
                log.say("tray: the window of the recovery code closed without a group");
            }
            active.store(false, Ordering::SeqCst);
        }
    });
    if spawned.is_err() {
        active.store(false, Ordering::SeqCst);
        os.error("The window of the recovery code could not start a thread.");
    }
}

/// "Join a group": the code of another device is on the clipboard; the tray asks once and joins.
fn join_from_clipboard(os: &Arc<dyn Os>, dir: PathBuf, log: Logger) {
    let Some(code) = os.clipboard_get().as_deref().and_then(pairing::code_in) else {
        os.info(
            "Taco: join a group",
            "The clipboard holds no pairing code. On a device of the group choose Pair a device (the code is copied), \
             then choose Join a group here again.",
        );
        return;
    };
    let os = os.clone();
    let _ = std::thread::Builder::new().name("taco-join".into()).spawn(move || {
        if !os.ask("Taco: join a group", "Join the group of the pairing code on the clipboard with this device?") {
            return;
        }
        match pairing::join_group(&dir, &code, &device_name()) {
            Ok(members) => {
                log.say(format!("tray: joined a group; it has {members} devices now"));
                os.info("Taco: join a group", &format!("Joined the group. It has {members} devices now."));
            }
            Err(e) => {
                log.say(format!("tray: joining a group failed: {e}"));
                os.error(&format!("Joining the group failed: {e}"));
            }
        }
    });
}

/// The menu command while the node is not running.
fn action_text(node: &Started) -> &'static str {
    match node {
        Err(None) => "Create a group on this device",
        _ => "Start the node again",
    }
}

/// Tells the local link what the node is: its connectors while it runs, the reason when it does not.
fn sync_hub(hub: &Hub, node: &Started) {
    match node {
        Ok(n) => hub.serve(Services::of(n)),
        Err(None) => hub.withdraw(NO_GROUP),
        Err(Some(why)) => hub.withdraw(&format!("the node of this device did not start: {why}")),
    }
}

/// The size and time of `group.state`, or `None` while there is no such file.
fn state_stamp_of(dir: &Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = std::fs::metadata(dir.join("group.state")).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}
