//! Bidding between simulated nodes in one process (the in-process transport).

use taco_exec::{Command, Os, Task, Toolchain, WorkKind};
use taco_node::bid::NodeAgent;
use taco_node::caps::{Capabilities, FormFactor, NodeState};
use taco_node::sched::{Outcome, Pin, Scheduler};
use taco_node::score::BiddingProfile;
use taco_node::transport::{InProcessHub, Transport};
use taco_policy::{MachineSettings, NodeId, PowerState, ProjectPolicy};

fn node(id: &str, form: FormFactor, power: PowerState, cores: u32, settings: &str) -> NodeAgent {
    let settings = MachineSettings::from_toml(settings).unwrap();
    let caps = Capabilities {
        os: Some(Os::Linux),
        arch: "x86_64".into(),
        cores,
        memory_mb: Some(16384),
        toolchains: vec![Toolchain::new("rust", Some("1.85.1")), Toolchain::new("rust", Some("stable"))],
        power,
        form_factor: form,
        labels: Default::default(),
    };
    NodeAgent::new(NodeState::new(id, caps), settings)
}

fn build(id: u64) -> Task {
    Task::new(id, "taco", "snap-1", WorkKind::Build, Command::new("cargo", &["build"]))
}

/// Three nodes: `nobuilds` is excluded from builds, `battery` is cold on battery power,
/// `warm` has a built `target/` for the project.
fn three_nodes() -> InProcessHub {
    let hub = InProcessHub::new();
    let nobuilds = node(
        "nobuilds",
        FormFactor::Laptop,
        PowerState::Mains,
        16,
        "labels = [\"firmowa\"]\n[[exclude]]\nkind = \"build\"\n",
    );
    let battery = node("battery", FormFactor::Laptop, PowerState::Battery, 16, "labels = [\"firmowa\"]\n");
    let mut warm = node("warm", FormFactor::Desktop, PowerState::Mains, 8, "labels = [\"firmowa\"]\n");
    warm.state.warm_projects.insert("taco".into());
    hub.join(nobuilds);
    hub.join(battery);
    hub.join(warm);
    hub
}

#[test]
fn warm_cache_wins_the_excluded_node_sends_no_offer_and_why_here_says_so() {
    let hub = three_nodes();
    let mut sched = Scheduler::new(hub.clone(), BiddingProfile::standard());
    let placement = sched.place(&build(1), &ProjectPolicy::default(), None);

    assert_eq!(placement.outcome, Outcome::Awarded(NodeId::new("warm")));
    assert_eq!(hub.awarded_to("warm").len(), 1);
    assert!(hub.awarded_to("battery").is_empty());

    let why = &placement.why;
    assert_eq!(why.winner, Some(NodeId::new("warm")));
    // Offers: warm first, then battery. The excluded node is not among them.
    let offered: Vec<_> = why.offers.iter().map(|r| r.offer.node.0.as_str()).collect();
    assert_eq!(offered, ["warm", "battery"]);
    assert!(why.offers[0].score.total > why.offers[1].score.total);
    assert!(why.offers[0].offer.factors.warm_cache);
    assert_eq!(why.offers[1].offer.factors.power, PowerState::Battery);
    // The warm node is also the faster estimate even though it has half the cores.
    assert!(why.offers[0].offer.estimated_secs < why.offers[1].offer.estimated_secs);

    assert_eq!(why.filtered.len(), 1);
    let (who, rej) = &why.filtered[0];
    assert_eq!(who, &NodeId::new("nobuilds"));
    assert_eq!(rej.filter, "work-kind exclusion");
    assert_eq!(rej.reason, "the machine is excluded from build for all projects");

    let text = why.render();
    assert!(text.contains("chosen: warm"), "{text}");
    assert!(text.contains("offer: battery"), "{text}");
    assert!(text.contains("dropped out: nobuilds: the machine is excluded from build"), "{text}");
    assert!(text.contains("warm cache"), "{text}");

    // The same node still takes a test: the exclusion is for builds only.
    let test = Task::new(2, "taco", "snap-1", WorkKind::Test, Command::new("cargo", &["test"]));
    let p = sched.place(&test, &ProjectPolicy::default(), None);
    assert!(p.why.offers.iter().any(|r| r.offer.node.0 == "nobuilds"));
}

