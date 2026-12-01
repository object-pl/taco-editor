//! The announcer side of Contract Net (spec 7.1): announce, collect offers, score, award.
//! One announcer decides, so no leader and no consensus are needed. Also pins (spec 7.2), the
//! re-announcement of a task whose node disappeared (spec 7.3) and the "why here" record.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use taco_exec::{Task, TaskId, WorkKind};
use taco_policy::{NodeId, ProjectPolicy, Rejection};

use crate::bid::{Announcement, Bid, Offer};
use crate::score::{BiddingProfile, Score, ScoringStrategy};
use crate::transport::Transport;

/// A pin of work to a machine: permanent, for a project, a kind of work or both
/// (`None` matches anything).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub project: Option<String>,
    pub kind: Option<WorkKind>,
    pub node: NodeId,
}

/// The permanent pins. A one-off pin is passed to [`Scheduler::place`] and wins over these.
#[derive(Clone, Debug, Default)]
pub struct PinBook {
    pins: Vec<Pin>,
}

impl PinBook {
    pub fn add(&mut self, pin: Pin) {
        self.pins.retain(|p| p.project != pin.project || p.kind != pin.kind);
        self.pins.push(pin);
    }

    pub fn remove(&mut self, project: Option<&str>, kind: Option<WorkKind>) {
        self.pins.retain(|p| p.project.as_deref() != project || p.kind != kind);
    }

