//! The group as the editor's panel shows it: this device, then every other device of the group
//! with what gossip last said about it. The node reads its own state, its gossip cache and its
//! group state; nothing here touches the network.

use std::sync::Arc;

use taco_exec::WorkKind;
use taco_net::Heard;
use taco_net::Transport as _;
use taco_net::presence::Presence;
use taco_node::caps::{Capabilities, NodeState};
use taco_node::group::{AcceptView, DeviceView, GroupConnector, GroupView, RunningView};
use taco_policy::{MachineSettings, PowerState};

use crate::runner::NodeHandles;

/// What the editor asks for: the group as this node sees it now.
pub struct NodeGroupConnector {
    handles: Arc<NodeHandles>,
}

impl NodeGroupConnector {
    pub fn new(handles: Arc<NodeHandles>) -> Self {
        Self { handles }
    }
}

impl GroupConnector for NodeGroupConnector {
    fn view(&self) -> GroupView {
        group_view(&self.handles)
    }

    fn set_foreground(&self, foreground: bool) {
        set_foreground(&self.handles, foreground);
    }

    fn rename(&self, name: &str) -> Result<(), String> {
        (self.handles.rename)(name).map(|_| ())
    }

    fn remove(&self, lists: &[u8]) -> Result<Vec<String>, String> {
        (self.handles.remove)(lists)
    }
}

/// The app (or the editor windows of a desktop) went to the background or came back. The node says so in
/// its labels and tells the peers it is connected to at once, so that they show it as idle (or online)
/// within seconds. In the background the connections that carry nothing are closed, after the news.
/// Called again with the same state it does nothing.
pub fn set_foreground(h: &NodeHandles, foreground: bool) {
    let pace = h.net.pace();
    if pace.is_foreground() == foreground {
        return;
    }
    {
        let mut agent = h.agent.lock().unwrap_or_else(|e| e.into_inner());
        if foreground {
            agent.state.caps.labels.remove(taco_node::caps::BACKGROUND_LABEL);
        } else {
            agent.state.caps.labels.insert(taco_node::caps::BACKGROUND_LABEL.to_owned());
        }
    }
    pace.set_foreground(foreground);
    // One message to the peers that are connected; the connections of this node sleep once it is sent.
    h.net.announce_state(!foreground);
    if !foreground {
        // A running shell or task keeps its own connection; the others close now.
        h.lsp_wire.sleep();
        h.shell_wire.sleep();
        h.agents_wire.sleep();
    }
}

fn power_word(p: PowerState) -> &'static str {
    match p {
        PowerState::Mains => "mains",
        PowerState::Battery => "battery",
    }
}

/// What the machine's own settings say about each kind: taken, or refused for every project, or
/// taken except for some projects.
fn own_accepts(settings: &MachineSettings) -> Vec<AcceptView> {
    WorkKind::ALL
        .into_iter()
        .map(|kind| {
            let of_kind = || settings.exclusions.iter().filter(move |e| e.kind == kind);
            let accepted = !of_kind().any(|e| e.project.is_none());
            let mut except: Vec<String> = of_kind().filter_map(|e| e.project.clone()).collect();
            except.sort();
            except.dedup();
            AcceptView { kind: kind.to_string(), accepted, except: if accepted { except } else { Vec::new() } }
        })
        .collect()
}

/// What a peer announced about each kind: its labels carry the exclusions that hold for every project.
fn announced_accepts(caps: &Capabilities) -> Vec<AcceptView> {
    WorkKind::ALL
        .into_iter()
        .map(|kind| AcceptView { kind: kind.to_string(), accepted: !caps.excludes(kind), except: Vec::new() })
        .collect()
}

fn fill_caps(d: &mut DeviceView, caps: &Capabilities) {
    d.form_factor = Some(caps.form_factor.to_string());
    d.os = caps.os.map(|o| o.as_str().to_owned());
    d.arch = Some(caps.arch.clone()).filter(|a| !a.is_empty());
    d.cores = Some(caps.cores);
    d.memory_mb = caps.memory_mb;
    d.power = Some(power_word(caps.power).to_owned());
}

