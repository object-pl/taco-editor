//! The world of one scenario: the driver, the project folder and the settings read from the
//! environment. The environment is the only configuration; see `docs/testing.md`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use cucumber::World;
use taco_automation::TreeSnapshot;

use crate::driver::Driver;
use crate::headless::HeadlessDriver;
use crate::project::Project;
use crate::remote::RemoteDriver;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The editor in this process on the headless platform.
    Headless,
    /// The editor in this process behind a real endpoint on loopback.
    Loopback,
    /// A running Taco somewhere else, reached through the endpoint.
    Remote,
    /// The web build in a headless browser, with a node and a relay (phase 9).
    Browser,
    /// Nodes on other machines over the real internet (`scripts/internet-check.sh`, `internet.feature`).
    Internet,
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub kind: Kind,
    /// `windows` or `android`, for the remote kind.
    pub platform: &'static str,
    pub addr: Option<String>,
    pub token: Option<String>,
    /// The folder the remote application has open, when this machine can write to it.
    pub project_dir: Option<PathBuf>,
    pub report_dir: Option<PathBuf>,
    pub wait: Duration,
}

impl Settings {
    /// `TACO_DRIVER` (`headless`, `loopback`, `remote`), `TACO_REMOTE_ADDR`, `TACO_REMOTE_TOKEN`,
    /// `TACO_PLATFORM` (`windows`, `android`), `TACO_PROJECT_DIR`, `TACO_REPORT_DIR`,
    /// `TACO_WAIT_SECONDS`. `internet` runs `scripts/internet-check.sh`, which reads its own variables.
    pub fn from_env() -> Settings {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let kind = match var("TACO_DRIVER").as_deref() {
            None | Some("headless") => Kind::Headless,
            Some("loopback") => Kind::Loopback,
            Some("remote") => Kind::Remote,
            Some("browser") => Kind::Browser,
            Some("internet") => Kind::Internet,
            Some(other) => panic!("TACO_DRIVER={other}: expected headless, loopback, remote, browser or internet"),
        };
        let platform = match var("TACO_PLATFORM").as_deref() {
            None | Some("windows") => "windows",
            Some("android") => "android",
            Some(other) => panic!("TACO_PLATFORM={other}: expected windows or android"),
        };
        Settings {
            kind,
            platform,
            addr: var("TACO_REMOTE_ADDR"),
            token: var("TACO_REMOTE_TOKEN"),
            project_dir: var("TACO_PROJECT_DIR").map(PathBuf::from),
            report_dir: var("TACO_REPORT_DIR").map(PathBuf::from),
            wait: Duration::from_secs_f64(var("TACO_WAIT_SECONDS").and_then(|v| v.parse().ok()).unwrap_or(10.0)),
        }
    }

    /// The profile a scenario is selected against, known before any scenario starts.
    pub fn profile(&self) -> crate::driver::Profile {
        match self.kind {
            Kind::Headless => crate::driver::Profile { name: "headless", files: true },
            Kind::Loopback => crate::driver::Profile { name: "loopback", files: true },
            Kind::Remote => crate::driver::Profile { name: self.platform, files: self.project_dir.is_some() },
            Kind::Browser => crate::driver::Profile { name: "browser", files: true },
            Kind::Internet => crate::driver::Profile { name: "internet", files: false },
        }
    }
}

pub struct TacoWorld {
    pub settings: Settings,
    pub project: Option<Project>,
    pub driver: Option<Box<dyn Driver>>,
    /// The scenario wants the scripted language server in the project it opens.
    pub fake_lsp: bool,
    /// The scenario wants auto save on (the demo project turns it off so saving stays a step).
    pub auto_save: bool,
    /// The devices of a multi-device scenario, once `Given the desktop and the tablet belong to
    /// one group` has made them, and the one the steps act on.
    pub multi: Option<crate::multi::Multi>,
    pub current_device: Option<usize>,
    /// The node and the relay of a browser scenario, kept until the scenario ends.
    pub web: Option<crate::browser::WebNode>,
    /// The nodes of a scenario about tasks.
    pub nodes: Option<crate::tasks_steps::Nodes>,
    /// The nodes, the repository and the agent of an agent scenario (phase 8).
    pub agents: Option<crate::agents::Rig>,
    /// The nodes and folders of the group devices scenarios.
    pub group: Option<crate::group_steps::GroupScene>,
    /// The folders, the words and the remote of the recovery code scenarios.
    pub recovery: Option<crate::recovery_steps::RecoveryScene>,
    /// The recordings, nodes and remotes of the encrypted traffic scenarios.
    pub secure: Box<crate::encrypted::Secure>,
    /// The `key=value` lines of the last run of `scripts/internet-check.sh`.
    pub internet: std::collections::BTreeMap<String, String>,
    /// What the screen reader said in the last move, and the live regions noted before a step.
    pub spoken: Option<String>,
    pub live_note: Option<Vec<(String, String)>>,
}

