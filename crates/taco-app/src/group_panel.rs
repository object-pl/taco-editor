//! The group panel: every device of the group, this one first, with whether it answers, what it
//! takes and refuses, what it is, what it runs and what it keeps warm.
//!
//! The data comes from a [`GroupConnector`] that the host application provides (the editor's own
//! node, or a fake in tests). The connector only reads what the node already knows, so the panel
//! asks it on the UI thread, once a second while it is shown and every few seconds while it is
//! hidden (the rail button and the header carry a count).
//!
//! The panel is a tree: one row for each device, which opens into lines for what it takes, what
//! it refuses, its hardware, its tasks, its warm projects and its language servers. A device
//! that answers has a "wifi" icon and the word "online"; one that does not has a crossed icon and
//! "offline" with the time it was last heard from; a paused node has the pause icon and the word
//! "paused". No state is told by colour.

use std::collections::BTreeSet;
use std::sync::Arc;

use taco_node::group::{DeviceView, GroupConnector, GroupView};
use taco_ui::widgets::{ButtonKind, TreeCallbacks, TreeNode, TreeState, button, tree};
use taco_ui::{Access, Cx, Element, Entity, Id, Role, div, text};

use crate::app::{App, Msg, send};
use crate::icons::Icon;

/// How often the connector is asked while the panel is shown and while it is hidden.
const POLL_SHOWN: f64 = 1.0;
const POLL_HIDDEN: f64 = 5.0;

#[derive(Default)]
pub(crate) struct GroupPanel {
    connector: Option<Arc<dyn GroupConnector>>,
    pub(crate) view: Option<GroupView>,
    pub(crate) next_poll: f64,
    tree: Option<Entity<TreeState>>,
    /// Devices whose rows were opened once; a device the person closed stays closed.
    opened: BTreeSet<String>,
    /// A line the host adds above the panel: why there is no node, or what was moved at the start.
    pub(crate) note: Option<String>,
}

/// The id of a device's row; its name alone is not unique in a group.
fn key(d: &DeviceView) -> String {
    format!("{}-{}", d.name, d.id)
}

/// "5 s ago", "3 min ago", "2 h ago", "4 d ago".
pub(crate) fn ago(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} s ago"),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86399 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86400),
    }
}

