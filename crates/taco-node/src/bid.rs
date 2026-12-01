//! The participant side of Contract Net (spec 7.1): a node receives an announcement, runs it
//! through the filter chain and answers with an offer or with the reason it dropped out.

use std::io;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use taco_exec::run::{TaskEvent, TaskResult, TaskRun};
use taco_exec::{Task, WorkKind};
use taco_policy::{FilterChain, Machine, MachineSettings, NodeId, ProjectPolicy, Rejection, Request};

use crate::caps::NodeState;
use crate::score::{BiddingProfile, Factors};

/// Step 1 of Contract Net: what the announcer says to the group.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Announcement {
    pub task: Task,
    /// The hard rules of the project, read by the announcer from `.taco/policy.toml`.
    pub policy: ProjectPolicy,
    /// A one-off or permanent pin that applies to this task.
    pub pin: Option<NodeId>,
    pub profile: BiddingProfile,
    /// How long the task takes on the reference machine (a warm 8-core machine), as the
    /// announcer remembers it from earlier runs.
    pub baseline_secs: f64,
    /// Size of the snapshot a node without it must fetch.
    pub snapshot_mb: f64,
    /// How many times longer the task takes without a warm `target/`, as measured on earlier
    /// runs of this project; `None` until there is a history (the node then assumes a default).
    pub cold_factor: Option<f64>,
}

/// Step 2: an offer with the estimated time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub node: NodeId,
    pub estimated_secs: f64,
    pub factors: Factors,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Bid {
    Offer(Offer),
    /// The node dropped out in the filter phase and says why.
    Declined(Rejection),
}

/// A node as a bidder: its state, the owner's settings and the filter chain.
pub struct NodeAgent {
    pub state: NodeState,
    pub settings: MachineSettings,
    /// The owner paused the node (tray menu): it declines every announcement, whatever the
    /// filter chain says, and keeps the tasks it already runs.
    pub paused: bool,
}

/// A throughput the transfer is assumed to run at, in MB per second.
const TRANSFER_MB_PER_SEC: f64 = 10.0;
/// A task on a node without a warm `target/` takes this many times longer.
const COLD_FACTOR: f64 = 2.5;
/// Cores of the reference machine the announcer's baseline refers to.
const REFERENCE_CORES: f64 = 8.0;

impl NodeAgent {
    pub fn new(state: NodeState, settings: MachineSettings) -> Self {
        let mut state = state;
        state.caps.labels = settings.labels.clone();
        NodeAgent { state, settings, paused: false }
    }

    pub fn id(&self) -> &NodeId {
        &self.state.id
    }

    /// The facts the filters look at.
    pub fn machine(&self) -> Machine {
        let mut m = Machine::new(&self.state.id.0).with_settings(&self.settings);
        m.os = self.state.caps.os;
        m.toolchains = self.state.caps.toolchains.clone();
        m.power = self.state.caps.power;
        m.asleep = self.state.asleep;
        m
    }

    /// Filter phase and offer. A rejected node sends no offer; it answers with the reason.
    pub fn bid(&self, ann: &Announcement) -> Bid {
        if self.paused {
            return Bid::Declined(Rejection {
                filter: "owner".into(),
                reason: "the owner paused this node: it takes no new tasks".into(),
            });
        }
        let chain = FilterChain::standard(ann.policy.clone());
        let machine = self.machine();
        let request = Request { task: &ann.task, pin: ann.pin.as_ref() };
        if let Err(r) = chain.evaluate(&request, &machine) {
            return Bid::Declined(r);
        }
        if ann.profile.desktops_only && !self.state.caps.form_factor.is_stationary() {
            return Bid::Declined(Rejection {
                filter: "bidding profile".into(),
                reason: format!(
                    "the profile `{}` takes only desktops and servers and the machine is a {}",
                    ann.profile.name, self.state.caps.form_factor
                ),
            });
        }

        let warm = self.state.warm_projects.contains(&ann.task.project);
        let transfer_mb = if self.state.snapshots.contains(&ann.task.snapshot) {
            0.0
        } else if warm {
            // A warm worktree takes the new snapshot as a diff (spec 8).
            ann.snapshot_mb * 0.1
        } else {
            ann.snapshot_mb
        };
        let load = self.state.load();
        let free_cores = (f64::from(self.state.caps.cores) * (1.0 - load)).max(0.5);
        let speed = (REFERENCE_CORES / free_cores).clamp(0.25, 8.0);
        let estimated_secs =
            ann.baseline_secs * if warm { 1.0 } else { ann.cold_factor.unwrap_or(COLD_FACTOR) } * speed
                + transfer_mb / TRANSFER_MB_PER_SEC;

        Bid::Offer(Offer {
            node: self.state.id.clone(),
            estimated_secs,
            factors: Factors {
                warm_cache: warm,
                cores: self.state.caps.cores,
                load,
                power: self.state.caps.power,
                transfer_mb,
                availability: self.state.availability,
            },
        })
    }

    /// Step 3, on the node: the task was awarded to it.
    pub fn begin(&mut self, task: &Task) {
        self.state.running += 1;
        self.state.snapshots.insert(task.snapshot.clone());
    }

    /// The task ended. A build or test that succeeded leaves a warm `target/`.
    pub fn finish(&mut self, task: &Task, success: bool) {
        self.state.running = self.state.running.saturating_sub(1);
        if success && matches!(task.kind, WorkKind::Build | WorkKind::Test) {
            self.state.warm_projects.insert(task.project.clone());
        }
    }
}

/// Where a task ran and how long it took, for the line the UI shows beside it
/// ("test: desk, 4 s", spec 8).
#[derive(Clone, Debug, PartialEq)]
pub struct Executed {
    pub node: NodeId,
    pub kind: WorkKind,
    pub elapsed: Duration,
    pub exit_code: i32,
}

impl std::fmt::Display for Executed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}, {} s", self.kind, self.node, self.elapsed.as_secs().max(1))
    }
}

/// Runs `task` in `worktree` on this node, streaming events to `on_event`.
pub fn execute(
    node: &NodeId,
    task: &Task,
    worktree: &Path,
    on_event: impl FnMut(TaskEvent),
) -> io::Result<(Executed, TaskResult)> {
    let result = TaskRun::start(task, worktree)?.finish(on_event)?;
    let executed =
        Executed { node: node.clone(), kind: task.kind, elapsed: result.elapsed, exit_code: result.exit.code };
    Ok((executed, result))
}