impl std::fmt::Debug for TacoWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TacoWorld").field("settings", &self.settings).finish_non_exhaustive()
    }
}

impl World for TacoWorld {
    type Error = std::convert::Infallible;

    async fn new() -> Result<Self, Self::Error> {
        Ok(TacoWorld {
            settings: Settings::from_env(),
            project: None,
            driver: None,
            fake_lsp: false,
            auto_save: false,
            multi: None,
            current_device: None,
            web: None,
            nodes: None,
            agents: None,
            group: None,
            recovery: None,
            secure: Default::default(),
            internet: Default::default(),
            spoken: None,
            live_note: None,
        })
    }
}

impl TacoWorld {
    /// Starts the application on the demo project with the driver the settings name.
    pub fn open_demo_project(&mut self) {
        self.driver = None;
        let s = self.settings.clone();
        let driver: Box<dyn Driver> = match s.kind {
            Kind::Headless => {
                let project = Project::demo_in_temp();
                if self.fake_lsp {
                    project.use_fake_lsp();
                }
                if self.auto_save {
                    project.use_auto_save();
                }
                let d = HeadlessDriver::start(project.dir());
                self.project = Some(project);
                Box::new(d)
            }
            Kind::Loopback => {
                let project = Project::demo_in_temp();
                if self.fake_lsp {
                    project.use_fake_lsp();
                }
                if self.auto_save {
                    project.use_auto_save();
                }
                let d = RemoteDriver::loopback(project.dir()).unwrap_or_else(|e| panic!("loopback: {e}"));
                self.project = Some(project);
                Box::new(d)
            }
            Kind::Browser => panic!("a browser scenario starts with: Given a node hosts a session of the demo project"),
            Kind::Internet => panic!("an internet scenario runs scripts/internet-check.sh; it opens no editor"),
            Kind::Remote => {
                self.project = s.project_dir.as_deref().map(Project::demo_in);
                if let (Some(project), true) = (&self.project, self.fake_lsp) {
                    project.use_fake_lsp();
                }
                if let (Some(project), true) = (&self.project, self.auto_save) {
                    project.use_auto_save();
                }
                let addr = s.addr.as_deref().expect("TACO_REMOTE_ADDR for the remote driver");
                let token = s.token.as_deref().expect("TACO_REMOTE_TOKEN for the remote driver");
                let mut d = RemoteDriver::connect(addr, token, s.platform, self.project.is_some())
                    .unwrap_or_else(|e| panic!("connecting to {addr}: {e}"));
                d.reset_ui().unwrap_or_else(|e| panic!("resetting the application: {e}"));
                Box::new(d)
            }
        };
        self.driver = Some(driver);
        // The project is open when its files are in the tree; a watcher may need a moment.
        self.eventually("the file tree to list README.md", |t| t.find("tree item", "README.md").map(|_| ()));
    }

    pub fn driver(&mut self) -> &mut dyn Driver {
        self.active_driver().expect("a step must start the application first: Given the demo project is open")
    }

    /// The driver the steps act on: the current device of a multi-device scenario, else the one
    /// application of the scenario.
    pub fn active_driver(&mut self) -> Option<&mut (dyn Driver + '_)> {
        if let (Some(m), Some(i)) = (self.multi.as_mut(), self.current_device) {
            return m.driver(i);
        }
        match self.driver.as_mut() {
            Some(d) => Some(&mut **d),
            None => None,
        }
    }

    pub fn tree(&mut self) -> TreeSnapshot {
        self.driver().tree().unwrap_or_else(|e| panic!("reading the tree: {e}"))
    }

    /// Polls the tree until `check` returns a value or the wait time is over; the failure
    /// message carries the whole tree.
    pub fn eventually<T>(&mut self, what: &str, mut check: impl FnMut(&TreeSnapshot) -> Option<T>) -> T {
        let deadline = Instant::now() + self.settings.wait;
        loop {
            let tree = self.tree();
            if let Some(v) = check(&tree) {
                return v;
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for {what}\n{}", tree.dump());
            }
            self.driver().wait(Duration::from_millis(50));
        }
    }
}