    /// The most specific pin that matches the task: project and kind, then one of them,
    /// then a pin for everything.
    pub fn lookup(&self, task: &Task) -> Option<&NodeId> {
        self.pins
            .iter()
            .filter(|p| p.project.as_deref().is_none_or(|x| x == task.project) && p.kind.is_none_or(|k| k == task.kind))
            .max_by_key(|p| usize::from(p.project.is_some()) + usize::from(p.kind.is_some()))
            .map(|p| &p.node)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OfferRecord {
    pub offer: Offer,
    pub score: Score,
}

/// The "why here" record of one placement: who offered, who dropped out and why, how the
/// offers scored (spec 7.2).
#[derive(Clone, Debug, PartialEq)]
pub struct WhyHere {
    pub task: TaskId,
    pub profile: String,
    pub strategy: String,
    pub pin: Option<NodeId>,
    /// Best score first.
    pub offers: Vec<OfferRecord>,
    pub filtered: Vec<(NodeId, Rejection)>,
    /// Nodes that should have answered and did not, or did not take the task.
    pub silent: Vec<NodeId>,
    pub winner: Option<NodeId>,
}

impl WhyHere {
    /// The record as lines of text, for the view beside the task.
    pub fn render(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "{}: profile {}, scoring {}", self.task, self.profile, self.strategy);
        if let Some(p) = &self.pin {
            let _ = writeln!(s, "pinned to {p}");
        }
        for r in &self.offers {
            let mark = if self.winner.as_ref() == Some(&r.offer.node) { "chosen" } else { "offer" };
            let parts: Vec<String> = r.score.parts.iter().map(|(n, c)| format!("{n} {c:.2}")).collect();
            let _ = writeln!(
                s,
                "{mark}: {} score {:.2} (about {:.0} s; {})",
                r.offer.node,
                r.score.total,
                r.offer.estimated_secs,
                parts.join(", ")
            );
        }
        for (n, rej) in &self.filtered {
            let _ = writeln!(s, "dropped out: {n}: {} ({})", rej.reason, rej.filter);
        }
        for n in &self.silent {
            let _ = writeln!(s, "no answer: {n}");
        }
        s
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Awarded(NodeId),
    /// Nobody made an offer.
    NoOffers,
    /// The pinned machine did not answer. The task was not sent elsewhere; the user decides.
    PinnedUnavailable(NodeId),
    /// The pinned machine cannot take the task (policy or its own rules), with the reason.
    PinRejected(NodeId, Rejection),
    /// The task lost its node more often than the scheduler is willing to announce it again.
    GaveUp {
        attempts: u32,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    pub task: TaskId,
    pub outcome: Outcome,
    pub why: WhyHere,
}

impl Placement {
    /// A sentence for the user, including what went wrong.
    pub fn message(&self) -> String {
        match &self.outcome {
            Outcome::Awarded(n) => format!("{} runs on {n}", self.task),
            Outcome::NoOffers => {
                format!("{}: no machine made an offer ({} dropped out)", self.task, self.why.filtered.len())
            }
            Outcome::PinnedUnavailable(n) => format!(
                "{}: the pinned machine {n} is not available; the task was not sent to another machine",
                self.task
            ),
            Outcome::PinRejected(n, r) => {
                format!("{}: the pinned machine {n} cannot take it: {}", self.task, r.reason)
            }
            Outcome::GaveUp { attempts } => {
                format!("{}: gave up after {attempts} attempts", self.task)
            }
        }
    }
}

/// Defaults for the estimates the announcer cannot know yet.
#[derive(Clone, Copy, Debug)]
pub struct Hints {
    pub baseline_secs: f64,
    pub snapshot_mb: f64,
    pub cold_factor: Option<f64>,
}

impl Default for Hints {
    fn default() -> Self {
        Hints { baseline_secs: 60.0, snapshot_mb: 100.0, cold_factor: None }
    }
}

struct Tracked {
    task: Task,
    policy: ProjectPolicy,
    pin: Option<NodeId>,
    node: NodeId,
    attempts: u32,
}

pub struct Scheduler<T: Transport> {
    transport: T,
    strategy: Box<dyn ScoringStrategy>,
    profile: BiddingProfile,
    pub pins: PinBook,
    pub hints: Hints,
    /// How many times a task is announced in all, the first announcement included.
    pub max_attempts: u32,
    tracked: HashMap<TaskId, Tracked>,
}

impl<T: Transport> Scheduler<T> {
    pub fn new(transport: T, profile: BiddingProfile) -> Self {
        Scheduler {
            transport,
            strategy: Box::new(profile.strategy()),
            profile,
            pins: PinBook::default(),
            hints: Hints::default(),
            max_attempts: 3,
            tracked: HashMap::new(),
        }
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Chooses a profile and the scoring that goes with it.
    pub fn set_profile(&mut self, profile: BiddingProfile) {
        self.strategy = Box::new(profile.strategy());
        self.profile = profile;
    }

    /// Replaces the scoring only; the profile still decides who may bid.
    pub fn set_strategy(&mut self, strategy: Box<dyn ScoringStrategy>) {
        self.strategy = strategy;
    }

    /// Announces `task` and awards it. `one_off_pin` wins over a permanent pin.
    pub fn place(&mut self, task: &Task, policy: &ProjectPolicy, one_off_pin: Option<NodeId>) -> Placement {
        let pin = one_off_pin.or_else(|| self.pins.lookup(task).cloned());
        self.place_inner(task, policy, pin, 1, &BTreeSet::new())
    }

    fn place_inner(
        &mut self,
        task: &Task,
        policy: &ProjectPolicy,
        pin: Option<NodeId>,
        attempt: u32,
        excluded: &BTreeSet<NodeId>,
    ) -> Placement {
        let ann = Announcement {
            task: task.clone(),
            policy: policy.clone(),
            pin: pin.clone(),
            profile: self.profile.clone(),
            baseline_secs: self.hints.baseline_secs,
            snapshot_mb: self.hints.snapshot_mb,
            cold_factor: self.hints.cold_factor,
        };
        let replies: Vec<(NodeId, Bid)> =
            self.transport.announce(&ann).into_iter().filter(|(n, _)| !excluded.contains(n)).collect();

        let mut why = WhyHere {
            task: task.id,
            profile: self.profile.name.clone(),
            strategy: self.strategy.name().to_owned(),
            pin: pin.clone(),
            offers: Vec::new(),
            filtered: Vec::new(),
            silent: Vec::new(),
            winner: None,
        };
        let answered: BTreeSet<&NodeId> = replies.iter().map(|(n, _)| n).collect();
        why.silent = self.transport.members().into_iter().map(|s| s.id).filter(|n| !answered.contains(n)).collect();
        let mut pin_bid: Option<&Bid> = None;
        for (node, bid) in &replies {
            if pin.as_ref() == Some(node) {
                pin_bid = Some(bid);
            }
            match bid {
                Bid::Offer(o) => {
                    let score = self.strategy.score(&o.factors);
                    why.offers.push(OfferRecord { offer: o.clone(), score });
                }
                Bid::Declined(r) => why.filtered.push((node.clone(), r.clone())),
            }
        }
        why.offers.sort_by(|a, b| {
            b.score
                .total
                .total_cmp(&a.score.total)
                .then(a.offer.estimated_secs.total_cmp(&b.offer.estimated_secs))
                .then(a.offer.node.cmp(&b.offer.node))
        });

        if let Some(p) = &pin {
            // A pinned task goes to the pinned machine or nowhere (spec 7.2).
            match pin_bid {
                None => {
                    return self.done(task, why, Outcome::PinnedUnavailable(p.clone()));
                }
                Some(Bid::Declined(r)) => {
                    let outcome = Outcome::PinRejected(p.clone(), r.clone());
                    return self.done(task, why, outcome);
                }
                Some(Bid::Offer(_)) => {}
            }
        }

        let ranked: Vec<NodeId> = why.offers.iter().map(|r| r.offer.node.clone()).collect();
        for node in ranked {
            match self.transport.award(&node, task) {
                Ok(()) => {
                    why.winner = Some(node.clone());
                    self.tracked.insert(
                        task.id,
                        Tracked {
                            task: task.clone(),
                            policy: policy.clone(),
                            pin: pin.clone(),
                            node: node.clone(),
                            attempts: attempt,
                        },
                    );
                    return self.done(task, why, Outcome::Awarded(node));
                }
                // The node vanished between its offer and the award: try the next one.
                Err(_) => {
                    why.offers.retain(|r| r.offer.node != node);
                    why.silent.push(node.clone());
                    if pin.as_ref() == Some(&node) {
                        return self.done(task, why, Outcome::PinnedUnavailable(node));
                    }
                }
            }
        }
        self.done(task, why, Outcome::NoOffers)
    }

    fn done(&self, task: &Task, why: WhyHere, outcome: Outcome) -> Placement {
        Placement { task: task.id, outcome, why }
    }

    /// The task ended; it is no longer watched.
    pub fn finished(&mut self, task: TaskId) {
        self.tracked.remove(&task);
    }

    /// The node where a running task was awarded.
    pub fn node_of(&self, task: TaskId) -> Option<&NodeId> {
        self.tracked.get(&task).map(|t| &t.node)
    }

    /// A node disappeared (the transport saw the connection drop or the gossip expired it).
    /// Every task awarded to it is announced again; the node is not asked.
    pub fn node_lost(&mut self, node: &NodeId) -> Vec<Placement> {
        let lost: Vec<TaskId> = self.tracked.iter().filter(|(_, t)| &t.node == node).map(|(id, _)| *id).collect();
        let excluded: BTreeSet<NodeId> = [node.clone()].into();
        let mut out = Vec::new();
        for id in lost {
            let Some(t) = self.tracked.remove(&id) else { continue };
            if t.attempts >= self.max_attempts {
                let why = WhyHere {
                    task: id,
                    profile: self.profile.name.clone(),
                    strategy: self.strategy.name().to_owned(),
                    pin: t.pin.clone(),
                    offers: Vec::new(),
                    filtered: Vec::new(),
                    silent: vec![node.clone()],
                    winner: None,
                };
                out.push(Placement { task: id, outcome: Outcome::GaveUp { attempts: t.attempts }, why });
                continue;
            }
            out.push(self.place_inner(&t.task, &t.policy, t.pin.clone(), t.attempts + 1, &excluded));
        }
        out.sort_by_key(|p| p.task);
        out
    }

    /// Compares the nodes holding tasks with the nodes the gossip lists and announces again
    /// the tasks of those that are gone.
    pub fn reap(&mut self) -> Vec<Placement> {
        let alive: BTreeSet<NodeId> = self.transport.members().into_iter().map(|s| s.id).collect();
        let gone: BTreeSet<NodeId> =
            self.tracked.values().map(|t| t.node.clone()).filter(|n| !alive.contains(n)).collect();
        gone.iter().flat_map(|n| self.node_lost(n)).collect()
    }
}
