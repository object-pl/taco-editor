//! The Windows side: one instance per group directory, the tray icon with its menu, the message
//! loop, the per-user `Run` key and the message box for errors that have nowhere else to go.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use taco_node_runner::cli::{self, Args};
use taco_node_runner::ipc::{Hub, IpcServer, LeaveRequest, Services};
use taco_node_runner::log::Logger;
use taco_node_runner::node::{Node, leave_group};
use taco_pair::identity::GroupDir as PairDir;
use taco_pair::pair;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};
use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GetLastError};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, MSG, MessageBoxW,
    MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage, WM_QUIT,
};

use crate::autostart::{self, AutostartStore};
use crate::icon;
use crate::pairing;
use crate::paths::{self, MACHINE_TEMPLATE};
use crate::view::{self, MenuModel};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "TacoNode";

pub(crate) fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain(std::iter::once(0)).collect()
}

/// A message box: the tray has no console and no window for an error to appear in.
fn message(title: &str, text: &str) {
    let (title, text) = (wide(title), wide(text));
    unsafe {
        MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
    }
}

/// The second implementation of [`AutostartStore`]: the `Run` key of the current user.
struct RegistryRun;

impl RegistryRun {
    fn open(write: bool) -> Option<HKEY> {
        let key = wide(RUN_KEY);
        let mut handle: HKEY = std::ptr::null_mut();
        let access = if write { KEY_READ | KEY_SET_VALUE } else { KEY_READ };
        let status = unsafe {
            if write {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    0,
                    std::ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    access,
                    std::ptr::null(),
                    &mut handle,
                    std::ptr::null_mut(),
                )
            } else {
                RegOpenKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, access, &mut handle)
            }
        };
        (status == ERROR_SUCCESS).then_some(handle)
    }
}

impl AutostartStore for RegistryRun {
    fn get(&self) -> Option<String> {
        let key = Self::open(false)?;
        let name = wide(RUN_VALUE);
        let mut size = 0u32;
        let mut kind = 0u32;
        let value = unsafe {
            let first =
                RegQueryValueExW(key, name.as_ptr(), std::ptr::null(), &mut kind, std::ptr::null_mut(), &mut size);
            if first != ERROR_SUCCESS || kind != REG_SZ || size < 2 {
                None
            } else {
                let mut buf = vec![0u16; (size as usize).div_ceil(2)];
                let second = RegQueryValueExW(
                    key,
                    name.as_ptr(),
                    std::ptr::null(),
                    &mut kind,
                    buf.as_mut_ptr().cast(),
                    &mut size,
                );
                (second == ERROR_SUCCESS).then(|| {
                    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    String::from_utf16_lossy(&buf[..len])
                })
            }
        };
        unsafe { RegCloseKey(key) };
        value
    }

    fn set(&mut self, command: &str) -> Result<(), String> {
        let key = Self::open(true).ok_or("cannot open the Run key of this user")?;
        let name = wide(RUN_VALUE);
        let data = wide(command);
        let status =
            unsafe { RegSetValueExW(key, name.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32) };
        unsafe { RegCloseKey(key) };
        if status == ERROR_SUCCESS { Ok(()) } else { Err(format!("the Run key refused the value (error {status})")) }
    }

    fn remove(&mut self) -> Result<(), String> {
        let Some(key) = Self::open(true) else { return Ok(()) };
        let name = wide(RUN_VALUE);
        let status = unsafe { RegDeleteValueW(key, name.as_ptr()) };
        unsafe { RegCloseKey(key) };
        if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("the Run key refused to drop the value (error {status})"))
        }
    }
}

/// One tray per group directory; returns false if another process holds the name.
fn first_instance(group_dir: &Path) -> bool {
    let name: String = group_dir
        .to_string_lossy()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let name = wide(&format!("Local\\TacoTray_{name}"));
    unsafe {
        // The handle lives as long as the process; closing it would end the claim.
        CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}

fn open_with_notepad(path: &Path) {
    if let Err(e) = std::process::Command::new("notepad").arg(path).spawn() {
        message("Taco node", &format!("Cannot open {}: {e}", path.display()));
    }
}

/// An information box (the tray has no other window).
fn info_box(title: &str, text: &str) {
    let (title, text) = (wide(title), wide(text));
    unsafe {
        MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONINFORMATION);
    }
}

/// A question with Yes and No; true for Yes.
fn ask_box(title: &str, text: &str) -> bool {
    let (title, text) = (wide(title), wide(text));
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_YESNO | MB_ICONQUESTION) == IDYES }
}

