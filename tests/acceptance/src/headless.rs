//! The in-process adapter: the editor on the platform services of this machine (real file
//! watcher, real PTY) with no window and no GPU, driven with the events a window would send.

use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use taco_app::WorkspaceSpec;
use taco_automation::host::{Renderer, apply_input, render_png, snapshot};
use taco_automation::protocol::Request;
use taco_automation::{ActionKind, Target, Traversal, TreeSnapshot, Unit};
use taco_platform::headless::HeadlessWindow;
use taco_platform::{
    App, Clipboard, Context, FileWatcher, Insets, Platform, PlatformError, Pty, PtySpec, UiShell, WebViewCommand,
    WebViewEvent, WebViewSync, validate_http_url,
};
use taco_platform_desktop::DesktopPlatform;

/// Wraps `DesktopPlatform` for headless acceptance runs where no OS window exists to host a native
/// child webview (or on Linux without LGPL WebKitGTK), providing an in-memory webview sink so the
/// full `taco_propose_url` -> `Panel::Web` flow is exercised end-to-end.
struct HeadlessWebPlatform {
    inner: DesktopPlatform,
    last_sync: Option<WebViewSync>,
    commands: Vec<WebViewCommand>,
    external: Vec<String>,
}

impl HeadlessWebPlatform {
    fn new() -> Self {
        Self { inner: DesktopPlatform::new(), last_sync: None, commands: Vec::new(), external: Vec::new() }
    }
}

impl Platform for HeadlessWebPlatform {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    fn clipboard(&mut self) -> &mut dyn Clipboard {
        self.inner.clipboard()
    }
    fn file_watcher(&mut self) -> std::result::Result<Box<dyn FileWatcher>, PlatformError> {
        self.inner.file_watcher()
    }
    fn has_pty(&self) -> bool {
        self.inner.has_pty()
    }
    fn spawn_pty(&mut self, spec: &PtySpec) -> std::result::Result<Box<dyn Pty>, PlatformError> {
        self.inner.spawn_pty(spec)
    }
    fn insets(&mut self, scale: f32) -> Insets {
        self.inner.insets(scale)
    }
    fn has_webview(&self) -> bool {
        true
    }
    fn webview_sync(&mut self, state: WebViewSync) {
        self.last_sync = Some(state);
    }
    fn webview_command(&mut self, cmd: WebViewCommand) -> std::result::Result<(), PlatformError> {
        if let WebViewCommand::Navigate(ref u) = cmd {
            validate_http_url(u).map_err(PlatformError)?;
        }
        self.commands.push(cmd);
        Ok(())
    }
    fn webview_poll(&mut self) -> Vec<WebViewEvent> {
        Vec::new()
    }
    fn open_external_url(&mut self, url: &str) -> std::result::Result<(), PlatformError> {
        let valid = validate_http_url(url).map_err(PlatformError)?;
        self.external.push(valid);
        Ok(())
    }
}

use crate::driver::{Driver, DriverError, Profile, Result};

/// Frames run after each input, as the endpoint's host does.
const SETTLE: usize = taco_automation::host::SETTLE_FRAMES as usize;

pub struct HeadlessDriver {
    profile: Profile,
    shell: UiShell,
    platform: Box<dyn Platform>,
    window: HeadlessWindow,
    now: f64,
    renderer: Option<Renderer>,
}

impl HeadlessDriver {
    pub fn start(folder: &Path) -> HeadlessDriver {
        HeadlessDriver::start_with(folder, crate::project::quiet_host())
    }

    /// The editor on `folder` with the given host settings: a device of a multi-device scenario
    /// has its own identity folder and machine settings.
    pub fn start_with(folder: &Path, host: taco_app::HostPaths) -> HeadlessDriver {
        HeadlessDriver::start_with_group(folder, host, None)
    }

