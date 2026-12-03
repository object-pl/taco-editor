//! Scenarios about tasks and the test explorer (alpha criterion 3, roadmap phase 4b).
//!
//! Two kinds. The remote ones use the two devices of `multi.rs` and add a node to each, in this
//! process, over real endpoints on loopback: the desktop's node runs tasks, the tablet's node
//! runs none (it excludes every kind of work) and is the way the tablet's application announces a
//! task to the group. The tablet's application has no other way to run a program. The local ones
//! open a small crate with tests and a feature file in one application, which runs tasks
//! itself.
//!
//! | Step | Meaning |
//! |------|---------|
//! | `Given a node with a Rust toolchain runs on the desktop and the tablet runs nothing itself` | two nodes, peers, the tablet's launcher |
//! | `Given the project is a crate with a passing test and a failing test` | `src/lib.rs` and `Cargo.toml` on the tablet, uncommitted |
//! | `... and a test that waits for Ctrl+C` | the same with a test that sleeps for a minute |
//! | `When the tablet runs the task "cargo test"` | the Tasks panel, the button |
//! | `Given a test run is in progress on a node` | the same, and the failing test has been reported |
//! | `When the user presses Ctrl+C in the terminal of the task` | focus the output, press the keys |
//! | `Then within N seconds the (role) "(label)" has a value containing "text"` | a wait of its own |
//! | `Given a project with Rust tests and a feature file is open` | the local project, tests and a stand-in runner |
//! | `Then the project file "runs.log" lists "name" N times` | how often a test ran |

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use cucumber::step::Context;
use futures::future::LocalBoxFuture;
use taco_automation::{ActionKind, Target};
use taco_net::RelayChoice;
use taco_node::caps::FormFactor;
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::log::Logger;
use taco_node_runner::node::Node;
use taco_node_runner::runner::RunConfig;
use taco_policy::MachineSettings;

use crate::headless::HeadlessDriver;
use crate::multi::{multi, switch, wait_held};
use crate::ports::free_port;
use crate::project::Project;
use crate::world::TacoWorld;

/// The nodes of a scenario. The tablet's goes first: it is the announcer.
pub struct Nodes {
    _tablet: Node,
    _desktop: Node,
}

/// A library with three tests: the line of the failing assertion is 33.
const CRATE_LIB: &str = "pub fn add(a: u32, b: u32) -> u32 {
    a + b
}