#[test]
fn the_save_battery_profile_prefers_mains_over_the_warm_cache_on_battery() {
    let hub = InProcessHub::new();
    let mut a = node("warm-battery", FormFactor::Laptop, PowerState::Battery, 8, "");
    a.state.warm_projects.insert("taco".into());
    hub.join(a);
    hub.join(node("cold-mains", FormFactor::Desktop, PowerState::Mains, 8, ""));

    let mut sched = Scheduler::new(hub, BiddingProfile::standard());
    let p = sched.place(&build(1), &ProjectPolicy::default(), None);
    assert_eq!(p.outcome, Outcome::Awarded(NodeId::new("warm-battery")));

    sched.finished(p.task);
    sched.set_profile(BiddingProfile::save_battery());
    let p = sched.place(&build(2), &ProjectPolicy::default(), None);
    assert_eq!(p.outcome, Outcome::Awarded(NodeId::new("cold-mains")));
    assert_eq!(p.why.profile, "save battery");
}

#[test]
fn the_desktops_only_profile_drops_laptops_with_a_reason() {
    let hub = three_nodes();
    let mut sched = Scheduler::new(hub, BiddingProfile::desktops_only());
    let p = sched.place(&build(1), &ProjectPolicy::default(), None);
    assert_eq!(p.outcome, Outcome::Awarded(NodeId::new("warm")));
    let (_, rej) = p.why.filtered.iter().find(|(n, _)| n.0 == "battery").unwrap();
    assert_eq!(rej.filter, "bidding profile");
    assert!(rej.reason.contains("machine is a laptop"), "{}", rej.reason);
}

#[test]
fn project_policy_is_applied_before_scoring() {
    let hub = InProcessHub::new();
    hub.join(node("company", FormFactor::Desktop, PowerState::Mains, 4, "labels = [\"firmowa\"]\n"));
    let mut fast_private = node("private", FormFactor::Desktop, PowerState::Mains, 32, "labels = [\"prywatna\"]\n");
    fast_private.state.warm_projects.insert("taco".into());
    hub.join(fast_private);

    let policy = ProjectPolicy::from_toml("[execution]\nrequire_labels = [\"firmowa\"]\n").unwrap();
    let mut sched = Scheduler::new(hub, BiddingProfile::standard());
    let p = sched.place(&build(1), &policy, None);
    assert_eq!(p.outcome, Outcome::Awarded(NodeId::new("company")));
    let (n, rej) = &p.why.filtered[0];
    assert_eq!(n.0, "private");
    assert_eq!(rej.filter, "project policy");
    assert!(rej.reason.contains("`firmowa`"));
}

#[test]
fn nobody_offers_when_all_nodes_are_filtered() {
    let hub = InProcessHub::new();
    hub.join(node("a", FormFactor::Desktop, PowerState::Mains, 4, "[rules]\nonly_on_mains = true\n"));
    hub.with_agent("a", |n| n.state.caps.power = PowerState::Battery);
    let mut sched = Scheduler::new(hub, BiddingProfile::standard());
    let p = sched.place(&build(1), &ProjectPolicy::default(), None);
    assert_eq!(p.outcome, Outcome::NoOffers);
    assert!(p.message().contains("1 dropped out"));
    assert!(p.why.filtered[0].1.reason.contains("mains"));
}

#[test]
fn a_one_off_pin_overrides_scoring_and_a_permanent_pin_is_lower_priority() {
    let hub = three_nodes();
    let mut sched = Scheduler::new(hub.clone(), BiddingProfile::standard());
    let p = sched.place(&build(1), &ProjectPolicy::default(), Some(NodeId::new("battery")));
    assert_eq!(p.outcome, Outcome::Awarded(NodeId::new("battery")));
    // The others dropped out because of the pin.
    let (_, rej) = p.why.filtered.iter().find(|(n, _)| n.0 == "warm").unwrap();
    assert_eq!(rej.reason, "the task is pinned to battery");

    sched.pins.add(Pin { project: Some("taco".into()), kind: None, node: NodeId::new("warm") });
    let p = sched.place(&build(2), &ProjectPolicy::default(), None);
    assert_eq!(p.outcome, Outcome::Awarded(NodeId::new("warm")));
    let p = sched.place(&build(3), &ProjectPolicy::default(), Some(NodeId::new("battery")));
    assert_eq!(p.outcome, Outcome::Awarded(NodeId::new("battery")));
}

