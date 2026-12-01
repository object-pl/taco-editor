//! The Driver port: what an acceptance step may do to a running Taco and see of it. Two
//! adapters implement it: [`crate::headless::HeadlessDriver`] runs the application in this
//! process on the headless platform, [`crate::remote::RemoteDriver`] talks to any running Taco
//! through the automation endpoint (a window on this machine, the Windows VM, the tablet over
//! `adb forward`). Steps know only this trait, so one feature file runs on both.

use std::time::Duration;

use taco_automation::{ActionKind, Target, Traversal, TreeSnapshot, Unit};

#[derive(Debug)]
pub struct DriverError(pub String);

impl std::fmt::Display for DriverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DriverError {}

impl From<taco_automation::ClientError> for DriverError {
    fn from(e: taco_automation::ClientError) -> Self {
        DriverError(e.0)
    }
}

pub type Result<T> = std::result::Result<T, DriverError>;

/// What the application under test is and what it can do. A scenario carries the tags of the
/// drivers it runs on (`@headless`, `@windows`, `@android`); `@files` needs `files`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    /// `headless`, `loopback`, `windows` or `android`.
    pub name: &'static str,
    /// The test can write and read the project folder the application has open.
    pub files: bool,
}

impl Profile {
    /// Whether a scenario with these tags belongs on this profile. `@pending` scenarios are
    /// listed by the runner and never run.
    pub fn runs(&self, tags: &[String]) -> bool {
        let has = |t: &str| tags.iter().any(|x| x == t);
        if has("pending") {
            return false;
        }
        if has("files") && !self.files {
            return false;
        }
        // Scenarios that start cargo and reach a node through a PTY: on Windows the VM checks them.
        if has("unix") && cfg!(windows) {
            return false;
        }
        // The loopback driver is the headless application behind the endpoint.
        has(self.name) || (self.name == "loopback" && has("headless"))
    }
}

pub trait Driver {
    fn profile(&self) -> &Profile;
    /// The accessibility tree of the settled application.
    fn tree(&mut self) -> Result<TreeSnapshot>;
    fn act(&mut self, target: &Target, kind: ActionKind) -> Result<()>;
    /// A key or chord in the keymap's notation.
    fn key(&mut self, keys: &str) -> Result<()>;
    fn text(&mut self, text: &str) -> Result<()>;
    /// One move of a screen reader through the focused text field, as the platform adapters
    /// compute it from the tree (`taco_automation::reader`). A driver without access to the
    /// tree's text ranges says so.
    fn traverse(&mut self, _unit: Unit, _forward: bool, _extend: bool) -> Result<Traversal> {
        Err(DriverError("this driver cannot move a screen reader's cursor".into()))
    }
    /// The current frame as PNG bytes.
    fn screenshot(&mut self) -> Result<Vec<u8>>;
    /// Lets the application run for about this long: frames on the headless adapter, sleeping
    /// on the remote one. Watchers and terminals deliver from other threads in the meantime.
    fn wait(&mut self, duration: Duration);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(t: &[&str]) -> Vec<String> {
        t.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_scenario_runs_on_the_drivers_it_names() {
        let headless = Profile { name: "headless", files: true };
        let loopback = Profile { name: "loopback", files: true };
        let android = Profile { name: "android", files: false };
        assert!(headless.runs(&tags(&["headless", "windows"])));
        assert!(loopback.runs(&tags(&["headless"])));
        assert!(!android.runs(&tags(&["headless", "windows"])));
        assert!(android.runs(&tags(&["android"])));
    }

    #[test]
    fn file_scenarios_need_a_driver_that_reaches_the_project_folder() {
        let android = Profile { name: "android", files: false };
        assert!(!android.runs(&tags(&["android", "files"])));
        assert!(!android.runs(&tags(&["pending"])));
    }
}