/// Appends the name to runs.log in the project folder: the scenarios count how often a test ran.
#[cfg(test)]
fn mark(name: &str) {
    use std::io::Write;
    let path = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"runs.log\");
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    f.write_all(format!(\"{name}\\n\").as_bytes()).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds() {
        mark(\"adds\");
        assert_eq!(add(2, 2), 4);
    }

    #[test]
    fn adds_again() {
        mark(\"adds_again\");
        assert_eq!(add(1, 2), 3);
    }

    #[test]
    fn fails_on_purpose() {
        mark(\"fails_on_purpose\");
        assert_eq!(add(2, 2), 5, \"two and two\");
    }
";

/// A passing test that takes long enough for the run to be seen while it runs.
const A_FEW_SECONDS: &str = "
    #[test]
    fn takes_a_few_seconds() {
        std::thread::sleep(std::time::Duration::from_secs(4));
    }
";

const SLOW_TEST: &str = "
    #[test]
    fn waits_for_ctrl_c() {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
";

const CARGO_TOML: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

/// Stands in for a cucumber runner: it prints what the basic writer prints for the scenarios
/// its `--name` filter selects, and exits with 1 when one failed.
const FAKE_RUNNER: &str = "fn main() {
    let args: Vec<String> = std::env::args().collect();
    let name = args.windows(2).find(|w| w[0] == \"--name\").map(|w| w[1].clone());
    let wanted = |scenario: &str| match &name {
        None => true,
        Some(re) => re
            .trim_start_matches(\"^(\")
            .trim_end_matches(\")$\")
            .split('|')
            .any(|alt| alt.replace('\\\\', \"\") == scenario),
    };
    println!(\"Feature: Demo palette\");
    let mut failed = false;
    if wanted(\"Open the palette\") {
        println!(\"  Scenario: Open the palette\");
        println!(\"   \\u{2714}> Given the demo is open\");
        println!(\"   \\u{2714}  When I press the shortcut\");
    }
    if wanted(\"Show the broken thing\") {
        failed = true;
        println!(\"  Scenario: Show the broken thing\");
        println!(\"   \\u{2714}> Given the demo is open\");
        println!(\"   \\u{2718}  Then the broken thing is shown\");
        println!(\"      Step failed: the broken thing is not there\");
    }
    println!(\"[Summary]\");
    std::process::exit(if failed { 1 } else { 0 });
}
";

const STEP_FILE: &str = "// The step definitions of the stand-in runner, as the real ones are written.
pub const STEPS: &[&str] = &[
    r#\"^the demo is open$\"#,
    r#\"^I press the shortcut$\"#,
    r#\"^the broken thing is shown$\"#,
];

#[test]
fn demo_steps_are_listed() {
    assert_eq!(STEPS.len(), 3);
}
";

const FEATURE: &str = "Feature: Demo palette

  Scenario: Open the palette
    Given the demo is open
    When I press the shortcut

  Scenario: Show the broken thing
    Given the demo is open
    Then the broken thing is shown
";

const TASKS_TOML: &str = "[tests]\ngherkin = \"cargo run -q --bin features --\"\n";

/// The tasks file of the project. `TACO_EXPLORER_RUNNER=nextest` runs its Rust tests with
/// cargo-nextest, which must be installed on the machine (the pull request checks do not have it).
fn tasks_toml() -> String {
    match std::env::var("TACO_EXPLORER_RUNNER").as_deref() {
        Ok("nextest") => format!("{TASKS_TOML}runner = \"nextest\"\n"),
        _ => TASKS_TOML.to_owned(),
    }
}

fn node_config(dir: &Path, name: &str, port: u16, machine: &str) -> RunConfig {
    let mut c = RunConfig::new(GroupDir::new(dir), name);
    c.bind = Some(format!("127.0.0.1:{port}").parse().expect("an address"));
    c.relay = RelayChoice::None;
    c.form_factor = if name == "tablet" { FormFactor::Tablet } else { FormFactor::Desktop };
    c.machine = MachineSettings::from_toml(machine).expect("machine settings");
    c.gossip_interval = Duration::from_millis(200);
    c.peers_poll = Duration::from_millis(500);
    c.cancel_grace = Duration::from_secs(2);
    c.log = Logger::silent();
    c.output = Arc::new(|_| {});
    c
}

/// The desktop's node runs tasks; the tablet's runs none and gives the tablet's application its
/// launcher.
fn start_nodes(w: &mut TacoWorld) {
    let m = multi(w);
    let desktop_identity = m.device("desktop").identity().path().to_owned();
    let tablet_identity = m.device("tablet").identity().path().to_owned();
    let (desktop_id, tablet_id) = (
        GroupDir::new(&desktop_identity).device_id().expect("the desktop's key"),
        GroupDir::new(&tablet_identity).device_id().expect("the tablet's key"),
    );
    let (dp, tp) = (free_port(), free_port());
    std::fs::write(desktop_identity.join("peers.txt"), format!("{tablet_id} addr=127.0.0.1:{tp}\n")).expect("peers");
    std::fs::write(tablet_identity.join("peers.txt"), format!("{desktop_id} addr=127.0.0.1:{dp}\n")).expect("peers");
    let desktop = Node::start(node_config(&desktop_identity, "desktop", dp, "")).expect("the desktop's node starts");
    let tablet = Node::start(node_config(
        &tablet_identity,
        "tablet",
        tp,
        "[[exclude]]\nkind = \"build\"\n[[exclude]]\nkind = \"test\"\n[[exclude]]\nkind = \"format\"\n",
    ))
    .expect("the tablet's node starts");
    let launcher = tablet.launcher();
    multi(w).device("tablet").launcher = Some(launcher);
    w.nodes = Some(Nodes { _tablet: tablet, _desktop: desktop });
}

fn write_crate(w: &mut TacoWorld, slow: bool) {
    let dir = multi(w).device_dir("tablet");
    let extra = if slow { SLOW_TEST } else { A_FEW_SECONDS };
    let lib = format!(
        "{CRATE_LIB}{extra}}}
"
    );
    std::fs::write(dir.join("Cargo.toml"), CARGO_TOML).expect("Cargo.toml");
    std::fs::write(dir.join("src/lib.rs"), lib).expect("src/lib.rs");
}

/// Waits with a time of its own for what a build and a node need.
fn with_wait<T>(w: &mut TacoWorld, secs: u64, f: impl FnOnce(&mut TacoWorld) -> T) -> T {
    let keep = w.settings.wait;
    w.settings.wait = Duration::from_secs(secs);
    let out = f(w);
    w.settings.wait = keep;
    out
}

fn run_on_tablet(w: &mut TacoWorld, task: &str) {
    switch(w, "tablet");
    wait_held(w);
    w.driver().key("ctrl-shift-b").expect("show the tasks");
    w.eventually(&format!("the button {task:?}"), |t| t.find("button", task).map(|_| ()));
    w.driver().act(&Target::find("button", task), ActionKind::Click).expect("run the task");
}

macro_rules! step {
    ($name:ident, |$w:ident, $a:ident| $body:block) => {
        fn $name<'a>($w: &'a mut TacoWorld, ctx: Context) -> LocalBoxFuture<'a, ()> {
            Box::pin(async move {
                let $a: Vec<String> =
                    ctx.matches.iter().skip(1).map(|(_, m)| m.replace("\\n", "\n").replace("\\\"", "\"")).collect();
                let _ = &$a;
                $body
            })
        }
    };
}

step!(nodes_run, |w, a| {
    start_nodes(w);
});

step!(crate_fast, |w, a| {
    write_crate(w, false);
});

step!(crate_slow, |w, a| {
    write_crate(w, true);
});

step!(tablet_runs, |w, a| {
    run_on_tablet(w, &a[0]);
});

step!(run_in_progress, |w, a| {
    run_on_tablet(w, "cargo test");
    // The failing test is the first to end; the slow one keeps the run going.
    with_wait(w, 120, |w| {
        w.eventually("the failing test to be reported", |t| {
            // The count is the counter in the header of the Test explorer panel, which the Tasks run opens.
            t.by_role("label").iter().find(|n| n.label.as_deref().is_some_and(|l| l.contains("1 failed"))).map(|_| ())
        });
    });
    w.eventually("the task to be running still", |t| {
        t.find("status", "Task status")
            .filter(|n| n.value.as_deref().is_some_and(|v| v.contains("running")))
            .map(|_| ())
    });
});

step!(press_ctrl_c, |w, a| {
    w.driver().act(&Target::find("terminal", "Task output"), ActionKind::Focus).expect("focus the output");
    w.driver().key("ctrl-c").expect("press Ctrl+C");
});

step!(within_value, |w, a| {
    let secs: u64 = a[0].parse().expect("seconds");
    with_wait(w, secs, |w| {
        w.eventually(&format!("the {} {:?} to have a value containing {:?}", a[1], a[2], a[3]), |t| {
            t.find(&a[1], &a[2]).filter(|n| n.value.as_deref().is_some_and(|v| v.contains(&a[3]))).map(|_| ())
        });
    });
});

step!(within_shown, |w, a| {
    let secs: u64 = a[0].parse().expect("seconds");
    with_wait(w, secs, |w| {
        w.eventually(&format!("a {} containing {:?}", a[1], a[2]), |t| {
            t.by_role(&a[1]).iter().find(|n| n.label.as_deref().is_some_and(|l| l.contains(&a[2]))).map(|_| ())
        });
    });
});

step!(explorer_project, |w, a| {
    w.driver = None;
    let project = Project::demo_in_temp();
    project.write("Cargo.toml", CARGO_TOML);
    project.write("src/lib.rs", &format!("{CRATE_LIB}}}\n"));
    project.write("src/bin/features.rs", FAKE_RUNNER);
    project.write("tests/steps.rs", STEP_FILE);
    project.write("tests/features/palette.feature", FEATURE);
    project.write(".taco/tasks.toml", &tasks_toml());
    let d = HeadlessDriver::start(project.dir());
    w.project = Some(project);
    w.driver = Some(Box::new(d));
    w.eventually("the file tree to list README.md", |t| t.find("tree item", "README.md").map(|_| ()));
});

step!(open_test, |w, a| {
    // A click that lands while the panel is still being laid out selects nothing: click again.
    let want = a[0].clone();
    for _ in 0..6 {
        let id = w.eventually(&format!("a tree item containing {want:?}"), |t| {
            t.by_role("tree item")
                .iter()
                .find(|n| n.label.as_deref().is_some_and(|l| l.contains(&want)))
                .map(|n| n.id.clone())
        });
        w.driver().act(&Target::id(id), ActionKind::Click).expect("click the test");
        let keep = w.settings.wait;
        w.settings.wait = Duration::from_secs(2);
        let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            w.eventually("the details of the test", |t| t.find("group", "Test details").map(|_| ()));
        }));
        w.settings.wait = keep;
        if opened.is_ok() {
            return;
        }
    }
    panic!("the test {want:?} could not be selected");
});

step!(file_lists, |w, a| {
    let (path, name, want): (String, String, usize) = (a[0].clone(), a[1].clone(), a[2].parse().expect("a number"));
    // A run of cargo is part of what is waited for.
    let deadline = std::time::Instant::now() + w.settings.wait.max(Duration::from_secs(120));
    loop {
        let text = w.project.as_ref().expect("a project folder").read(&path).unwrap_or_default();
        let got = text.lines().filter(|l| l.trim() == name).count();
        if got == want {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "{path:?} lists {name:?} {got} times, expected {want}: {text:?}");
        w.driver().wait(Duration::from_millis(100));
    }
});

/// The step definitions of the tasks and test explorer scenarios, added to the collection.
pub fn add(c: cucumber::step::Collection<TacoWorld>) -> cucumber::step::Collection<TacoWorld> {
    use regex::Regex;
    type Run = for<'a> fn(&'a mut TacoWorld, Context) -> LocalBoxFuture<'a, ()>;
    let re = |p: &str| Regex::new(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let q = r#"((?:[^"\\]|\\.)*)"#;
    let steps: Vec<(String, Run)> = vec![
        (r"^a node with a Rust toolchain runs on the desktop and the tablet runs nothing itself$".into(), nodes_run),
        (r"^the project is a crate with a passing test and a failing test$".into(), crate_fast),
        (
            r"^the project is a crate with a passing test, a failing test and a test that waits for Ctrl\+C$".into(),
            crate_slow,
        ),
        (format!(r#"^the tablet runs the task "{q}"$"#), tablet_runs),
        (r"^a test run is in progress on a node$".into(), run_in_progress),
        (r"^the user presses Ctrl\+C in the terminal of the task$".into(), press_ctrl_c),
        (format!(r#"^within (\d+) seconds the (.+?) "{q}" has a value containing "{q}"$"#), within_value),
        (format!(r#"^within (\d+) seconds a (.+?) containing "{q}" is shown$"#), within_shown),
        (r"^a project with Rust tests and a feature file is open$".into(), explorer_project),
        (format!(r#"^I open the test containing "{q}"$"#), open_test),
        (format!(r#"^the project file "{q}" lists "{q}" (\d+) times?$"#), file_lists),
    ];
    let mut c = c;
    for (pattern, run) in steps {
        c = c.given(None, re(&pattern), run).when(None, re(&pattern), run).then(None, re(&pattern), run);
    }
    c
}
