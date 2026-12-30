//! The remote adapter: any running Taco with the automation endpoint on, reached over TCP. The
//! same adapter drives a window on this machine, the Windows VM and the tablet (the endpoint is
//! bound to the device's localhost and `adb forward` brings it here).
//!
//! [`Loopback`] runs the editor on a thread of this process behind a real endpoint, so the
//! remote path (socket, token, JSON, settling) is exercised in CI without a device.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use taco_app::{WorkspaceSpec, new_shell};
use taco_automation::host::Hosted;
use taco_automation::{ActionKind, Client, Config, Target, Traversal, TreeSnapshot, Unit};
use taco_platform::headless::HeadlessWindow;
use taco_platform::{App, Context};
use taco_platform_desktop::DesktopPlatform;

use crate::driver::{Driver, DriverError, Profile, Result};

pub struct RemoteDriver {
    profile: Profile,
    client: Client,
    /// Keeps a loopback application alive for as long as the driver.
    _loopback: Option<Loopback>,
}

impl RemoteDriver {
    /// Connects to an application that is already running. `platform` is `windows` or `android`.
    pub fn connect(addr: &str, token: &str, platform: &'static str, files: bool) -> Result<RemoteDriver> {
        let client = Client::connect(addr, token)?;
        let mut d = RemoteDriver { profile: Profile { name: platform, files }, client, _loopback: None };
        let hello = d.client.hello()?;
        eprintln!("connected to {} on {} ({}x{})", hello.program, hello.platform, hello.width, hello.height);
        Ok(d)
    }

    /// Starts the editor on `folder` in this process behind the endpoint and connects to it.
    pub fn loopback(folder: &Path) -> Result<RemoteDriver> {
        let app = Loopback::start(folder);
        let client = Client::connect(&app.addr, &app.token)?;
        let mut d = RemoteDriver { profile: Profile { name: "loopback", files: true }, client, _loopback: Some(app) };
        // The same start-state reset as on a device, so the two paths behave alike.
        d.reset_ui()?;
        Ok(d)
    }

    /// Returns a long-running application to its start state: no palette, no tabs, explorer.
    /// A tab with unsaved text is closed by the second Ctrl+W, which drops the text.
    pub fn reset_ui(&mut self) -> Result<()> {
        self.client.key("escape")?;
        // Chords need a focused element to travel from (a fresh start on the tablet has none,
        // and a closed tab takes its focus with it). The explorer and the editor may have been hidden by
        // an earlier scenario; their rail buttons work with any focus, and press a panel on only when it is off.
        for panel in ["Explorer", "Editor"] {
            let tree = self.client.tree()?;
            if tree.find("button", panel).and_then(|n| n.toggled.as_deref()) != Some("true") {
                self.client.act(Target::find("button", panel), ActionKind::Click)?;
            }
        }
        // A search that was left on (a hit was opened) shows its results in place of the tree; Escape in
        // its field ends it.
        if self.client.tree()?.find("tree", "Project files").is_none() {
            self.client.act(Target::find("text input", "Search in files"), ActionKind::Focus)?;
            self.client.key("escape")?;
        }
        self.client.act(Target::find("tree", "Project files"), ActionKind::Focus)?;
        for _ in 0..40 {
            let tree = self.client.tree()?;
            if tree.by_role("tab").is_empty() {
                break;
            }
            self.client.key("ctrl-w")?;
            self.client.key("ctrl-w")?;
        }
        // The bottom panel: a click works with any focus; Ctrl+J would go to the terminal when
        // it has focus, and a key that toggles the Problems panel would close one that is open.
        for panel in ["Terminal", "Problems", "Tasks", "Test explorer", "Agents", "Source control", "References"] {
            let tree = self.client.tree()?;
            if tree.find("button", panel).and_then(|n| n.toggled.as_deref()) == Some("true") {
                self.client.act(Target::find("button", panel), ActionKind::Click)?;
            }
        }
        self.client.key("ctrl-shift-e")?;
        // On the tablet a fresh start has no focused element and chords do nothing until
        // something is focused (found by this suite, see docs/testing.md); the file tree is the
        // natural place for the keyboard to start.
        self.client.act(Target::find("tree", "Project files"), ActionKind::Focus)?;
        Ok(())
    }
}

impl Driver for RemoteDriver {
    fn profile(&self) -> &Profile {
        &self.profile
    }

    fn tree(&mut self) -> Result<TreeSnapshot> {
        Ok(self.client.tree()?)
    }

    fn act(&mut self, target: &Target, kind: ActionKind) -> Result<()> {
        Ok(self.client.act(target.clone(), kind)?)
    }

    fn key(&mut self, keys: &str) -> Result<()> {
        Ok(self.client.key(keys)?)
    }

    fn text(&mut self, text: &str) -> Result<()> {
        Ok(self.client.text(text)?)
    }

    fn traverse(&mut self, unit: Unit, forward: bool, extend: bool) -> Result<Traversal> {
        Ok(self.client.traverse(unit, forward, extend)?)
    }

    fn screenshot(&mut self) -> Result<Vec<u8>> {
        self.client.screenshot().map_err(|e| DriverError(e.0))
    }

    fn wait(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// The editor on its own thread, with the endpoint on an ephemeral loopback port.
pub struct Loopback {
    addr: String,
    token: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Loopback {
    fn start(folder: &Path) -> Loopback {
        let folder = folder.to_owned();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("taco-loopback".into())
            .spawn(move || {
                // The application is not `Send`, so it is built where it runs.
                let specs = vec![WorkspaceSpec::local(&folder).expect("the project folder")];
                let shell = new_shell(false, specs, crate::project::quiet_host());
                let config = Config { addr: "127.0.0.1:0".into(), token: None };
                let mut app = Hosted::new(shell, Some(config));
                let server = app.server().expect("the endpoint is bound");
                tx.send((server.addr().to_string(), server.token().to_owned())).expect("the test is waiting");
                let (mut platform, mut window) = (DesktopPlatform::new().without_trash(), HeadlessWindow::default());
                let start = Instant::now();
                while !flag.load(Ordering::Relaxed) {
                    let now = start.elapsed().as_secs_f64();
                    if app.needs_frame(now) {
                        app.frame(&mut Context { platform: &mut platform, window: &mut window, now });
                    } else {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                }
            })
            .expect("spawn the loopback application");
        let (addr, token) = rx.recv_timeout(Duration::from_secs(30)).expect("the loopback application starts");
        Loopback { addr, token, stop, thread: Some(thread) }
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
