//! Alpha criterion 3 on a real device: drives a running Taco (the tablet, through the automation
//! endpoint) to run `cargo test` of the project it has open on a node of its group, to stop a
//! long test with Ctrl+C, and to list the failed test with its source line. Screenshots and the
//! texts of the panels go to a folder.
//!
//!     TACO_REMOTE_ADDR=127.0.0.1:7878 TACO_REMOTE_TOKEN=... TACO_SHOTS=out \
//!       cargo run -p taco-acceptance --example device_tasks
//!
//! The project on the device must be a crate with a failing test `fails_on_purpose` and a test
//! that waits (`waits_for_ctrl_c`), a git checkout whose remote is the session remote.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use taco_acceptance::driver::Driver;
use taco_acceptance::remote::RemoteDriver;
use taco_automation::{ActionKind, Target, TreeSnapshot};

fn value(t: &TreeSnapshot, role: &str, label: &str) -> String {
    t.find(role, label).and_then(|n| n.value.clone()).unwrap_or_default()
}

fn wait_for(d: &mut RemoteDriver, what: &str, secs: u64, check: impl Fn(&TreeSnapshot) -> bool) -> TreeSnapshot {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        let t = d.tree().expect("the tree");
        if check(&t) {
            return t;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}\n{}", t.dump());
        d.wait(Duration::from_millis(300));
    }
}

fn shot(d: &mut RemoteDriver, dir: &std::path::Path, name: &str) {
    let png = d.screenshot().expect("a screenshot");
    std::fs::write(dir.join(format!("{name}.png")), png).expect("write the screenshot");
    println!("screenshot {name}");
}

fn main() {
    let addr = std::env::var("TACO_REMOTE_ADDR").expect("TACO_REMOTE_ADDR");
    let token = std::env::var("TACO_REMOTE_TOKEN").expect("TACO_REMOTE_TOKEN");
    let dir = PathBuf::from(std::env::var("TACO_SHOTS").unwrap_or_else(|_| "device-shots".into()));
    std::fs::create_dir_all(&dir).expect("the shots folder");
    let mut d = RemoteDriver::connect(&addr, &token, "android", false).expect("connect");
    let click = |d: &mut RemoteDriver, role: &str, label: &str| {
        d.act(&Target::find(role, label), ActionKind::Click).unwrap_or_else(|e| panic!("click {label}: {e}"));
    };

    // 1. cargo test, streaming.
    // A click puts the focus in the window, where the keys of the application are bound.
    wait_for(&mut d, "the project files", 60, |t| t.find("tree item", "Cargo.toml").is_some());
    click(&mut d, "tree item", "Cargo.toml");
    d.key("ctrl-shift-b").expect("open the tasks");
    wait_for(&mut d, "the task buttons", 20, |t| t.find("button", "cargo test").is_some());
    click(&mut d, "button", "cargo test");
    let t = wait_for(&mut d, "output while running", 120, |t| {
        value(t, "terminal", "Task output").contains("Compiling")
            && value(t, "status", "Task status").contains("running")
    });
    println!("running: {}", value(&t, "status", "Task status"));
    shot(&mut d, &dir, "1-streaming");
    let t = wait_for(&mut d, "the run to end", 300, |t| value(t, "status", "Task status").contains("exit code"));
    println!("ended: {}", value(&t, "status", "Task status"));
    std::fs::write(dir.join("why-here.txt"), value(&t, "group", "Why here")).expect("write");
    std::fs::write(dir.join("output.txt"), value(&t, "terminal", "Task output")).expect("write");
    shot(&mut d, &dir, "2-ended-why-here");

    // 2. the failed test, listed with its line.
    d.key("ctrl-alt-t").expect("open the tests");
    // The tablet's work area is 1200 px high: with the tasks next to it the list has room for two rows, so
    // the panel is maximized, as a person would do.
    click(&mut d, "button", "Test explorer panel menu");
    click(&mut d, "menu item", "Maximize panel");
    let t = wait_for(&mut d, "the failed test in the list", 30, |t| {
        t.by_role("tree item").iter().any(|n| n.label.as_deref().is_some_and(|l| l.contains("FAILED")))
    });
    let label = t
        .by_role("tree item")
        .iter()
        .find_map(|n| n.label.clone().filter(|l| l.contains("fails_on_purpose")))
        .expect("the failing test");
    println!("listed: {label}");
    click(&mut d, "tree item", &label);
    let t =
        wait_for(&mut d, "the details of the failure", 20, |t| value(t, "group", "Test details").contains("failed at"));
    println!("details: {}", value(&t, "group", "Test details").lines().take(2).collect::<Vec<_>>().join(" | "));
    shot(&mut d, &dir, "3-failed-test-source-line");
    click(&mut d, "button", "Test explorer panel menu");
    click(&mut d, "menu item", "Restore panel");

    // 3. Ctrl+C on the long test. The key toggles the panel, which is open already when a task has run.
    if d.tree().expect("the tree").find("button", "cargo test").is_none() {
        d.key("ctrl-shift-b").expect("open the tasks");
    }
    wait_for(&mut d, "the task buttons", 20, |t| t.find("button", "cargo test").is_some());
    click(&mut d, "button", "cargo test");
    wait_for(&mut d, "the long test to run", 300, |t| {
        value(t, "status", "Task status").contains("running") && value(t, "terminal", "Task output").contains("Running")
    });
    d.act(&Target::find("terminal", "Task output"), ActionKind::Focus).expect("focus the output");
    let began = Instant::now();
    d.key("ctrl-c").expect("Ctrl+C");
    let t = wait_for(&mut d, "the run to stop", 60, |t| value(t, "status", "Task status").contains("interrupted"));
    println!("stopped after {:?}: {}", began.elapsed(), value(&t, "status", "Task status"));
    shot(&mut d, &dir, "4-ctrl-c");
}
