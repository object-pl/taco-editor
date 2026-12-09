//! The desktop implementation of `taco_platform::Platform` (Windows and Linux): the winit window with AccessKit's
//! adapter (from `taco-platform-winit`), the clipboard through `arboard`, ConPTY or a Unix PTY
//! through `taco-exec` and file watching through `notify` (spec 3).
//!
//! Pattern: Adapter. The crate builds on the other desktop systems too, so development and CI
//! on Linux run it; macOS builds without the folder dialog.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

mod folder_dialog;
mod webview;

use taco_exec::Command;
use taco_exec::pty::{PtyRun, RunEvent};
use taco_platform::{
    App, Clipboard, FileWatcher, Platform, PlatformError, Pty, PtyEvent, PtySpec, WebViewCommand, WebViewEvent,
    WebViewSync,
};
use taco_platform_winit::{NotifyWatcher, Options};

/// The system clipboard. The OS handle is opened on first use, so a session without a
/// clipboard (a service, a bare container) fails when the clipboard is used, not at startup.
#[derive(Default)]
pub struct SystemClipboard {
    inner: Option<arboard::Clipboard>,
}

impl SystemClipboard {
    fn open(&mut self) -> Result<&mut arboard::Clipboard, PlatformError> {
        if self.inner.is_none() {
            self.inner = Some(arboard::Clipboard::new().map_err(|e| PlatformError(e.to_string()))?);
        }
        Ok(self.inner.as_mut().expect("opened above"))
    }
}

impl Clipboard for SystemClipboard {
    fn get_text(&mut self) -> Result<String, PlatformError> {
        match self.open()?.get_text() {
            Ok(text) => Ok(text),
            // An empty clipboard is an empty text, not a failure.
            Err(arboard::Error::ContentNotAvailable) => Ok(String::new()),
            Err(e) => Err(PlatformError(e.to_string())),
        }
    }

    fn set_text(&mut self, text: &str) -> Result<(), PlatformError> {
        self.open()?.set_text(text).map_err(|e| PlatformError(e.to_string()))
    }
}

/// A program in ConPTY (a Unix PTY on the other desktop systems), through `taco-exec`.
struct ConPty {
    run: PtyRun,
    ended: bool,
}

impl Pty for ConPty {
    fn write(&mut self, bytes: &[u8]) -> Result<(), PlatformError> {
        Ok(self.run.write_input(bytes)?)
    }

    fn poll(&mut self, timeout: Duration) -> Option<PtyEvent> {
        if self.ended {
            return None;
        }
        match self.run.recv_timeout(timeout) {
            Ok(Some(RunEvent::Output(bytes))) => Some(PtyEvent::Output(bytes)),
            Ok(Some(RunEvent::Exit(info))) => {
                self.ended = true;
                Some(PtyEvent::Exit(info.code))
            }
            Ok(None) | Err(_) => None,
        }
    }

    fn resize(&mut self, rows: u16, cols: u16) -> Result<(), PlatformError> {
        Ok(self.run.resize(rows, cols)?)
    }

    fn kill(&mut self) -> Result<(), PlatformError> {
        Ok(self.run.kill()?)
    }
}

pub struct DesktopPlatform {
    clipboard: SystemClipboard,
    window: webview::WindowSlot,
    webview: webview::DesktopWebView,
    trash: bool,
}

impl Default for DesktopPlatform {
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopPlatform {
    pub fn new() -> DesktopPlatform {
        let window: webview::WindowSlot = Rc::new(RefCell::new(None));
        let webview = webview::DesktopWebView::new(window.clone());
        DesktopPlatform { clipboard: SystemClipboard::default(), window, webview, trash: true }
    }

    /// A platform that deletes permanently instead of using the system trash, for test drivers
    /// that must not fill the trash of the machine they run on.
    pub fn without_trash(mut self) -> DesktopPlatform {
        self.trash = false;
        self
    }

    fn window_attacher(&self) -> impl FnMut(Arc<taco_platform_winit::winit::window::Window>) + 'static {
        let slot = self.window.clone();
        move |w| {
            *slot.borrow_mut() = Some(w);
        }
    }
}