#[test]
fn a_pin_to_a_missing_machine_says_so_and_does_not_pick_another() {
    let hub = three_nodes();
    let mut sched = Scheduler::new(hub.clone(), BiddingProfile::standard());

    // Never heard of.
    let p = sched.place(&build(1), &ProjectPolicy::default(), Some(NodeId::new("ghost")));
    assert_eq!(p.outcome, Outcome::PinnedUnavailable(NodeId::new("ghost")));
    assert!(p.message().contains("not sent to another machine"));
    assert!(p.why.winner.is_none());
    assert!(hub.awarded_to("warm").is_empty());

    // Listed but offline.
    hub.set_online("warm", false);
    let p = sched.place(&build(2), &ProjectPolicy::default(), Some(NodeId::new("warm")));
    assert_eq!(p.outcome, Outcome::PinnedUnavailable(NodeId::new("warm")));
    assert!(p.why.silent.contains(&NodeId::new("warm")));
    assert!(hub.awarded_to("battery").is_empty());
}

#[test]
fn a_pin_that_breaks_policy_or_exclusion_is_rejected_with_the_reason() {
    let hub = three_nodes();
    let mut sched = Scheduler::new(hub.clone(), BiddingProfile::standard());
    let p = sched.place(&build(1), &ProjectPolicy::default(), Some(NodeId::new("nobuilds")));
    match &p.outcome {
        Outcome::PinRejected(n, r) => {
            assert_eq!(n.0, "nobuilds");
            assert_eq!(r.filter, "work-kind exclusion");
        }
        other => panic!("{other:?}"),
    }
    assert!(p.message().contains("excluded from build"));

    let policy = ProjectPolicy::from_toml("[execution]\nforbid_labels = [\"firmowa\"]\n").unwrap();
    let p = sched.place(&build(2), &policy, Some(NodeId::new("warm")));
    assert!(matches!(&p.outcome, Outcome::PinRejected(_, r) if r.filter == "project policy"));
    assert!(hub.awarded_to("nobuilds").is_empty());
}

#[test]
fn a_task_whose_node_disappeared_is_announced_again() {
    let hub = three_nodes();
    let mut sched = Scheduler::new(hub.clone(), BiddingProfile::standard());
    let p = sched.place(&build(1), &ProjectPolicy::default(), None);
    assert_eq!(p.outcome, Outcome::Awarded(NodeId::new("warm")));
    assert_eq!(sched.node_of(p.task), Some(&NodeId::new("warm")));

    hub.leave("warm");
    let again = sched.reap();
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].outcome, Outcome::Awarded(NodeId::new("battery")));
    assert_eq!(hub.awarded_to("battery").len(), 1);
    assert_eq!(sched.node_of(p.task), Some(&NodeId::new("battery")));
    // Nothing more to announce.
    assert!(sched.reap().is_empty());

    // A finished task is not announced again.
    sched.finished(p.task);
    hub.leave("battery");
    assert!(sched.reap().is_empty());
}

#[test]
fn an_explicit_node_loss_ignores_the_stale_node_and_gives_up_after_the_limit() {
    let hub = three_nodes();
    let mut sched = Scheduler::new(hub.clone(), BiddingProfile::standard());
    sched.max_attempts = 2;
    let p = sched.place(&build(1), &ProjectPolicy::default(), None);
    assert_eq!(p.outcome, Outcome::Awarded(NodeId::new("warm")));

    // The gossip still lists "warm" and it would answer, but the transport reported it lost.
    let again = sched.node_lost(&NodeId::new("warm"));
    assert_eq!(again[0].outcome, Outcome::Awarded(NodeId::new("battery")));
    assert!(!again[0].why.offers.iter().any(|r| r.offer.node.0 == "warm"));

    let last = sched.node_lost(&NodeId::new("battery"));
    assert_eq!(last[0].outcome, Outcome::GaveUp { attempts: 2 });
    assert!(last[0].message().contains("gave up"));
}

