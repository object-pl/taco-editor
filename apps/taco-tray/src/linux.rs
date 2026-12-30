//! The Linux side: the tray icon as a StatusNotifierItem (the `ksni` crate, D-Bus only, no GTK and
//! no libappindicator), the XDG autostart entry, `xdg-open`, and the dialogs and the clipboard of the
//! desktop through the programs it ships (`zenity` or `kdialog`, `wl-copy` or `xclip`).
//!
//! A desktop with no StatusNotifier host (GNOME without its AppIndicator extension, a bare session)
//! has no place to put the icon: [`main`] says so in one log line and runs the node headless, like
//! `taco-node run`. The Group panel of the editor is then the interface to the node.

use std::path::Path;
use std::process::{Command as Process, ExitCode, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use ksni::blocking::{Handle, TrayMethods};
use taco_node_runner::log::Logger;

use crate::autostart::{self, AutostartStore, DesktopEntry};
use crate::controller::{self, Backend, Ended, Os, Pump, TITLE};
use crate::icon;
use crate::menu::{Command, Entry};
use crate::pairkit;

/// Pixel sizes offered to the host; it picks the nearest to its panel.
const ICON_SIZES: [u32; 3] = [22, 32, 48];

pub fn main() -> ExitCode {
    match controller::run(Arc::new(LinuxOs), |log| Ok(Box::new(Sni::start(log)?))) {
        Ended::Exit(code) => code,
        Ended::NoTray(why) => {
            eprintln!(
                "taco-tray: no notification area to show the icon in ({why}); running the node without a tray. \
                 On GNOME, the AppIndicator extension provides one. The Group panel of the editor shows the node."
            );
            crate::headless()
        }
    }
}

// ---- the tray ----

/// What the host asks of the tray, kept for it to read: tooltip and entries are replaced by
/// [`Sni::show`], clicks go to the controller over the channel.
struct SniTray {
    tooltip: String,
    entries: Vec<Entry>,
    icons: Vec<ksni::Icon>,
    clicks: Sender<Command>,
    log: Logger,
}

/// RGBA pixels as the ARGB32 bytes of the protocol (network byte order).
fn argb(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[3], p[0], p[1], p[2]]).collect()
}

/// An underscore in a D-Bus menu label marks the key of the item, so a literal one is doubled.
fn label(text: &str) -> String {
    text.replace('_', "__")
}

/// The ksni items of `entries`, submenus included.
fn menu_items(entries: &[Entry]) -> Vec<ksni::MenuItem<SniTray>> {
    use ksni::menu::{CheckmarkItem, StandardItem, SubMenu};
    entries
        .iter()
        .map(|entry| match entry {
            Entry::Info(line) => StandardItem { label: label(line), enabled: false, ..Default::default() }.into(),
            Entry::Separator => ksni::MenuItem::Separator,
            Entry::Submenu { label: text, entries } => {
                SubMenu { label: label(text), submenu: menu_items(entries), ..Default::default() }.into()
            }
            Entry::Item { command, label: text, enabled, checked } => {
                let command = *command;
                let send = move |tray: &mut SniTray| {
                    let _ = tray.clicks.send(command);
                };
                match checked {
                    None => StandardItem {
                        label: label(text),
                        enabled: *enabled,
                        activate: Box::new(send),
                        ..Default::default()
                    }
                    .into(),
                    Some(on) => CheckmarkItem {
                        label: label(text),
                        enabled: *enabled,
                        checked: *on,
                        activate: Box::new(send),
                        ..Default::default()
                    }
                    .into(),
                }
            }
        })
        .collect()
}

impl ksni::Tray for SniTray {
    // A left click opens the menu, like the Windows icon does.
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        "taco-tray".into()
    }

    fn title(&self) -> String {
        TITLE.into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icons.clone()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: self.tooltip.clone(), ..Default::default() }
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        menu_items(&self.entries)
    }

    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        // The node goes on without an icon; `true` keeps the service waiting for a host to appear.
        self.log.say(format!("tray: the notification area went away ({reason:?}); the node keeps running"));
        true
    }

    fn watcher_online(&self) {
        self.log.say("tray: the notification area is back");
    }
}

/// The [`Backend`] on Linux: a `ksni` service on a thread of its own, a channel for the clicks.
struct Sni {
    handle: Handle<SniTray>,
    clicks: Receiver<Command>,
    quit: Receiver<()>,
    shown: Option<(String, Vec<Entry>)>,
}

