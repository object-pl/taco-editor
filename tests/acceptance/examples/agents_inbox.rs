//! The approval inbox of the agents panel with more requests than it shows, on a real device:
//! drives a running Taco (the tablet or the Windows VM, through the automation endpoint) whose
//! group has five or more requests waiting. The inbox shows three rows; Tab from the start row
//! has to bring the clipped buttons into view. Screenshots go to a folder.
//!
//!     TACO_REMOTE_ADDR=127.0.0.1:7878 TACO_REMOTE_TOKEN=... TACO_PLATFORM=windows TACO_SHOTS=out \
//!       cargo run -p taco-acceptance --example agents_inbox

use std::path::PathBuf;
use std::time::{Duration, Instant};

use taco_acceptance::driver::Driver;
use taco_acceptance::remote::RemoteDriver;
use taco_automation::{ActionKind, Target, TreeSnapshot};

const MIN_REQUESTS: usize = 5;

/// The bounds of the rows of the inbox.
fn rows(t: &TreeSnapshot) -> Vec<Option<[f64; 4]>> {
    t.by_role("group")
        .into_iter()
        .filter(|n| n.label.as_deref().is_some_and(|l| l.starts_with("Approval request:")))
        .map(|n| n.bounds)
        .collect()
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
    let platform = if std::env::var("TACO_PLATFORM").is_ok_and(|p| p == "android") { "android" } else { "windows" };
    let dir = PathBuf::from(std::env::var("TACO_SHOTS").unwrap_or_else(|_| "device-shots".into()));
    std::fs::create_dir_all(&dir).expect("the shots folder");
    let mut d = RemoteDriver::connect(&addr, &token, platform, false).expect("connect");

    // A click puts the focus in the window, where the keys of the application are bound.
    wait_for(&mut d, "the application bar", 60, |t| t.find("toolbar", "Application bar").is_some());
    d.act(&Target::find("toolbar", "Application bar"), ActionKind::Click).expect("click the application bar");
    d.key("ctrl-shift-a").expect("open the agents panel");
    let t = wait_for(&mut d, "all the requests as rows", 120, |t| rows(t).len() >= MIN_REQUESTS);
    let first = rows(&t);
    println!(
        "{} requests, the status line says: {}",
        first.len(),
        t.find("status", "Status").and_then(|n| n.value.clone()).unwrap_or_default()
    );
    let start = t.find("button", "Start agent").and_then(|n| n.bounds).expect("the start button");
    let tops: Vec<f64> = first.iter().filter_map(|b| b.map(|b| b[1])).collect();
    let pitch = tops[1] - tops[0];
    let (top, bottom) = (start[3], start[3] + 3.0 * pitch + 8.0 * t.scale);
    println!("the inbox shows y {top:.0} to {bottom:.0}; the rows start at {tops:?}");
    shot(&mut d, &dir, "inbox-1-five-requests");

    // Tab from the start row: three buttons per row (Show diff, Allow once, Reject), so the
    // thirteenth stop is the first button of the fifth row, which the inbox clips at first.
    d.act(&Target::find("button", "Start agent"), ActionKind::Focus).expect("focus the start button");
    let mut reached = None;
    for step in 1..=3 * MIN_REQUESTS + 1 {
        d.key("tab").expect("Tab");
        d.wait(Duration::from_millis(250));
        let t = d.tree().expect("the tree");
        let Some(f) = t.nodes.iter().find(|n| n.focused) else { continue };
        let Some(b) = f.bounds else { continue };
        let label = f.label.clone().unwrap_or_default();
        println!("tab {step}: {} {label:?} at y {:.0} to {:.0}", f.role, b[1], b[3]);
        if matches!(label.as_str(), "Show diff" | "Allow once" | "Reject") {
            assert!(
                b[1] >= top - 1.0 && b[3] <= bottom + 1.0,
                "the focused {label} is outside the inbox: y {:.0} to {:.0}, the inbox shows {top:.0} to {bottom:.0}",
                b[1],
                b[3]
            );
        }
        if step == 3 * (MIN_REQUESTS - 1) + 1 {
            reached = Some(label);
        }
    }
    println!("the fifth row was reached with: {reached:?}");
    shot(&mut d, &dir, "inbox-2-tab-reached-the-fifth");
}
