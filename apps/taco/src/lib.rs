//! The Taco editor as a program: the winit host around `taco-app`.
//!
//! `taco folder...` opens the folders as workspaces. The group and machine settings are
//! `group.toml` and `machine.toml` in the configuration folder (`%APPDATA%\Taco`, or
//! `$XDG_CONFIG_HOME/taco`, or `~/.config/taco`); `TACO_CONFIG_DIR` overrides it. The project
//! settings are `.taco/settings.toml` inside a workspace.

#[cfg(target_os = "android")]
mod android_ime;
mod runner;

use std::path::PathBuf;

pub use runner::run;
use taco_app::{HostPaths, WorkspaceSpec};

/// What to open: the folders and where the settings files of this device are.
pub struct Launch {
    pub folders: Vec<PathBuf>,
    pub host: HostPaths,
}

impl Launch {
    pub fn from_args(args: impl Iterator<Item = String>, config_dir: Option<PathBuf>) -> Launch {
        let mut folders: Vec<PathBuf> = args.map(PathBuf::from).collect();
        if folders.is_empty() {
            folders.push(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        }
        let host = HostPaths {
            group: config_dir.as_ref().map(|d| d.join("group.toml")),
            machine: config_dir.map(|d| d.join("machine.toml")),
        };
        Launch { folders, host }
    }

    /// The workspaces that could be opened; a folder that cannot be is reported and skipped.
    pub fn specs(&self) -> Vec<WorkspaceSpec> {
        self.folders
            .iter()
            .filter_map(|f| match WorkspaceSpec::local(f) {
                Ok(s) => Some(s),
                Err(e) => {
                    log::error!("{}: {e}", f.display());
                    eprintln!("{}: {e}", f.display());
                    None
                }
            })
            .collect()
    }
}

/// The folder of the group and machine settings on this system.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("TACO_CONFIG_DIR") {
        return Some(PathBuf::from(d));
    }
    if cfg!(windows) {
        return std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Taco"));
    }
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(x).join("taco"));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config").join("taco"))
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    runner::run_android(app);
}