impl Sni {
    /// Registers the icon with the host; an error when the session has no StatusNotifier host.
    fn start(log: &Logger) -> Result<Sni, String> {
        let icons = ICON_SIZES
            .iter()
            .map(|&size| {
                let image = icon::tray_icon_at(size)?;
                let data = argb(&image.pixels);
                Ok(ksni::Icon { width: image.width as i32, height: image.height as i32, data })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let (clicks_tx, clicks) = mpsc::channel();
        let tray = SniTray { tooltip: TITLE.into(), entries: Vec::new(), icons, clicks: clicks_tx, log: log.clone() };
        let handle = tray.spawn().map_err(|e| e.to_string())?;
        log.say("tray: the icon is registered with the notification area");
        Ok(Sni { handle, clicks, quit: quit_signals(), shown: None })
    }
}

impl Backend for Sni {
    fn show(&mut self, tooltip: &str, entries: &[Entry]) {
        if self.shown.as_ref().is_some_and(|(t, e)| t == tooltip && e == entries) {
            return;
        }
        let (t, e) = (tooltip.to_owned(), entries.to_vec());
        self.handle.update(move |tray: &mut SniTray| {
            tray.tooltip = t;
            tray.entries = e;
        });
        self.shown = Some((tooltip.to_owned(), entries.to_vec()));
    }

    fn pump(&mut self, timeout: Duration) -> Pump {
        let mut pump = Pump::default();
        let first =
            if timeout.is_zero() { self.clicks.try_recv().ok() } else { self.clicks.recv_timeout(timeout).ok() };
        pump.commands.extend(first);
        pump.commands.extend(self.clicks.try_iter());
        pump.quit = self.quit.try_recv().is_ok();
        pump
    }
}

impl Drop for Sni {
    fn drop(&mut self) {
        self.handle.shutdown().wait();
    }
}

/// A message on the returned channel when the session ends the program (SIGTERM, SIGINT, SIGHUP).
fn quit_signals() -> Receiver<()> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new().name("taco-signals".into()).spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        runtime.block_on(async {
            use tokio::signal::unix::{SignalKind, signal};
            let (Ok(mut term), Ok(mut int), Ok(mut hup)) =
                (signal(SignalKind::terminate()), signal(SignalKind::interrupt()), signal(SignalKind::hangup()))
            else {
                return;
            };
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
                _ = hup.recv() => {}
            }
        });
        let _ = tx.send(());
    });
    rx
}

// ---- the system ----

struct LinuxOs;

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

/// Which dialog program the desktop has: `zenity` (GNOME, and anywhere with GTK) or `kdialog` (KDE).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dialogs {
    Zenity,
    Kdialog,
    None,
}

fn dialogs() -> Dialogs {
    if on_path("zenity") {
        Dialogs::Zenity
    } else if on_path("kdialog") {
        Dialogs::Kdialog
    } else {
        Dialogs::None
    }
}

/// The command of a text box: `kind` is `info`, `error` or `question`.
fn dialog_command(which: Dialogs, kind: &str, title: &str, text: &str) -> Option<Process> {
    match which {
        Dialogs::Zenity => {
            let mut c = Process::new("zenity");
            c.arg(format!("--{kind}")).args(["--no-markup", "--width=480", "--title", title, "--text", text]);
            Some(c)
        }
        Dialogs::Kdialog => {
            let mut c = Process::new("kdialog");
            c.args(["--title", title]);
            match kind {
                "question" => c.arg("--yesno"),
                "error" => c.arg("--error"),
                _ => c.arg("--msgbox"),
            };
            c.arg(text);
            Some(c)
        }
        Dialogs::None => None,
    }
}

/// A line on the desktop's notification service, for when there is no dialog program.
fn notify(title: &str, text: &str) {
    if on_path("notify-send") {
        let _ = Process::new("notify-send").args(["--app-name", TITLE, title, text]).status();
    } else {
        eprintln!("taco-tray: {title}: {text}");
    }
}

fn show_box(kind: &str, title: &str, text: &str) {
    match dialog_command(dialogs(), kind, title, text) {
        Some(mut c) => {
            let _ = c.stdin(Stdio::null()).status();
        }
        None => notify(title, text),
    }
}