#[test]
fn an_award_to_a_node_that_just_vanished_falls_to_the_next_offer() {
    // A transport whose first awardee has gone away between offer and award.
    struct Flaky {
        inner: InProcessHub,
    }
    impl Transport for Flaky {
        fn members(&self) -> Vec<NodeState> {
            self.inner.members()
        }
        fn announce(&self, a: &taco_node::bid::Announcement) -> Vec<(NodeId, taco_node::bid::Bid)> {
            let r = self.inner.announce(a);
            self.inner.set_online("warm", false);
            r
        }
        fn award(&self, n: &NodeId, t: &Task) -> Result<(), taco_node::transport::TransportError> {
            self.inner.award(n, t)
        }
    }
    let hub = three_nodes();
    let mut sched = Scheduler::new(Flaky { inner: hub.clone() }, BiddingProfile::standard());
    let p = sched.place(&build(1), &ProjectPolicy::default(), None);
    assert_eq!(p.outcome, Outcome::Awarded(NodeId::new("battery")));
    assert!(p.why.silent.contains(&NodeId::new("warm")));
    assert_eq!(p.why.winner, Some(NodeId::new("battery")));
}

#[test]
fn a_finished_build_makes_the_node_warm_for_the_next_one() {
    let hub = InProcessHub::new();
    hub.join(node("a", FormFactor::Desktop, PowerState::Mains, 8, ""));
    hub.join(node("b", FormFactor::Desktop, PowerState::Mains, 8, ""));
    let mut sched = Scheduler::new(hub.clone(), BiddingProfile::standard());
    let p = sched.place(&build(1), &ProjectPolicy::default(), None);
    let Outcome::Awarded(first) = p.outcome else { panic!() };
    hub.with_agent(&first.0, |n| n.finish(&build(1), true));
    sched.finished(p.task);

    let p = sched.place(&build(2), &ProjectPolicy::default(), None);
    assert_eq!(p.outcome, Outcome::Awarded(first), "the warm node wins again");
    assert!(p.why.offers[0].offer.factors.warm_cache);
}

#[test]
fn execute_runs_the_task_and_reports_where_it_ran() {
    let dir = std::env::temp_dir().join(format!("taco-node-exec-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let task = Task::new(9, "taco", "snap-1", WorkKind::Test, Command::new("cargo", &["--version"]));
    let mut output = Vec::new();
    let (done, result) = taco_node::bid::execute(&NodeId::new("desk"), &task, &dir, |e| {
        if let taco_exec::run::TaskEvent::Output(c) = e {
            output.extend(c);
        }
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(result.exit.success());
    assert!(String::from_utf8_lossy(&output).contains("cargo "));
    assert_eq!(done.exit_code, 0);
    assert!(done.to_string().starts_with("test: desk, "), "{done}");
}

#[test]
fn a_paused_node_declines_with_the_owner_as_the_reason_and_resumes() {
    let hub = three_nodes();
    hub.with_agent("warm", |a| a.paused = true).unwrap();
    let mut sched = Scheduler::new(hub.clone(), BiddingProfile::standard());
    let placement = sched.place(&build(1), &ProjectPolicy::default(), None);
    assert_ne!(placement.outcome, Outcome::Awarded(NodeId::new("warm")));
    let declined = placement.why.filtered.iter().find(|(n, _)| n == &NodeId::new("warm")).expect("warm dropped out");
    assert_eq!(declined.1.filter, "owner");
    assert!(declined.1.reason.contains("paused"), "{}", declined.1.reason);

    hub.with_agent("warm", |a| a.paused = false).unwrap();
    let again = sched.place(&build(2), &ProjectPolicy::default(), None);
    assert_eq!(again.outcome, Outcome::Awarded(NodeId::new("warm")));
}