fn memory(mb: u64) -> String {
    if mb >= 1024 { format!("{} GB", (mb + 512) / 1024) } else { format!("{mb} MB") }
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The icon of a device's row: its state, never only its colour.
fn state_icon(d: &DeviceView) -> Icon {
    if !d.online {
        Icon::Offline
    } else if d.paused {
        Icon::Paused
    } else {
        Icon::Online
    }
}

/// The text of a device's row; this is also what a screen reader says for it.
pub(crate) fn device_label(d: &DeviceView) -> String {
    let mut parts = vec![if d.this { format!("{} (this device)", d.name) } else { d.name.clone() }];
    // The short id tells two devices with one name apart.
    if !d.id.is_empty() {
        parts.push(format!("id {}", d.id));
    }
    if let Some(f) = &d.form_factor {
        parts.push(f.clone());
    }
    if d.online {
        parts.push(match (d.idle, d.last_seen_secs) {
            (true, Some(s)) => format!("idle, last seen {}", ago(s)),
            (true, None) => "idle".to_owned(),
            (false, _) => "online".to_owned(),
        });
        if d.asleep {
            parts.push("asleep".to_owned());
        }
        if d.paused {
            parts.push("paused".to_owned());
        }
        if d.running_count > 0 {
            parts.push(format!("{} running", d.running_count));
        }
    } else {
        parts.push(match d.last_seen_secs {
            Some(s) => format!("offline, last seen {}", ago(s)),
            None => "offline, not seen yet".to_owned(),
        });
    }
    parts.join(", ")
}

/// What the device takes: the kinds it does not exclude, with the projects it excludes them for.
fn takes_line(d: &DeviceView) -> Option<String> {
    if d.accepts.is_empty() {
        return None;
    }
    let takes: Vec<String> =
        d.accepts
            .iter()
            .filter(|a| a.accepted)
            .map(|a| {
                if a.except.is_empty() {
                    a.kind.clone()
                } else {
                    format!("{} (not for {})", a.kind, a.except.join(", "))
                }
            })
            .collect();
    Some(if takes.is_empty() { "Takes no work".to_owned() } else { format!("Takes: {}", takes.join(", ")) })
}

fn refuses_line(d: &DeviceView) -> Option<String> {
    let refuses = d.refuses();
    (!refuses.is_empty()).then(|| format!("Refuses: {}", refuses.join(", ")))
}

fn hardware_line(d: &DeviceView) -> Option<String> {
    let mut parts = Vec::new();
    match (&d.os, &d.arch) {
        (Some(os), Some(arch)) => parts.push(format!("{os} {arch}")),
        (Some(x), None) | (None, Some(x)) => parts.push(x.clone()),
        (None, None) => {}
    }
    if let Some(c) = d.cores {
        parts.push(count(c as usize, "core", "cores"));
    }
    if let Some(m) = d.memory_mb {
        parts.push(memory(m));
    }
    if let Some(p) = &d.power {
        parts.push(format!("{p} power"));
    }
    (!parts.is_empty()).then(|| format!("Hardware: {}", parts.join(", ")))
}

/// The lines under a device's row.
pub(crate) fn detail_lines(d: &DeviceView) -> Vec<String> {
    let mut out = Vec::new();
    if d.accepts.is_empty() && d.cores.is_none() {
        out.push("Nothing known yet: the device has not answered since the node started".to_owned());
        return out;
    }
    if d.paused {
        out.push("Paused: declines every task, finishes the ones it runs".to_owned());
    }
    out.extend(takes_line(d));
    out.extend(refuses_line(d));
    out.extend(hardware_line(d));
    if d.online {
        if d.running.is_empty() {
            out.push(match d.running_count {
                0 => "Runs no tasks".to_owned(),
                n => format!("Runs {}", count(n as usize, "task", "tasks")),
            });
        }
        for t in &d.running {
            out.push(format!("Runs {} of {}: {} ({} s)", t.kind, t.project, t.command, t.seconds));
        }
    }
    if !d.warm_projects.is_empty() {
        out.push(format!("Warm projects: {}", d.warm_projects.join(", ")));
    }
    for l in &d.language_servers {
        out.push(format!("Language server: {l}"));
    }
    out
}

fn nodes_of(view: &GroupView) -> Vec<TreeNode> {
    view.devices
        .iter()
        .map(|d| {
            let k = key(d);
            let children: Vec<TreeNode> = detail_lines(d)
                .into_iter()
                .enumerate()
                .map(|(i, line)| TreeNode::file(&format!("{k}/{i}"), &line))
                .collect();
            TreeNode::folder(&k, &device_label(d), children).with_icon(state_icon(d))
        })
        .collect()
}

impl App {
    /// A line of the host above the devices (no node installed, a group that was not taken over).
    pub fn set_group_note(&mut self, note: Option<String>) {
        self.group.note = note;
    }

    /// Gives the panel the way to the group's devices. Without one, the panel says what to do.
    pub fn set_group_connector(&mut self, connector: Arc<dyn GroupConnector>) {
        self.group.connector = Some(connector);
        self.group.next_poll = 0.0;
    }

    /// Reads the group again when it is time. Called with the platform's services, before the view.
    pub(crate) fn pump_group(&mut self, cx: &mut Cx) {
        let Some(connector) = self.group.connector.clone() else { return };
        if self.group.tree.is_none() {
            self.group.tree = Some(cx.new_entity(TreeState::default()));
        }
        let now = cx.now();
        if now < self.group.next_poll {
            cx.request_frame_at(self.group.next_poll);
            return;
        }
        let shown = self.panel_open(cx, crate::panels::Panel::Group);
        self.group.next_poll = now + if shown { POLL_SHOWN } else { POLL_HIDDEN };
        cx.request_frame_at(self.group.next_poll);
        let view = connector.view();
        if self.group.view.as_ref() == Some(&view) {
            return;
        }
        if let Some(tree) = &self.group.tree {
            // A device is opened the first time it is seen, if it answers; the person closes it after that.
            for d in view.devices.iter().filter(|d| d.online || d.this) {
                if self.group.opened.insert(key(d)) {
                    let k = key(d);
                    cx.update(tree, |s, _| {
                        s.expanded.insert(k);
                    });
                }
            }
        }
        self.group.view = Some(view);
        cx.notify();
    }

    /// "2 of 3 online" for the header and the rail button, once the group has been read.
    pub(crate) fn group_counter(&self) -> Option<String> {
        let v = self.group.view.as_ref().filter(|v| !v.devices.is_empty())?;
        Some(format!("{} of {} online", v.online(), v.devices.len()))
    }

    pub(crate) fn group_body(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let muted = |s: &str| {
            let note = text(s, t.ui_text(), t.text_muted).wrapped().access(Access::new(Role::Label).label(s));
            div().col().p(12.0).no_shrink().child(note)
        };
        // What the host and the link say about the state of the group, one line each.
        let mut notes: Vec<String> = self.group.note.iter().cloned().collect();
        if let Some(view) = &self.group.view {
            notes.extend(view.notes.iter().cloned());
        }
        let notes_col = |cx_notes: &[String]| {
            let mut col = div().col().no_shrink();
            for n in cx_notes {
                col = col.child(muted(n));
            }
            col
        };
        let in_a_group = self.group.view.as_ref().is_some_and(|v| !v.devices.is_empty());
        let (Some(view), Some(state), true) = (&self.group.view, &self.group.tree, in_a_group) else {
            let command = |cx: &mut Cx, id: &'static str, label: &str, kind: ButtonKind| {
                button(cx, Id::new("group").with(id), label, kind, move |cx| send(cx, q, Msg::Command(id)))
            };
            let pair = command(cx, "device.pair", "Pair a device", ButtonKind::Secondary);
            let join = command(cx, "device.join", "Join a group", ButtonKind::Secondary);
            let explanation = if self.group.connector.is_none() {
                "This device has no Taco node, so there is no group to list: the editor runs without a group. \
                 The node comes with the Taco installer (the taco-node package); once it is installed, the editor \
                 starts it and the devices appear here."
            } else {
                "This device is not in a group yet. To create one, choose \"Pair a device\" and show the code \
                 to the next device. To join one, choose \"Join a group\" and scan or type the pairing code of a device \
                 that is in it. The devices appear here once the group exists."
            };
            return div()
                .col()
                .gap(4.0)
                .child(notes_col(&notes))
                .child(muted(explanation))
                .child(div().row().gap(8.0).px(12.0).no_shrink().child(pair).child(join));
        };
        let roots = nodes_of(view);
        let list = tree(
            cx,
            Id::new("group-devices"),
            "Devices of the group",
            state,
            &roots,
            TreeCallbacks::default(),
            t.row_height(),
        )
        .grow(1.0);
        let mut col = div().col().child(notes_col(&notes));
        if view.devices.len() <= 1 {
            let pair = button(cx, Id::new("group-pair"), "Pair a device", ButtonKind::Secondary, move |cx| {
                send(cx, q, Msg::Command("device.pair"))
            });
            col = col
                .child(muted("No other device is in the group yet. Pair one to see it here."))
                .child(div().row().px(12.0).pb(8.0).no_shrink().child(pair));
        }
        let leave = button(cx, Id::new("group-leave"), "Leave this group", ButtonKind::Ghost, move |cx| {
            send(cx, q, Msg::Command("group.leave"))
        });
        let rename = button(cx, Id::new("group-rename"), "Rename this device", ButtonKind::Secondary, move |cx| {
            send(cx, q, Msg::Command("device.rename"))
        });
        col.child(list).child(div().row().gap(8.0).px(12.0).py(8.0).no_shrink().child(rename).child(leave))
    }

    /// How many devices the group has now, `None` while this device is in none (or the panel has not
    /// read the group yet).
    pub(crate) fn group_size(&self) -> Option<usize> {
        self.group.view.as_ref().map(|v| v.devices.len()).filter(|n| *n > 0)
    }

    /// The way to leave the group, when the host has one.
    pub(crate) fn group_connector(&self) -> Option<Arc<dyn GroupConnector>> {
        self.group.connector.clone()
    }

    /// This device is out of its group: the panel forgets the devices it showed, so that it offers
    /// to create or join a group at once instead of after the next poll.
    pub(crate) fn forget_group(&mut self) {
        self.group.view = None;
        self.group.next_poll = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use taco_node::group::{AcceptView, RunningView};

    use super::*;

    fn device(name: &str) -> DeviceView {
        DeviceView { id: "0a1b2c3d".into(), ..DeviceView::named(name) }
    }

    #[test]
    fn times_read_as_a_unit_that_fits() {
        assert_eq!(ago(5), "5 s ago");
        assert_eq!(ago(61), "1 min ago");
        assert_eq!(ago(7300), "2 h ago");
        assert_eq!(ago(200_000), "2 d ago");
    }

    #[test]
    fn a_row_says_the_state_in_words() {
        let mut d = device("alpha");
        d.form_factor = Some("laptop".into());
        d.online = true;
        assert_eq!(device_label(&d), "alpha, id 0a1b2c3d, laptop, online");
        d.paused = true;
        d.running_count = 2;
        assert_eq!(device_label(&d), "alpha, id 0a1b2c3d, laptop, online, paused, 2 running");
        assert_eq!(state_icon(&d), Icon::Paused);
        d.online = false;
        d.last_seen_secs = Some(130);
        assert_eq!(device_label(&d), "alpha, id 0a1b2c3d, laptop, offline, last seen 2 min ago");
        assert_eq!(state_icon(&d), Icon::Offline);
        d.last_seen_secs = None;
        assert!(device_label(&d).ends_with("offline, not seen yet"));
    }

    #[test]
    fn a_device_whose_connection_sleeps_is_idle_and_not_offline() {
        let mut d = device("alpha");
        d.form_factor = Some("tablet".into());
        d.online = true;
        d.idle = true;
        d.last_seen_secs = Some(185);
        assert_eq!(device_label(&d), "alpha, id 0a1b2c3d, tablet, idle, last seen 3 min ago");
        assert_eq!(state_icon(&d), Icon::Online, "reachable on demand");
        // The next word from it makes it online again; a failed wake-up makes it offline.
        d.idle = false;
        assert_eq!(device_label(&d), "alpha, id 0a1b2c3d, tablet, online");
        d.online = false;
        d.idle = false;
        assert_eq!(device_label(&d), "alpha, id 0a1b2c3d, tablet, offline, last seen 3 min ago");
    }

    #[test]
    fn the_lines_name_what_is_taken_refused_and_running() {
        let mut d = device("alpha");
        d.online = true;
        d.accepts = vec![
            AcceptView { kind: "build".into(), accepted: true, except: vec!["demo".into()] },
            AcceptView { kind: "shell".into(), accepted: false, except: vec![] },
        ];
        d.cores = Some(8);
        d.memory_mb = Some(16384);
        d.power = Some("mains".into());
        d.running = vec![RunningView {
            kind: "build".into(),
            project: "demo".into(),
            command: "cargo build".into(),
            seconds: 12,
        }];
        d.running_count = 1;
        d.warm_projects = vec!["demo".into()];
        d.language_servers = vec!["rust-analyzer for demo".into()];
        assert_eq!(
            detail_lines(&d),
            [
                "Takes: build (not for demo)",
                "Refuses: shell",
                "Hardware: 8 cores, 16 GB, mains power",
                "Runs build of demo: cargo build (12 s)",
                "Warm projects: demo",
                "Language server: rust-analyzer for demo",
            ]
        );
    }

    #[test]
    fn a_device_that_never_answered_has_one_line() {
        let d = DeviceView::named("beta");
        assert_eq!(detail_lines(&d).len(), 1);
    }
}