    /// Like [`start_with`](Self::start_with), with the way to run tasks on a group when the
    /// device has a node.
    pub fn start_with_group(
        folder: &Path,
        host: taco_app::HostPaths,
        tasks: Option<std::sync::Arc<dyn taco_node::launch::TaskLauncher>>,
    ) -> HeadlessDriver {
        let specs = vec![WorkspaceSpec::local(folder).expect("the project folder")];
        let shell = taco_app::new_shell_with_connectors(false, specs, host, None, None, tasks);
        let mut d = HeadlessDriver {
            profile: Profile { name: "headless", files: true },
            shell,
            platform: Box::new(HeadlessWebPlatform::new()),
            window: HeadlessWindow::default(),
            now: 0.0,
            renderer: None,
        };
        d.frames(SETTLE);
        d
    }

    /// The editor with the connectors of a node of its own (the group panel's device list among them).
    pub fn start_with_connectors(
        folder: &Path,
        host: taco_app::HostPaths,
        connectors: taco_app::Connectors,
    ) -> HeadlessDriver {
        let specs = vec![WorkspaceSpec::local(folder).expect("the project folder")];
        let shell = taco_app::new_shell_with(false, specs, host, connectors);
        let mut d = HeadlessDriver {
            profile: Profile { name: "headless", files: true },
            shell,
            platform: Box::new(HeadlessWebPlatform::new()),
            window: HeadlessWindow::default(),
            now: 0.0,
            renderer: None,
        };
        d.frames(SETTLE);
        d
    }

    /// The editor with the way to the agents of the group, as a device that has a node of its own has.
    pub fn start_with_agents(
        folder: &Path,
        host: taco_app::HostPaths,
        agents: std::sync::Arc<dyn taco_agents::AgentsConnector>,
    ) -> HeadlessDriver {
        let specs = vec![WorkspaceSpec::local(folder).expect("the project folder")];
        let shell = taco_app::new_shell_with_connectors(false, specs, host, None, Some(agents), None);
        let mut d = HeadlessDriver {
            profile: Profile { name: "headless", files: true },
            shell,
            platform: Box::new(HeadlessWebPlatform::new()),
            window: HeadlessWindow::default(),
            now: 0.0,
            renderer: None,
        };
        d.frames(SETTLE);
        d
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.now += 0.05;
            let mut cx = Context { platform: &mut *self.platform, window: &mut self.window, now: self.now };
            self.shell.frame(&mut cx);
        }
    }

    fn input(&mut self, request: Request) -> Result<serde_json::Value> {
        self.now += 0.05;
        let mut cx = Context { platform: &mut *self.platform, window: &mut self.window, now: self.now };
        let result = apply_input(&mut self.shell, &mut cx, &request).map_err(DriverError)?;
        self.frames(SETTLE);
        Ok(result)
    }
}

impl Driver for HeadlessDriver {
    fn profile(&self) -> &Profile {
        &self.profile
    }

    fn tree(&mut self) -> Result<TreeSnapshot> {
        Ok(snapshot(&self.shell.ui).0)
    }

    fn act(&mut self, target: &Target, kind: ActionKind) -> Result<()> {
        self.input(Request::Action { target: target.clone(), kind }).map(|_| ())
    }

    fn key(&mut self, keys: &str) -> Result<()> {
        self.input(Request::Key { keys: keys.to_owned() }).map(|_| ())
    }

    fn text(&mut self, text: &str) -> Result<()> {
        self.input(Request::Text { text: text.to_owned() }).map(|_| ())
    }

    fn traverse(&mut self, unit: Unit, forward: bool, extend: bool) -> Result<Traversal> {
        let value = self.input(Request::Traverse { unit, forward, extend })?;
        serde_json::from_value(value).map_err(|e| DriverError(e.to_string()))
    }

    fn screenshot(&mut self) -> Result<Vec<u8>> {
        let (scene, clear) = self.shell.scene();
        let shot =
            render_png(&mut self.renderer, scene, clear, self.window.size, self.window.scale).map_err(DriverError)?;
        base64::engine::general_purpose::STANDARD.decode(shot.png_base64).map_err(|e| DriverError(e.to_string()))
    }

    fn wait(&mut self, duration: Duration) {
        std::thread::sleep(duration);
        self.frames(1);
    }
}