fn from_heard(h: &NodeHandles, name: &str, heard: &Heard) -> DeviceView {
    let state: &NodeState = &heard.state;
    let mut d = DeviceView::named(name);
    d.id = heard.device.short();
    d.device = heard.device.to_hex();
    d.online = heard.online;
    // Idle: the connection sleeps, or the device said it went to the background.
    d.idle = heard.online && (heard.presence == Presence::Idle || state.caps.background());
    d.connecting = h.dials.connecting(&heard.device);
    // A device that said it went to the background and closed its network does not answer: that is no failure.
    d.failure = if heard.away { None } else { h.net.last_failure(&heard.device) };
    d.last_seen_secs = Some(heard.age.as_secs());
    d.asleep = state.asleep;
    d.paused = state.caps.paused();
    d.accepts = announced_accepts(&state.caps);
    fill_caps(&mut d, &state.caps);
    d.running_count = state.running;
    d.warm_projects = state.warm_projects.iter().cloned().collect();
    d
}

/// This device first, then the others by name.
pub fn group_view(h: &NodeHandles) -> GroupView {
    let (own_state, settings, paused) = {
        let agent = h.agent.lock().unwrap_or_else(|e| e.into_inner());
        (agent.state.clone(), agent.settings.clone(), agent.paused)
    };
    let group_state = h.membership.snapshot();
    let members = group_state.members().unwrap_or_default();
    // The group's record of a device's name (its own, signed by it) is newer than the name in its gossip,
    // which it announced when its node started.
    let this_name = members.iter().find(|m| m.id == h.device).map_or(h.name.clone(), |m| m.name.clone());
    let mut this = DeviceView::named(&this_name);
    this.this = true;
    this.id = h.device.short();
    this.device = h.device.to_hex();
    this.online = true;
    this.asleep = own_state.asleep;
    this.paused = paused;
    this.accepts = own_accepts(&settings);
    fill_caps(&mut this, &own_state.caps);
    this.warm_projects = own_state.warm_projects.iter().cloned().collect();
    let mut running: Vec<_> = h.running.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
    running.sort_by_key(|t| t.started);
    this.running_count = running.len() as u32;
    this.running = running
        .into_iter()
        .map(|t| RunningView {
            kind: t.kind.to_string(),
            project: t.project,
            command: t.command.trim().to_owned(),
            seconds: t.started.elapsed().as_secs(),
        })
        .collect();
    this.language_servers = h
        .lsp_host
        .sessions()
        .into_iter()
        .map(|l| format!("{} for {}{}", l.program, l.project, if l.attached { "" } else { ", no client now" }))
        .collect();

    let heard = h.cache.entries();
    let mut others: Vec<DeviceView> = members
        .iter()
        .filter(|m| m.id != h.device)
        .map(|m| match heard.iter().find(|e| e.device == m.id) {
            Some(e) => from_heard(h, &m.name, e),
            None => {
                let mut d = DeviceView::named(&m.name);
                d.id = m.id.short();
                d.device = m.id.to_hex();
                d.connecting = h.dials.connecting(&m.id);
                d.failure = h.net.last_failure(&m.id);
                d
            }
        })
        .collect();
    // A node that answers but is not in the list (the list is older than the gossip) is shown too;
    // one that was removed from the group is not.
    for e in &heard {
        if e.device != h.device && !members.iter().any(|m| m.id == e.device) && !group_state.is_removed(&e.device) {
            others.push(from_heard(h, &e.state.id.0, e));
        }
    }
    others.sort_by(|a, b| a.name.cmp(&b.name));
    let mut devices = vec![this];
    devices.extend(others);
    let mut notes = Vec::new();
    if group_state.is_removed(&h.device) {
        notes.push(
            "This device was removed from the group with the recovery code: the others no longer answer it. To use \
             the group again, choose \"Leave this group\" here, then pair this device again with a code from a \
             device of the group."
                .to_owned(),
        );
    }
    GroupView { group: h.group.chars().take(8).collect(), devices, notes }
}
