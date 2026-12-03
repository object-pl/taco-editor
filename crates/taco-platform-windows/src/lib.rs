//! The Windows implementation of `taco_platform::Platform`: the winit window with AccessKit's
//! UI Automation adapter (from `taco-platform-winit`), the clipboard through `arboard`, ConPTY
//! through `taco-exec` and file watching through `notify` (spec 3).
//!
//! Pattern: Adapter. The crate builds on the other desktop systems too, so development and CI
//! on Linux compile it; only Windows is a supported target.

use std::time::Duration;

use taco_exec::Command;
use taco_exec::pty::{PtyRun, RunEvent};
use taco_platform::{App, Clipboard, FileWatcher, Platform, PlatformError, Pty, PtyEvent, PtySpec};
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

#[derive(Default)]
pub struct WindowsPlatform {
    clipboard: SystemClipboard,
}

impl WindowsPlatform {
    pub fn new() -> WindowsPlatform {
        WindowsPlatform::default()
    }
}

impl Platform for WindowsPlatform {
    fn name(&self) -> &'static str {
        if cfg!(windows) { "windows" } else { "desktop" }
    }

    fn clipboard(&mut self) -> &mut dyn Clipboard {
        &mut self.clipboard
    }

    fn file_watcher(&mut self) -> Result<Box<dyn FileWatcher>, PlatformError> {
        Ok(Box::new(NotifyWatcher::new()?))
    }

    fn can_pick_folder(&self) -> bool {
        cfg!(windows)
    }

    #[cfg(windows)]
    fn pick_folder(
        &mut self,
        start: Option<&std::path::Path>,
    ) -> Result<std::sync::mpsc::Receiver<Option<std::path::PathBuf>>, PlatformError> {
        let (tx, rx) = std::sync::mpsc::channel();
        let start = start.filter(|s| s.is_dir()).map(std::path::Path::to_owned);
        // The dialog waits for the person, so it runs on a thread of its own and the window keeps
        // drawing; the app reads the answer from the channel.
        std::thread::Builder::new().name("folder-dialog".into()).spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title("Open folder");
            if let Some(start) = start {
                dialog = dialog.set_directory(start);
            }
            let _ = tx.send(dialog.pick_folder());
        })?;
        Ok(rx)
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
}

/// Runs `app` in a window until it closes.
pub fn run(app: impl App + 'static, options: Options) -> Result<(), PlatformError> {
    let event_loop = taco_platform_winit::event_loop()?;
    taco_platform_winit::run(event_loop, WindowsPlatform::new(), app, options)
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
        let mut platform = WindowsPlatform::new();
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
        let mut platform = WindowsPlatform::new();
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
