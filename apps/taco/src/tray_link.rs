//! The editor's connection to its group on a desktop: the node of the device is the tray process,
//! and the editor never hosts a node itself.
//!
//! At the start the editor looks for the tray on its local link (`taco_node_runner::ipc`); if it is
//! not there, the editor starts the program the installer put next to the node package and waits
//! for it for five seconds (`taco_node_runner::start`). Where the program is: `TACO_TRAY_EXE`, a
//! program next to the editor, the package folder named by the installer's `state.json`, or the
//! value of the start at login. If there is none, the node is not installed and the editor runs
//! without a group, and says so in the status bar and in the Group panel. If the tray goes away
//! later, the next request or the next look of the link (every second) starts it again, at most
//! once in 15 seconds.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use taco_app::Connectors;
use taco_node_runner::ipc::{IPC_PROTOCOL_VERSION, IpcClient, build_version, probe, probe_status};
use taco_node_runner::start::{self, Outcome, Supervisor, SystemLauncher, Wait};

/// The least time between two starts of the tray by the editor.
const RESTART_GAP: Duration = Duration::from_secs(4);

/// Faster wait parameters used when reviving a local node that just restarted.
const REVIVE_WAIT: Wait = Wait { total: Duration::from_secs(3), poll: Duration::from_millis(50) };

/// Makes sure the tray runs with a compatible version, and returns the connectors that reach the
/// group through it, with the sentence for the Group panel when there is something to say.
pub fn connect(dir: &Path) -> (Connectors, Option<String>) {
    let outcome = start::ensure_compatible(
        dir,
        &|| probe_status(dir),
        &|pid| start::stop_owned_node(dir, pid),
        &start::locate_here,
        &SystemLauncher,
        Wait::default(),
        build_version(),
        IPC_PROTOCOL_VERSION,
    );
    match &outcome {
        Outcome::Running => log::info!("the tray runs; the editor connects to its node"),
        Outcome::Started => log::info!("the editor started the tray and connected to it"),
        Outcome::NotInstalled => log::info!("no node program found: the editor runs without a group"),
        Outcome::VersionMismatch { node, editor } => {
            log::warn!("local node version mismatch: node is {node}, editor is {editor}");
        }
        Outcome::Failed(why) => log::error!("the tray did not start: {why}"),
    }
    if outcome == Outcome::NotInstalled {
        return (Connectors::default(), outcome.note());
    }
    // A tray that did not answer in time may still come up; the connectors try again when used.
    let supervisor = Arc::new(Supervisor::new(RESTART_GAP));
    let revive = {
        let dir = dir.to_owned();
        Arc::new(move || {
            let attempt = || {
                start::ensure_compatible(
                    &dir,
                    &|| probe_status(&dir),
                    &|pid| start::stop_owned_node(&dir, pid),
                    &start::locate_here,
                    &SystemLauncher,
                    REVIVE_WAIT,
                    build_version(),
                    IPC_PROTOCOL_VERSION,
                )
            };
            if let Some(outcome) = supervisor.revive(&|| probe(&dir), &attempt) {
                match outcome {
                    Outcome::Started => log::info!("the editor started the tray again"),
                    Outcome::VersionMismatch { node, editor } => {
                        log::warn!("local node version mismatch: node is {node}, editor is {editor}");
                    }
                    Outcome::Failed(why) => log::error!("the tray did not start again: {why}"),
                    _ => {}
                }
            }
        })
    };
    let link = IpcClient::new(dir, revive).connectors();
    let connectors = Connectors {
        lsp: Some(link.lsp),
        agents: Some(link.agents),
        tasks: Some(link.tasks),
        group: Some(link.group),
        shell: Some(link.shell),
        group_note: None,
        updates: None,
    };
    (connectors, outcome.note())
}