/// Puts `text` on the clipboard as Unicode text. Returns whether it worked.
pub(crate) fn clipboard_set(text: &str) -> bool {
    let data = wide(text);
    let bytes = data.len() * 2;
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return false;
        }
        let mut done = false;
        EmptyClipboard();
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if !memory.is_null() {
            let target = GlobalLock(memory);
            if !target.is_null() {
                std::ptr::copy_nonoverlapping(data.as_ptr().cast::<u8>(), target.cast::<u8>(), bytes);
                GlobalUnlock(memory);
                // The system owns the memory after a successful call.
                done = !SetClipboardData(CF_UNICODETEXT as u32, memory).is_null();
            }
        }
        CloseClipboard();
        done
    }
}

/// The Unicode text on the clipboard, if there is some.
fn clipboard_get() -> Option<String> {
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let mut text = None;
        let handle = GetClipboardData(CF_UNICODETEXT as u32);
        if !handle.is_null() {
            let locked = GlobalLock(handle).cast::<u16>();
            if !locked.is_null() {
                let mut len = 0;
                while *locked.add(len) != 0 && len < 4096 {
                    len += 1;
                }
                text = Some(String::from_utf16_lossy(std::slice::from_raw_parts(locked, len)));
                GlobalUnlock(handle);
            }
        }
        CloseClipboard();
        text
    }
}

fn device_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "first".to_owned()).to_lowercase()
}

