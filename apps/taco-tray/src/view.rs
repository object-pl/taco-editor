//! What the tray says about the node: the tooltip and the information lines at the top of the
//! menu, as plain text computed from a [`NodeStatus`]. No window system here, so it is tested
//! on every platform.

use taco_node_runner::node::NodeStatus;

/// The Windows tooltip holds 127 characters and the terminating zero.
const TOOLTIP_MAX: usize = 120;

/// The longest information line; a Windows menu grows with its widest item.
const LINE_MAX: usize = 90;

/// Most tasks listed in the menu; the rest are counted.
const TASKS_SHOWN: usize = 5;

pub struct MenuModel {
    pub tooltip: String,
    /// Disabled lines above the commands, top first.
    pub info: Vec<String>,
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max.saturating_sub(3)).collect();
    format!("{}...", cut.trim_end())
}

pub fn describe(s: &NodeStatus) -> MenuModel {
    let online = s.peers_online.len();
    let mut info = Vec::new();
    info.push(shorten(
        &format!("Taco node {}{}", s.name, if s.paused { ", paused: takes no new tasks" } else { "" }),
        LINE_MAX,
    ));
    info.push(if s.peers_known == 0 {
        format!("Group {}: no peers known yet", s.group)
    } else {
        format!("Group {}: {} online of {} known", s.group, online, s.peers_known)
    });
    if online > 0 {
        let names: Vec<String> = s
            .peers_online
            .iter()
            .map(|p| if p.running > 0 { format!("{} ({} running)", p.name, p.running) } else { p.name.clone() })
            .collect();
        info.push(format!("Online: {}", shorten(&names.join(", "), 70)));
    }
    if s.running.is_empty() {
        info.push("No tasks running here".to_owned());
    }
    for t in s.running.iter().take(TASKS_SHOWN) {
        info.push(shorten(&format!("{} of {}: {} ({} s)", t.kind, t.project, t.command.trim(), t.seconds), 80));
        info.push(shorten(&format!("    why here: {}", t.why_here), 90));
    }
    if s.running.len() > TASKS_SHOWN {
        info.push(format!("and {} more", s.running.len() - TASKS_SHOWN));
    }
    if !s.warm_projects.is_empty() {
        info.push(shorten(&format!("Warm projects: {}", s.warm_projects.join(", ")), 80));
    }
    for l in &s.language_servers {
        info.push(shorten(
            &format!("{} for {}{}", l.program, l.project, if l.attached { "" } else { ", no client now" }),
            80,
        ));
    }

    let tooltip = shorten(
        &format!(
            "Taco node {}: {} online, {} running{}",
            s.name,
            plural(online, "peer", "peers"),
            plural(s.running.len(), "task", "tasks"),
            if s.paused { ", paused" } else { "" }
        ),
        TOOLTIP_MAX,
    );
    MenuModel { tooltip, info }
}

/// What the tray says while the node is not running: `error` is `None` when this device has no
/// group yet, which is how a fresh install starts, and the start error otherwise.
pub fn not_running(error: Option<&str>) -> MenuModel {
    match error {
        None => MenuModel {
            tooltip: "Taco node: no group on this device yet".to_owned(),
            info: vec![
                "No group on this device yet".to_owned(),
                "Pair a device to create a group, or join one with its code".to_owned(),
            ],
        },
        Some(e) => MenuModel {
            tooltip: shorten(&format!("Taco node did not start: {e}"), TOOLTIP_MAX),
            info: vec!["The node did not start:".to_owned(), shorten(e, LINE_MAX)],
        },
    }
}

#[cfg(test)]
mod tests {
    use taco_node_runner::node::{PeerStatus, TaskStatus};

    use super::*;

    fn status() -> NodeStatus {
        NodeStatus {
            name: "desk".into(),
            device: "abcd1234".into(),
            group: "7f3a9c01".into(),
            paused: false,
            peers_known: 3,
            peers_online: vec![
                PeerStatus { name: "laptop".into(), form_factor: "laptop".into(), running: 0 },
                PeerStatus { name: "tablet".into(), form_factor: "tablet".into(), running: 2 },
            ],
            running: vec![TaskStatus {
                kind: "test".into(),
                project: "demo".into(),
                command: "cargo test".into(),
                why_here: "warm worktree of demo; 8 cores, 12% busy, on mains power".into(),
                seconds: 7,
            }],
            warm_projects: vec!["demo".into()],
            language_servers: Vec::new(),
        }
    }

    #[test]
    fn the_menu_lists_group_peers_tasks_with_why_here_and_warm_projects() {
        let m = describe(&status());
        assert_eq!(m.info[0], "Taco node desk");
        assert_eq!(m.info[1], "Group 7f3a9c01: 2 online of 3 known");
        assert_eq!(m.info[2], "Online: laptop, tablet (2 running)");
        assert_eq!(m.info[3], "test of demo: cargo test (7 s)");
        assert!(m.info[4].contains("why here: warm worktree of demo"), "{}", m.info[4]);
        assert_eq!(m.info[5], "Warm projects: demo");
        assert_eq!(m.tooltip, "Taco node desk: 2 peers online, 1 task running");
    }

    #[test]
    fn a_paused_node_with_no_peers_and_no_tasks_says_so() {
        let mut s = status();
        s.paused = true;
        s.peers_known = 0;
        s.peers_online.clear();
        s.running.clear();
        s.warm_projects.clear();
        let m = describe(&s);
        assert_eq!(m.info[0], "Taco node desk, paused: takes no new tasks");
        assert_eq!(m.info[1], "Group 7f3a9c01: no peers known yet");
        assert_eq!(m.info[2], "No tasks running here");
        assert_eq!(m.tooltip, "Taco node desk: 0 peers online, 0 tasks running, paused");
    }

    #[test]
    fn long_text_is_cut_and_extra_tasks_are_counted() {
        let mut s = status();
        s.name = "n".repeat(300);
        let task = s.running[0].clone();
        s.running = vec![task; 8];
        let m = describe(&s);
        assert!(m.tooltip.chars().count() <= TOOLTIP_MAX, "{}", m.tooltip.len());
        assert!(m.info.iter().all(|l| l.chars().count() <= LINE_MAX), "{:?}", m.info);
        assert!(m.info.contains(&"and 3 more".to_owned()));
    }

    #[test]
    fn a_device_without_a_group_says_so_and_a_failed_start_shows_the_error() {
        let fresh = not_running(None);
        assert_eq!(fresh.info[0], "No group on this device yet");
        assert_eq!(fresh.tooltip, "Taco node: no group on this device yet");
        assert!(fresh.info.iter().all(|l| !l.contains("enroll") && !l.contains("group.state")), "{:?}", fresh.info);
        assert!(fresh.info[1].contains("Pair a device"), "{:?}", fresh.info);
        let failed = not_running(Some(&"x".repeat(300)));
        assert_eq!(failed.info[0], "The node did not start:");
        assert!(failed.info.iter().all(|l| l.chars().count() <= LINE_MAX), "{:?}", failed.info);
        assert!(failed.tooltip.chars().count() <= TOOLTIP_MAX);
    }
}
