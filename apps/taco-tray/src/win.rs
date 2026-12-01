//! The Windows side: a hidden console (so that `git` and the other programs the node starts
//! open no windows), one instance per group directory, the tray icon with its menu, the message
//! loop, the per-user `Run` key and the message box for errors that have nowhere else to go.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use taco_node_runner::cli::{self, Args};
use taco_node_runner::log::Logger;
use taco_node_runner::node::Node;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};
use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GetLastError};
use windows_sys::Win32::System::Console::{AllocConsole, GetConsoleWindow};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MB_ICONERROR, MB_OK, MSG, MessageBoxW, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW,
    QS_ALLINPUT, SW_HIDE, ShowWindow, TranslateMessage, WM_QUIT,
};

use crate::autostart::{self, AutostartStore};
use crate::icon;
use crate::paths::{self, MACHINE_TEMPLATE};
use crate::view::{self, MenuModel};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "TacoNode";

fn wide(text: &str) -> Vec<u16> {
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

/// Gives this process a console and hides it. A process of the windows subsystem has none, so
/// every console program it starts (git, cargo) would open a window of its own; with a hidden
/// console of the parent they share that one.
fn hide_console() {
    unsafe {
        if AllocConsole() != 0 {
            let window = GetConsoleWindow();
            if !window.is_null() {
                ShowWindow(window, SW_HIDE);
            }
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
    let group_dir: PathBuf = match parsed.group_dir() {
        Ok(g) => g.path().to_owned(),
        Err(e) => {
            message("Taco node", &format!("No group directory: {e}"));
            return ExitCode::from(2);
        }
    };
    if !first_instance(&group_dir) {
        return ExitCode::SUCCESS;
    }
    hide_console();

    let log = match Logger::file(&group_dir.join("node.log")) {
        Ok(l) => l,
        Err(e) => {
            message("Taco node", &format!("Cannot write the log in {}: {e}", group_dir.display()));
            return ExitCode::FAILURE;
        }
    };
    log.say("tray: starting");
    let mut config = match cli::run_config(&parsed) {
        Ok(c) => c,
        Err(e) => {
            log.say(format!("tray: {e}"));
            message("Taco node", &e);
            return ExitCode::FAILURE;
        }
    };
    config.log = log.clone();
    config.output = Arc::new(|_| {});
    let machine_path = config.group_dir.machine_settings_path();
    let node = match Node::start(config) {
        Ok(n) => n,
        Err(e) => {
            log.say(format!("tray: the node did not start: {e}"));
            message(
                "Taco node",
                &format!(
                    "The node did not start: {e}\n\nThe group directory is {}. Create the group with `taco-node init` \
                     or copy group.state and device.key from another device.",
                    group_dir.display()
                ),
            );
            return ExitCode::FAILURE;
        }
    };

    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("taco-tray.exe"));
    let login_command = autostart::command_line(&exe, &login_args);
    let mut login_store = RegistryRun;

    let menu = Menu::new();
    let pause = CheckMenuItem::new("Pause accepting tasks", true, false, None);
    let login = CheckMenuItem::new("Start at login", true, autostart::is_on(&login_store, &login_command), None);
    let exclusions = MenuItem::new("Exclusions (open machine.toml)", true, None);
    let open_log = MenuItem::new("Open log", true, None);
    let quit = MenuItem::new("Quit", true, None);
    let _ = menu.append_items(&[
        &PredefinedMenuItem::separator(),
        &pause,
        &login,
        &exclusions,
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
    tray.show(&view::describe(&node.status()));

    let ids: Ids = Ids {
        pause: pause.id().clone(),
        login: login.id().clone(),
        exclusions: exclusions.id().clone(),
        log: open_log.id().clone(),
        quit: quit.id().clone(),
    };
    let log_path = group_dir.join("node.log");
    let mut last_refresh = Instant::now();
    let mut stopped_said = false;
    'outer: loop {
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
            } else if id == &ids.pause {
                node.set_paused(pause.is_checked());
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
            } else if id == &ids.log {
                open_with_notepad(&log_path);
            }
        }
        if last_refresh.elapsed() >= Duration::from_millis(1000) {
            last_refresh = Instant::now();
            let mut model = view::describe(&node.status());
            if node.is_finished() {
                model.tooltip = "Taco node has stopped, see the log".to_owned();
                model.info.insert(0, "The node has stopped: see the log".to_owned());
                if !stopped_said {
                    stopped_said = true;
                    log.say("tray: the node thread ended");
                }
            }
            tray.show(&model);
        }
        unsafe {
            MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 250, QS_ALLINPUT);
        }
    }
    log.say("tray: quitting");
    drop(tray);
    if let Err(e) = node.stop() {
        log.say(format!("tray: the node ended with an error: {e}"));
    }
    ExitCode::SUCCESS
}

struct Ids {
    pause: MenuId,
    login: MenuId,
    exclusions: MenuId,
    log: MenuId,
    quit: MenuId,
}
