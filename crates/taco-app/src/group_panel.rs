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
//! that answers has a "wifi" icon and the word "online"; one whose connection sleeps is reachable on
//! demand, so it keeps the wifi icon and reads "online, idle" with the time it was last heard from;
//! one that is being dialed has the spinner and "connecting..."; one that does not answer has a
//! crossed icon and "offline" with the time it was last heard from; a paused node has the pause icon
//! and the word "paused". The words are also the accessible name of the row. No state is told by
//! colour.

use std::collections::BTreeSet;
use std::sync::Arc;

use taco_node::group::{DeviceView, GroupConnector, GroupView};
use taco_ui::tokens::layout;
use taco_ui::widgets::{ButtonKind, PanelHeader, TreeCallbacks, TreeNode, TreeState, button, tree};
use taco_ui::{Access, Cx, Element, Entity, Id, Role, div, text};

use crate::app::{App, Msg, send};
use crate::icons::{Icon, SIZE_SMALL, icon_sized};
use taco_ui::icons::IconTone;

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
    /// Actions (a task, a shell, a language server) whose "connecting..." was already said in the
    /// status bar, so that it is said once and not at every look at the group.
    said_connecting: BTreeSet<String>,
    /// When `group.state` of the identity folder was last taken in (its time and size).
    state_seen: Option<(std::time::SystemTime, u64)>,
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

/// How a device's row shows it. One state for each row, told by an icon and a word, never by colour alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeviceState {
    Online,
    /// The connection sleeps; the next action dials the device again.
    Idle,
    /// A connection is being opened and has taken more than a moment (the node decides, see
    /// `taco_net::presence::CONNECTING_AFTER`).
    Connecting,
    Offline,
    Paused,
}

impl DeviceState {
    pub(crate) fn of(d: &DeviceView) -> DeviceState {
        if d.connecting && !d.this {
            DeviceState::Connecting
        } else if !d.online {
            DeviceState::Offline
        } else if d.paused {
            DeviceState::Paused
        } else if d.idle {
            DeviceState::Idle
        } else {
            DeviceState::Online
        }
    }

    /// The icon from the kit's set. An idle device is reachable on demand, so it has the icon of an
    /// online one; the word "idle" in the row tells the two apart.
    pub(crate) fn icon(self) -> Icon {
        match self {
            DeviceState::Online => Icon::Online,
            DeviceState::Idle => Icon::Online,
            DeviceState::Connecting => Icon::Connecting,
            DeviceState::Offline => Icon::Offline,
            DeviceState::Paused => Icon::Paused,
        }
    }

    /// The colour role of the icon. The kit has no green or red role, so the state is read from
    /// the icon and the word in the row name; the tone only adds to them: the text colour for
    /// online and idle, cue for connecting, disabled for offline, note for paused.
    pub(crate) fn tone(self) -> IconTone {
        match self {
            DeviceState::Online => IconTone::Text,
            DeviceState::Idle => IconTone::Text,
            DeviceState::Connecting => IconTone::Cue,
            DeviceState::Offline => IconTone::Disabled,
            DeviceState::Paused => IconTone::Note,
        }
    }
}

/// The icon of a device's row: its state, never only its colour.
fn state_icon(d: &DeviceView) -> Icon {
    DeviceState::of(d).icon()
}

