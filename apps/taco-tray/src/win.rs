//! The Windows side: one instance per group directory, the tray icon with its menu, the message
//! loop, the per-user `Run` key and the message box for errors that have nowhere else to go.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use taco_node_runner::log::Logger;
use taco_pair::pair;
use tray_icon::menu::{CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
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
use crate::controller::{self, Backend, Ended, Os, Pump, TITLE};
use crate::icon;
use crate::menu::{Command, Entry};
use crate::pairing;
use crate::pairkit;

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

/// An information box (the tray has no other window).
fn info_box(title: &str, text: &str) {
    let (title, text) = (wide(title), wide(text));
    unsafe {
        MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONINFORMATION);
    }
}

/// A question with Yes and No; true for Yes.
pub(crate) fn ask_box(title: &str, text: &str) -> bool {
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

/// The Windows side of [`Os`]: message boxes, the clipboard, Notepad and Explorer, the `Run` key
/// and the Win32 pairing window.
struct WinOs;

impl Os for WinOs {
    fn error(&self, text: &str) {
        message(TITLE, text);
    }

    fn info(&self, title: &str, text: &str) {
        info_box(title, text);
    }

    fn ask(&self, title: &str, text: &str) -> bool {
        ask_box(title, text)
    }

    fn clipboard_get(&self) -> Option<String> {
        clipboard_get()
    }

    fn open_file(&self, path: &Path) -> Result<(), String> {
        std::process::Command::new("notepad").arg(path).spawn().map(|_| ()).map_err(|e| e.to_string())
    }

    fn open_folder(&self, path: &Path) -> Result<(), String> {
        std::process::Command::new("explorer").arg(path).spawn().map(|_| ()).map_err(|e| e.to_string())
    }

    fn first_instance(&self, group_dir: &Path) -> bool {
        first_instance(group_dir)
    }

    fn login_command(&self, exe: &Path, args: &[String]) -> String {
        autostart::command_line(exe, args)
    }

    fn login_store(&self) -> Box<dyn AutostartStore> {
        Box::new(RegistryRun)
    }

    fn pair_a_device(&self, dir: &Path, log: &Logger) {
        // The Win32 window is the one known to work here. The kit window of the other systems can be
        // tried with `TACO_PAIR_WINDOW=kit` until it has been checked by hand on Windows.
        if std::env::var("TACO_PAIR_WINDOW").is_ok_and(|v| v == "kit") {
            pairkit::run_in_process(dir, log);
            return;
        }
        match pairing::start_pairing(dir, &taco_pair::naming::device_name(), pair::lan_address(), pair::CODE_TTL_SECS) {
            Err(e) => {
                log.say(format!("tray: pairing did not start: {e}"));
                message(TITLE, &format!("Pairing did not start: {e}"));
            }
            Ok((host, created)) => {
                if created {
                    log.say("tray: group created for pairing");
                }
                let text = pairing::code_text(host.code(), clipboard_set(host.code()), pair::CODE_TTL_SECS / 60);
                log.say("tray: pairing code shown (never logged); it works once for 5 minutes");
                // The window runs its own message loop and returns when it is closed; the listener
                // stops with it (the host is dropped there).
                crate::pairwin::show(host, &text, log);
            }
        }
    }
}

/// The tray icon of `tray-icon` (Win32 notification area) with a menu made from the entries.
struct WinTray {
    tray: TrayIcon,
    menu: Menu,
    /// The entries on show; `None` after a click, because the system toggles a check mark on its own.
    shown: Option<Vec<Entry>>,
}

impl WinTray {
    fn new() -> Result<WinTray, String> {
        let image = icon::tray_icon()?;
        let mark = Icon::from_rgba(image.pixels, image.width, image.height).map_err(|e| e.to_string())?;
        let menu = Menu::new();
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            .with_icon(mark)
            .with_tooltip(TITLE)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(WinTray { tray, menu, shown: None })
    }
}

/// The native items of `entries`, submenus included.
fn menu_items(entries: &[Entry]) -> Vec<Box<dyn IsMenuItem>> {
    entries
        .iter()
        .map(|entry| -> Box<dyn IsMenuItem> {
            match entry {
                Entry::Info(line) => Box::new(MenuItem::new(line, false, None)),
                Entry::Separator => Box::new(PredefinedMenuItem::separator()),
                Entry::Item { command, label, enabled, checked: None } => {
                    Box::new(MenuItem::with_id(MenuId::new(command.id()), label, *enabled, None))
                }
                Entry::Item { command, label, enabled, checked: Some(on) } => {
                    Box::new(CheckMenuItem::with_id(MenuId::new(command.id()), label, *enabled, *on, None))
                }
                Entry::Submenu { label, entries } => {
                    let items = menu_items(entries);
                    let refs: Vec<&dyn IsMenuItem> = items.iter().map(|i| i.as_ref()).collect();
                    Box::new(Submenu::with_items(label, true, &refs).unwrap_or_else(|_| Submenu::new(label, true)))
                }
            }
        })
        .collect()
}

impl Backend for WinTray {
    fn show(&mut self, tooltip: &str, entries: &[Entry]) {
        let _ = self.tray.set_tooltip(Some(tooltip));
        if self.shown.as_deref() == Some(entries) {
            return;
        }
        for _ in 0..self.menu.items().len() {
            self.menu.remove_at(0);
        }
        for item in menu_items(entries) {
            let _ = self.menu.append(item.as_ref());
        }
        self.shown = Some(entries.to_vec());
    }

    fn pump(&mut self, timeout: Duration) -> Pump {
        let mut pump = Pump::default();
        if !timeout.is_zero() {
            unsafe {
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, timeout.as_millis() as u32, QS_ALLINPUT);
            }
        }
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            if msg.message == WM_QUIT {
                pump.quit = true;
                return pump;
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if let Some(command) = Command::from_id(event.id.as_ref()) {
                pump.commands.push(command);
                // A click toggled the check mark of its item; the next `show` sets it right.
                self.shown = None;
            }
        }
        pump
    }
}

pub fn main() -> ExitCode {
    match controller::run(Arc::new(WinOs), |_| Ok(Box::new(WinTray::new()?))) {
        Ended::Exit(code) => code,
        Ended::NoTray(why) => {
            message(TITLE, &format!("The tray icon cannot be made: {why}"));
            ExitCode::FAILURE
        }
    }
}