impl Platform for DesktopPlatform {
    fn name(&self) -> &'static str {
        if cfg!(windows) {
            "windows"
        } else if cfg!(target_os = "linux") {
            "linux"
        } else {
            "desktop"
        }
    }

    fn clipboard(&mut self) -> &mut dyn Clipboard {
        &mut self.clipboard
    }

    fn file_watcher(&mut self) -> Result<Box<dyn FileWatcher>, PlatformError> {
        Ok(Box::new(NotifyWatcher::new()?))
    }

    fn can_pick_folder(&self) -> bool {
        folder_dialog::available()
    }

    fn folder_roots(&self) -> Vec<std::path::PathBuf> {
        folder_dialog::fallback_roots()
    }

    fn pick_folder(
        &mut self,
        start: Option<&std::path::Path>,
    ) -> Result<std::sync::mpsc::Receiver<Option<std::path::PathBuf>>, PlatformError> {
        folder_dialog::pick(start)
    }

    fn spawn_pty(&mut self, spec: &PtySpec) -> Result<Box<dyn Pty>, PlatformError> {
        let mut command = Command::new(&spec.program, &[]);
        command.args = spec.args.clone();
        command.env = spec.env.clone();
        let cwd = if spec.cwd.as_os_str().is_empty() { std::env::current_dir()? } else { spec.cwd.clone() };
        let (rows, cols) = if spec.rows == 0 || spec.cols == 0 { (24, 80) } else { (spec.rows, spec.cols) };
        let run = PtyRun::spawn_sized(&command, &cwd, rows, cols)?;
        Ok(Box::new(ConPty { run, ended: false }))
    }

    fn has_webview(&self) -> bool {
        self.webview.available()
    }

    fn webview_sync(&mut self, state: WebViewSync) {
        self.webview.sync(state);
    }

    fn webview_command(&mut self, cmd: WebViewCommand) -> Result<(), PlatformError> {
        self.webview.command(cmd)
    }

    fn webview_poll(&mut self) -> Vec<WebViewEvent> {
        self.webview.poll()
    }

    fn open_external_url(&mut self, url: &str) -> Result<(), PlatformError> {
        webview::open_external(url)
    }

    fn has_trash(&self) -> bool {
        self.trash && cfg!(any(windows, target_os = "linux", target_os = "macos"))
    }

    fn trash(&mut self, path: &std::path::Path) -> Result<(), PlatformError> {
        if !self.trash {
            return Err(PlatformError::unsupported("the system trash", self.name()));
        }
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
            trash::delete(path).map_err(|e| PlatformError(e.to_string()))
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = path;
            Err(PlatformError::unsupported("the system trash", self.name()))
        }
    }

    fn open_with_system_app(&mut self, path: &std::path::Path) -> Result<(), PlatformError> {
        open_file_in_system_app(path)
    }
}

/// Opens a local file with the operating system's default application without going through a shell.
fn open_file_in_system_app(path: &std::path::Path) -> Result<(), PlatformError> {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let verb: Vec<u16> = std::ffi::OsStr::new("open").encode_wide().chain(std::iter::once(0)).collect();
        let target: Vec<u16> = abs.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let rc = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if (rc as isize) <= 32 {
            return Err(PlatformError(format!("ShellExecuteW failed with code {}", rc as isize)));
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(&abs)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| PlatformError(format!("xdg-open: {e}")))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&abs)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| PlatformError(format!("open: {e}")))?;
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = abs;
        Err(PlatformError::unsupported("opening files with a system app", "desktop"))
    }
}

/// Runs `app` in a window until it closes.
pub fn run(app: impl App + 'static, options: Options) -> Result<(), PlatformError> {
    let event_loop = taco_platform_winit::event_loop()?;
    let platform = DesktopPlatform::new();
    let attach = platform.window_attacher();
    taco_platform_winit::run_with_window(event_loop, platform, app, options, attach)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_runs_in_a_pty_and_its_output_arrives() {
        let (program, args): (&str, Vec<String>) = if cfg!(windows) {
            ("cmd.exe", vec!["/C".into(), "echo taco-pty-ok".into()])
        } else {
            ("sh", vec!["-c".into(), "echo taco-pty-ok".into()])
        };
        let mut platform = DesktopPlatform::new();
        let mut pty = platform.spawn_pty(&PtySpec { program: program.into(), args, ..PtySpec::default() }).unwrap();
        let mut text = String::new();
        let mut code = None;
        while let Some(event) = pty.poll(Duration::from_secs(20)) {
            match event {
                PtyEvent::Output(b) => text.push_str(&String::from_utf8_lossy(&b)),
                PtyEvent::Exit(c) => {
                    code = Some(c);
                    break;
                }
            }
        }
        assert!(text.contains("taco-pty-ok"), "output was {text:?}");
        assert_eq!(code, Some(0));
    }

    #[test]
    fn the_watcher_comes_from_the_platform() {
        let mut platform = DesktopPlatform::new();
        let mut watcher = platform.file_watcher().unwrap();
        assert!(watcher.drain().is_empty());
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn the_system_clipboard_round_trips_text() {
        let mut clipboard = SystemClipboard::default();
        clipboard.set_text("zażółć gęślą jaźń").unwrap();
        assert_eq!(clipboard.get_text().unwrap(), "zażółć gęślą jaźń");
    }
}