fn spawn_and_reap(program: &str, arg: &Path) -> Result<(), String> {
    let mut child = Process::new(program)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    // The opener may stay around for a while (a text editor started by it); nobody waits for it here.
    let _ = std::thread::Builder::new().name("taco-open".into()).spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// The clipboard programs that can read it, in the order they are tried: `wl-clipboard` under Wayland, then
/// the X11 tools.
fn clipboard_readers() -> Vec<(&'static str, Vec<&'static str>)> {
    let mut tools: Vec<(&'static str, Vec<&'static str>)> = vec![
        ("wl-paste", vec!["--no-newline"]),
        ("xclip", vec!["-selection", "clipboard", "-out"]),
        ("xsel", vec!["--clipboard", "--output"]),
    ];
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        // Without a Wayland display the first entry cannot work.
        tools.rotate_left(1);
    }
    tools.retain(|(p, _)| on_path(p));
    tools
}

impl Os for LinuxOs {
    fn error(&self, text: &str) {
        show_box("error", TITLE, text);
    }

    fn info(&self, title: &str, text: &str) {
        show_box("info", title, text);
    }

    fn ask(&self, title: &str, text: &str) -> bool {
        match dialog_command(dialogs(), "question", title, text) {
            Some(mut c) => c.stdin(Stdio::null()).status().is_ok_and(|s| s.success()),
            None => {
                notify(
                    title,
                    "A dialog program (zenity or kdialog) is needed to ask; do this from the editor instead.",
                );
                false
            }
        }
    }

    fn clipboard_get(&self) -> Option<String> {
        clipboard_readers().into_iter().find_map(|(program, args)| {
            let out = Process::new(program).args(&args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
            let text = String::from_utf8(out.stdout).ok()?;
            (out.status.success() && !text.is_empty()).then(|| text.chars().take(4096).collect())
        })
    }

    fn open_file(&self, path: &Path) -> Result<(), String> {
        spawn_and_reap("xdg-open", path)
    }

    fn open_folder(&self, path: &Path) -> Result<(), String> {
        spawn_and_reap("xdg-open", path)
    }

    fn first_instance(&self, group_dir: &Path) -> bool {
        // The lock goes with the process; a crash releases it.
        static LOCK: OnceLock<std::fs::File> = OnceLock::new();
        let Ok(file) =
            std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(group_dir.join("tray.lock"))
        else {
            // No lock file, no claim: better two trays than none.
            return true;
        };
        if file.try_lock().is_err() {
            return false;
        }
        let _ = LOCK.set(file);
        true
    }

    fn login_command(&self, exe: &Path, args: &[String]) -> String {
        autostart::desktop_exec(exe, args)
    }

    fn login_store(&self) -> Box<dyn AutostartStore> {
        Box::new(DesktopEntry::in_config_home())
    }

    fn pair_a_device(&self, dir: &Path, log: &Logger) {
        // The window is the kit window of `pairkit`, a process of its own; when that cannot open (a
        // session with no GPU and no software renderer), the person is told where else to pair.
        if !pairkit::run_in_process(dir, log) {
            self.error(
                "The pairing window did not open (see the log). Pair a device from the Group panel of the editor instead.",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_underscore_in_a_label_is_doubled_so_that_the_menu_does_not_take_it_for_a_key() {
        assert_eq!(label("project my_app"), "project my__app");
    }

    #[test]
    fn the_dialog_commands_say_what_they_show() {
        let zenity = dialog_command(Dialogs::Zenity, "question", "T", "Sure?").unwrap();
        let args: Vec<_> = zenity.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[0], "--question");
        assert!(args.contains(&"--no-markup".to_owned()) && args.contains(&"Sure?".to_owned()), "{args:?}");
        let kdialog = dialog_command(Dialogs::Kdialog, "question", "T", "Sure?").unwrap();
        let args: Vec<_> = kdialog.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args, ["--title", "T", "--yesno", "Sure?"]);
        assert!(dialog_command(Dialogs::None, "info", "T", "x").is_none());
    }

    #[test]
    fn the_icon_pixels_reach_the_host_as_argb() {
        let image = icon::tray_icon_at(22).unwrap();
        let first_visible = image.pixels.as_chunks::<4>().0.iter().find(|p| p[3] > 200).unwrap();
        let converted = argb(&image.pixels);
        let at = converted.as_chunks::<4>().0.iter().find(|p| p[0] > 200).unwrap();
        assert_eq!([at[1], at[2], at[3]], [first_visible[0], first_visible[1], first_visible[2]]);
    }

    #[test]
    fn a_second_tray_for_the_same_group_directory_is_refused() {
        let dir = std::env::temp_dir().join(format!("taco-tray-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first =
            std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("tray.lock")).unwrap();
        first.try_lock().unwrap();
        let second = std::fs::OpenOptions::new().write(true).open(dir.join("tray.lock")).unwrap();
        assert!(second.try_lock().is_err());
        drop(first);
        assert!(second.try_lock().is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }
}