/// The colour role of the icon of a device's row.
fn state_tone(d: &DeviceView) -> IconTone {
    DeviceState::of(d).tone()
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
    if DeviceState::of(d) == DeviceState::Connecting {
        // Reachable or not, the word is the same until the dial ends; "last seen" is for offline only.
        parts.push("connecting...".to_owned());
        if d.paused {
            parts.push("paused".to_owned());
        }
    } else if d.online {
        parts.push(if d.idle { "online, idle" } else { "online" }.to_owned());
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
    // One line for the last attempt that failed, whatever else is known.
    if let Some(why) = d.failure.as_ref().filter(|_| !d.this && !d.connecting) {
        out.push(format!("Last attempt to connect failed: {why}"));
    }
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
            TreeNode::folder(&k, &device_label(d), children).with_icon_tone(state_icon(d), state_tone(d))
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
        self.take_in_group_state();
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

    /// The node saves every change of the device list to `group.state` (a device removed here or
    /// on another device, a name, a pairing). The editor's own session signs and encrypts with the
    /// state it loaded, so a changed file is merged into it: a removed device is not a recipient of
    /// the next session document. A merge only adds what verifies; a file of another group changes nothing.
    fn take_in_group_state(&mut self) {
        let (Some(identity), Some(dir)) = (&self.identity, &self.host.identity) else { return };
        let path = dir.join("group.state");
        let Ok(meta) = std::fs::metadata(&path) else { return };
        let stamp = meta.modified().ok().map(|m| (m, meta.len()));
        if stamp.is_none() || stamp == self.group.state_seen {
            return;
        }
        let Some(disk) = std::fs::read(&path).ok().and_then(|b| taco_identity::GroupState::from_bytes(&b).ok()) else {
            return;
        };
        let shared = identity.state();
        let _ = shared.write().unwrap_or_else(|e| e.into_inner()).merge(&disk);
        self.group.state_seen = stamp;
    }

    /// `(online, total)` once the group has been read and is non-empty.
    pub(crate) fn group_counts(&self) -> Option<(usize, usize)> {
        let v = self.group.view.as_ref().filter(|v| !v.devices.is_empty())?;
        Some((v.online(), v.devices.len()))
    }

    /// "2 of 3 online" for the header and the rail button, once the group has been read.
    pub(crate) fn group_counter(&self) -> Option<String> {
        let (online, total) = self.group_counts()?;
        Some(format!("{online} of {total} online"))
    }

    pub(crate) fn group_parts(&self, cx: &mut Cx) -> (PanelHeader, Element) {
        let t = cx.theme.clone();
        let q = self.queue;
        let mut header = PanelHeader::new("Group").icon(icon_sized(Icon::Group, t.text, SIZE_SMALL));
        if let Some(c) = self.group_counter() {
            header = header.counter(c);
        }
        if self.group.view.as_ref().is_some_and(|v| !v.devices.is_empty()) {
            let pair = button(cx, Id::new("group-header-pair"), "Pair", ButtonKind::Secondary, move |cx| {
                send(cx, q, Msg::Command("device.pair"))
            });
            let join = button(cx, Id::new("group-header-join"), "Join", ButtonKind::Ghost, move |cx| {
                send(cx, q, Msg::Command("device.join"))
            });
            header = header.action(pair).action(join);
        }
        (header, self.group_body(cx))
    }

    pub(crate) fn group_body(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let muted = |s: &str| {
            let note = text(s, t.ui_text(), t.text_muted).wrapped().access(Access::new(Role::Label).label(s));
            div().col().p(layout::TEXT_INSET).no_shrink().child(note)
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
                .child(div().row().gap(8.0).px(layout::TEXT_INSET).no_shrink().child(pair).child(join));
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
                .child(div().row().px(layout::TEXT_INSET).pb(8.0).no_shrink().child(pair));
        }
        let leave = button(cx, Id::new("group-leave"), "Leave this group", ButtonKind::Ghost, move |cx| {
            send(cx, q, Msg::Command("group.leave"))
        });
        let rename = button(cx, Id::new("group-rename"), "Rename this device", ButtonKind::Secondary, move |cx| {
            send(cx, q, Msg::Command("device.rename"))
        });
        // Another device of the list is selected: it can be removed. The name is in the button, so that
        // the person (and a screen reader) knows which device the confirmation will be about. A
        // browser (no identity folder) takes no recovery code and shows no such button.
        let can_remove = self.host.identity.is_some();
        let remove = self.selected_device(cx).filter(|d| can_remove && !d.this && !d.device.is_empty()).map(|d| {
            let label = format!("Remove {} from group...", d.name);
            button(cx, Id::new("group-remove"), &label, ButtonKind::Secondary, move |cx| {
                send(cx, q, Msg::Command("group.remove"))
            })
        });
        let footer = div()
            .row()
            .items_center()
            .justify_between()
            .gap(8.0)
            .px(layout::TEXT_INSET)
            .py(6.0)
            .no_shrink()
            .child(rename)
            .child(leave);
        let mut col = col.child(list).child(div().h(1.0).bg(t.line).no_shrink());
        if let Some(remove) = remove {
            col = col.child(div().row().px(layout::TEXT_INSET).pt(6.0).no_shrink().child(remove));
        }
        col.child(footer)
    }

    /// The devices that are being connected to now, by the last look at the group: a connection that
    /// slept, or a device that did not answer, is being dialed and the dial has taken longer than a
    /// moment. This device is never in the list.
    pub(crate) fn connecting_devices(&self) -> Vec<String> {
        let Some(view) = &self.group.view else { return Vec::new() };
        view.devices.iter().filter(|d| d.connecting && !d.this).map(|d| d.name.clone()).collect()
    }

    /// "Connecting to alpha...", or `None` when no connection is being opened.
    pub(crate) fn connecting_line(&self) -> Option<String> {
        let names = self.connecting_devices();
        (!names.is_empty()).then(|| format!("Connecting to {}...", names.join(", ")))
    }

    /// Says "Connecting to ..." in the status bar once for the action `key`, while a dial lasts.
    pub(crate) fn say_connecting_once(&mut self, key: &str) {
        let Some(line) = self.connecting_line() else { return };
        if self.group.said_connecting.insert(key.to_owned()) {
            self.say(line);
        }
    }

    /// The action `key` has its answer (or its failure): the next one may say "connecting" again.
    pub(crate) fn connecting_over(&mut self, key: &str) {
        self.group.said_connecting.remove(key);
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

    /// The device whose row (or a line under it) is selected in the panel's list.
    pub(crate) fn selected_device(&self, cx: &Cx) -> Option<DeviceView> {
        let tree = self.group.tree.as_ref()?;
        let selected = cx.read(tree, |s| s.selected.clone())?;
        let row = selected.split('/').next().unwrap_or_default();
        self.group.view.as_ref()?.devices.iter().find(|d| key(d) == row).cloned()
    }

    /// A device was removed from the group: it leaves the list now, before the next look at the group.
    pub(crate) fn forget_device(&mut self, device: &str) {
        if let Some(view) = &mut self.group.view {
            view.devices.retain(|d| d.device != device);
        }
        self.group.next_poll = 0.0;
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
        assert_eq!(device_label(&d), "alpha, id 0a1b2c3d, tablet, online, idle");
        assert_eq!(state_icon(&d), Icon::Online, "reachable on demand, so shown as online");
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

    fn view_of(name: &str, edit: impl FnOnce(&mut DeviceView)) -> DeviceView {
        let mut d = device(name);
        d.form_factor = Some("tablet".into());
        edit(&mut d);
        d
    }

    #[test]
    fn a_device_is_connecting_until_the_connection_is_there_or_the_dial_failed() {
        let sleeping = view_of("alpha", |d| {
            d.online = true;
            d.idle = true;
            d.last_seen_secs = Some(185);
        });
        assert_eq!(DeviceState::of(&sleeping), DeviceState::Idle);
        // The next action dials it: the row says so, reachable or not.
        let dialing = DeviceView { connecting: true, ..sleeping.clone() };
        assert_eq!(DeviceState::of(&dialing), DeviceState::Connecting);
        assert_eq!(device_label(&dialing), "alpha, id 0a1b2c3d, tablet, connecting...");
        // The dial succeeds: online, as the next message from it makes it.
        let up = DeviceView { connecting: false, idle: false, ..dialing.clone() };
        assert_eq!(DeviceState::of(&up), DeviceState::Online);
        assert_eq!(device_label(&up), "alpha, id 0a1b2c3d, tablet, online");
        // It fails: offline, with its reason as a line of its own.
        let failed = DeviceView {
            connecting: false,
            online: false,
            idle: false,
            failure: Some("cannot connect to 0a1b2c3d: timed out".into()),
            ..dialing
        };
        assert_eq!(DeviceState::of(&failed), DeviceState::Offline);
        assert_eq!(device_label(&failed), "alpha, id 0a1b2c3d, tablet, offline, last seen 3 min ago");
        assert_eq!(detail_lines(&failed)[0], "Last attempt to connect failed: cannot connect to 0a1b2c3d: timed out");
    }

    #[test]
    fn a_device_being_dialed_that_was_never_heard_says_only_connecting() {
        let d = view_of("beta", |d| d.connecting = true);
        assert_eq!(device_label(&d), "beta, id 0a1b2c3d, tablet, connecting...");
        // This device never connects to itself, whatever the flag says.
        let this = view_of("alpha", |d| {
            d.this = true;
            d.online = true;
            d.connecting = true;
        });
        assert_eq!(DeviceState::of(&this), DeviceState::Online);
    }

    #[test]
    fn every_state_has_its_own_icon_and_a_word_in_the_row_name() {
        // Idle is online with a sleeping connection: it shares the online icon and adds a word.
        let idle = view_of("a", |d| (d.online, d.idle) = (true, true));
        assert!(device_label(&idle).contains("online, idle"), "{}", device_label(&idle));
        assert_eq!(state_icon(&idle), Icon::Online);
        let states = [
            ("online", view_of("a", |d| d.online = true)),
            ("connecting...", view_of("a", |d| d.connecting = true)),
            ("offline", view_of("a", |_| {})),
            ("paused", view_of("a", |d| (d.online, d.paused) = (true, true))),
        ];
        let mut icons = Vec::new();
        for (word, d) in &states {
            assert!(device_label(d).contains(word), "{word}: {}", device_label(d));
            icons.push(state_icon(d));
        }
        for (i, a) in icons.iter().enumerate() {
            assert!(icons[i + 1..].iter().all(|b| a != b), "two states share an icon: {icons:?}");
        }
    }

    #[test]
    fn every_state_has_its_own_tone_and_the_tree_row_gets_it() {
        let idle = view_of("a", |d| (d.online, d.idle) = (true, true));
        assert_eq!(state_tone(&idle), IconTone::Text, "idle looks like online");
        let states = [
            view_of("a", |d| d.online = true),
            view_of("a", |d| d.connecting = true),
            view_of("a", |_| {}),
            view_of("a", |d| (d.online, d.paused) = (true, true)),
            idle,
        ];
        let tones: Vec<IconTone> = states.iter().map(state_tone).collect();
        for (i, a) in tones[..4].iter().enumerate() {
            assert!(tones[i + 1..4].iter().all(|b| a != b), "two states share a tone: {tones:?}");
        }
        assert_eq!(tones[1], IconTone::Cue);
        for (d, tone) in states.iter().zip(&tones) {
            let view = GroupView { devices: vec![d.clone()], ..GroupView::default() };
            let nodes = nodes_of(&view);
            assert_eq!((nodes[0].icon, nodes[0].icon_tone), (Some(state_icon(d)), *tone));
        }
    }

    #[test]
    fn a_paused_device_that_is_being_dialed_keeps_the_word_paused() {
        let d = view_of("a", |d| (d.online, d.paused, d.connecting) = (true, true, true));
        assert_eq!(device_label(&d), "a, id 0a1b2c3d, tablet, connecting..., paused");
    }
}