/// "Pair a device": shows the QR code and the code for another device in a window of its own, on a
/// thread of its own so that the tray keeps
/// running while the window is open. The listener lives as long as the window and the code.
fn show_pairing(dir: PathBuf, log: Logger, active: Arc<AtomicBool>) {
    if active.swap(true, Ordering::SeqCst) {
        info_box("Taco: pair a device", "A pairing code is shown already. Close its window first.");
        return;
    }
    let spawned = std::thread::Builder::new().name("taco-pairing".into()).spawn(move || {
        match pairing::start_pairing(&dir, &device_name(), pair::lan_address(), pair::CODE_TTL_SECS) {
            Err(e) => {
                log.say(format!("tray: pairing did not start: {e}"));
                message("Taco node", &format!("Pairing did not start: {e}"));
            }
            Ok((host, created)) => {
                if created {
                    log.say("tray: group created for pairing");
                }
                let text = pairing::code_text(host.code(), clipboard_set(host.code()), pair::CODE_TTL_SECS / 60);
                log.say("tray: pairing code shown (never logged); it works once for 5 minutes");
                // The window runs its own message loop and returns when it is closed; the listener
                // stops with it (the host is dropped there).
                crate::pairwin::show(host, &text, &log);
            }
        }
        active.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        message("Taco node", "The pairing could not start a thread.");
    }
}

/// "Join a group": the code of another device is on the clipboard; the tray asks once and joins.
fn join_from_clipboard(dir: PathBuf, log: Logger) {
    let Some(code) = clipboard_get().as_deref().and_then(pairing::code_in) else {
        info_box(
            "Taco: join a group",
            "The clipboard holds no pairing code. On a device of the group choose Pair a device (the code is copied), \
             then choose Join a group here again.",
        );
        return;
    };
    let _ = std::thread::Builder::new().name("taco-join".into()).spawn(move || {
        if !ask_box("Taco: join a group", "Join the group of the pairing code on the clipboard with this device?") {
            return;
        }
        match pairing::join_group(&dir, &code, &device_name()) {
            Ok(members) => {
                log.say(format!("tray: joined a group; it has {members} devices now"));
                info_box("Taco: join a group", &format!("Joined the group. It has {members} devices now."));
            }
            Err(e) => {
                log.say(format!("tray: joining a group failed: {e}"));
                message("Taco node", &format!("Joining the group failed: {e}"));
            }
        }
    });
}

struct Tray {
    tray: tray_icon::TrayIcon,
    menu: Menu,
    info: Vec<MenuItem>,
    shown: Vec<String>,
}

impl Tray {
    /// Shows `model`: the tooltip, and the information lines when they changed.
    fn show(&mut self, model: &MenuModel) {
        let _ = self.tray.set_tooltip(Some(&model.tooltip));
        if self.shown == model.info {
            return;
        }
        for item in self.info.drain(..) {
            let _ = self.menu.remove(&item);
        }
        for (at, line) in model.info.iter().enumerate() {
            let item = MenuItem::new(line, false, None);
            let _ = self.menu.insert(&item, at);
            self.info.push(item);
        }
        self.shown = model.info.clone();
    }
}

pub fn main() -> ExitCode {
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
            message("Taco node", &format!("The arguments are wrong: {e}"));
            return ExitCode::from(2);
        }
    };
    let dir = match parsed.group_dir() {
        Ok(g) => g,
        Err(e) => {
            message("Taco node", &format!("No group directory: {e}"));
            return ExitCode::from(2);
        }
    };
    let group_dir: PathBuf = dir.path().to_owned();
    if !first_instance(&group_dir) {
        return ExitCode::SUCCESS;
    }

    let log = match Logger::file(&group_dir.join("node.log")) {
        Ok(l) => l,
        Err(e) => {
            message("Taco node", &format!("Cannot write the log in {}: {e}", group_dir.display()));
            return ExitCode::FAILURE;
        }
    };
    log.say("tray: starting");
    // The node, or why it is not running: `Err(None)` while this device has no group, which is
    // how a fresh install starts at login; the tray then waits in the menu instead of a message box.
    let start = || -> Result<Node, Option<String>> {
        if !group_dir.join("device.key").exists() || !group_dir.join("group.state").exists() {
            return Err(None);
        }
        let mut config = cli::run_config(&parsed).map_err(Some)?;
        config.log = log.clone();
        config.output = Arc::new(|_| {});
        Node::start(config).map_err(|e| Some(e.to_string()))
    };
    let say_start = |node: &Result<Node, Option<String>>| match node {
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

    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("taco-tray.exe"));
    let login_command = autostart::command_line(&exe, &login_args);
    let mut login_store = RegistryRun;

    let menu = Menu::new();
    // Shown only while the node is not running: create the group, or try the start again.
    let action = MenuItem::new(action_text(&node), true, None);
    let pause = CheckMenuItem::new("Pause accepting tasks", node.is_ok(), false, None);
    let login = CheckMenuItem::new("Start at login", true, autostart::is_on(&login_store, &login_command), None);
    let pair_item = MenuItem::new("Pair a device (shows a code)", true, None);
    let join_item = MenuItem::new("Join a group (code from the clipboard)", true, None);
    let leave_item = MenuItem::new("Leave this group", true, None);
    let exclusions = MenuItem::new("Exclusions (open machine.toml)", true, None);
    let open_dir = MenuItem::new("Open the group folder", true, None);
    let open_log = MenuItem::new("Open log", true, None);
    let quit = MenuItem::new("Quit", true, None);
    let _ = menu.append(&PredefinedMenuItem::separator());
    if node.is_err() {
        let _ = menu.append(&action);
    }
    let _ = menu.append_items(&[
        &pair_item,
        &join_item,
        &leave_item,
        &pause,
        &login,
        &exclusions,
        &open_dir,
        &open_log,
        &PredefinedMenuItem::separator(),
        &quit,
    ]);

    let mark =
        match icon::tray_icon().and_then(|i| Icon::from_rgba(i.pixels, i.width, i.height).map_err(|e| e.to_string())) {
            Ok(i) => i,
            Err(e) => {
                log.say(format!("tray: no icon: {e}"));
                message("Taco node", &format!("The icon cannot be made: {e}"));
                return ExitCode::FAILURE;
            }
        };
    let built =
        TrayIconBuilder::new().with_menu(Box::new(menu.clone())).with_icon(mark).with_tooltip("Taco node").build();
    let tray = match built {
        Ok(t) => t,
        Err(e) => {
            log.say(format!("tray: no tray icon: {e}"));
            message("Taco node", &format!("The tray icon cannot be made: {e}"));
            return ExitCode::FAILURE;
        }
    };
    let mut tray = Tray { tray, menu, info: Vec::new(), shown: Vec::new() };

    let ids: Ids = Ids {
        action: action.id().clone(),
        pair: pair_item.id().clone(),
        join: join_item.id().clone(),
        leave: leave_item.id().clone(),
        pause: pause.id().clone(),
        login: login.id().clone(),
        exclusions: exclusions.id().clone(),
        dir: open_dir.id().clone(),
        log: open_log.id().clone(),
        quit: quit.id().clone(),
    };
    let log_path = group_dir.join("node.log");
    // In the past, so the first pass of the loop fills the menu.
    let mut last_refresh = Instant::now() - Duration::from_secs(10);
    let mut stopped_said = false;
    let mut want_start;
    'outer: loop {
        want_start = false;
        // Someone wants this device out of its group: the person in the menu (`Some(None)`) or the
        // editor over the local link (`Some(Some(request))`, which waits for the answer).
        let mut leave_now: Option<Option<LeaveRequest>> = None;
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            if msg.message == WM_QUIT {
                break 'outer;
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            let id = &event.id;
            if id == &ids.quit {
                break 'outer;
            } else if id == &ids.action && node.is_err() {
                if matches!(node, Err(None)) {
                    match PairDir::new(&group_dir).create_group(&device_name()) {
                        Ok(()) => log.say("tray: group created here"),
                        Err(e) => {
                            log.say(format!("tray: the group was not created: {e}"));
                            message("Taco node", &format!("The group was not created: {e}"));
                            continue;
                        }
                    }
                }
                want_start = true;
            } else if id == &ids.pair {
                show_pairing(group_dir.clone(), log.clone(), pairing_active.clone());
            } else if id == &ids.join {
                join_from_clipboard(group_dir.clone(), log.clone());
            } else if id == &ids.leave {
                if matches!(node, Err(None)) {
                    info_box("Taco: leave the group", "This device is not in a group.");
                } else if ask_box("Taco: leave the group", &pairing::leave_text()) {
                    leave_now = Some(None);
                }
            } else if id == &ids.pause {
                if let Ok(n) = &node {
                    n.set_paused(pause.is_checked());
                }
                last_refresh = Instant::now() - Duration::from_secs(10);
            } else if id == &ids.login {
                let want = login.is_checked();
                match autostart::set(&mut login_store, &login_command, want) {
                    Ok(on) => log.say(format!("tray: start at login {}", if on { "on" } else { "off" })),
                    Err(e) => {
                        log.say(format!("tray: start at login: {e}"));
                        login.set_checked(!want);
                        message("Taco node", &format!("Start at login did not change: {e}"));
                    }
                }
            } else if id == &ids.exclusions {
                if !machine_path.exists() {
                    let _ = std::fs::write(&machine_path, MACHINE_TEMPLATE);
                }
                open_with_notepad(&machine_path);
            } else if id == &ids.dir {
                if let Err(e) = std::process::Command::new("explorer").arg(&group_dir).spawn() {
                    message("Taco node", &format!("Cannot open {}: {e}", group_dir.display()));
                }
            } else if id == &ids.log {
                open_with_notepad(&log_path);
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
                        message("Taco node", &format!("Leaving the group failed: {e}"));
                    }
                    // The membership files are still there: the node runs again.
                    node = start();
                    say_start(&node);
                }
            }
            sync_hub(&hub, &node);
            if node.is_err() {
                action.set_text(action_text(&node));
                let _ = tray.menu.insert(&action, tray.info.len() + 1);
            }
            pause.set_checked(false);
            pause.set_enabled(node.is_ok());
            // What the removal did to `group.state` is not a group that appeared.
            state_stamp = state_stamp_of(&group_dir);
            stopped_said = false;
            last_refresh = Instant::now() - Duration::from_secs(10);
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
                let _ = tray.menu.remove(&action);
                stopped_said = false;
            } else {
                action.set_text(action_text(&node));
            }
            pause.set_enabled(node.is_ok());
            last_refresh = Instant::now() - Duration::from_secs(10);
        }
        if last_refresh.elapsed() >= Duration::from_millis(1000) {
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
            tray.show(&model);
        }
        unsafe {
            MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 250, QS_ALLINPUT);
        }
    }
    log.say("tray: quitting");
    hub.withdraw("the tray is quitting");
    drop(server);
    drop(tray);
    if let Ok(n) = node
        && let Err(e) = n.stop()
    {
        log.say(format!("tray: the node ended with an error: {e}"));
    }
    ExitCode::SUCCESS
}

/// The menu command while the node is not running.
fn action_text(node: &Result<Node, Option<String>>) -> &'static str {
    match node {
        Err(None) => "Create a group on this device",
        _ => "Start the node again",
    }
}

struct Ids {
    action: MenuId,
    pair: MenuId,
    join: MenuId,
    leave: MenuId,
    pause: MenuId,
    login: MenuId,
    exclusions: MenuId,
    dir: MenuId,
    log: MenuId,
    quit: MenuId,
}

/// What the editor is told while the node does not run for lack of a group.
const NO_GROUP: &str = "this device is not in a group yet";

/// Tells the local link what the node is: its connectors while it runs, the reason when it does not.
fn sync_hub(hub: &Hub, node: &Result<Node, Option<String>>) {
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
