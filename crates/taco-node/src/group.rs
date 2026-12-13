//! What the editor shows about the group: every device with what it takes, what it runs and what
//! it has warm. The data is a plain snapshot so that the panel needs no network and a test can
//! hand it fake devices; `taco_node_runner::node::Node::group_connector` builds the real one from
//! the node's gossip cache, its group state and its settings.

/// A task running on this device, as the panel lists it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RunningView {
    pub kind: String,
    pub project: String,
    pub command: String,
    pub seconds: u64,
}

/// One work kind and whether the device takes it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AcceptView {
    pub kind: String,
    pub accepted: bool,
    /// Projects the kind is refused for when the device takes it otherwise. Only this device's own
    /// settings carry these; gossip announces the exclusions that hold for every project.
    pub except: Vec<String>,
}

/// One device of the group.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DeviceView {
    pub name: String,
    /// The first characters of the device id.
    pub id: String,
    /// The whole device id (hex), which "Remove from group" names. Empty where it is not known
    /// (a node of an earlier version, a device heard by gossip only).
    #[serde(default)]
    pub device: String,
    /// The device the editor runs on.
    pub this: bool,
    pub form_factor: Option<String>,
    /// Reachable: the connection is open or asleep. `false` is offline.
    pub online: bool,
    /// Online, but the connection sleeps: nothing was exchanged for a while and the next action
    /// dials the device again. The time of the last word is in `last_seen_secs`.
    #[serde(default)]
    pub idle: bool,
    /// A connection to the device is being opened and has taken longer than a moment (the first
    /// message after sleep, or a retry of a device that did not answer). Ends when the dial ends.
    #[serde(default)]
    pub connecting: bool,
    /// Why the last attempt to reach the device failed, one line, until one succeeds.
    #[serde(default)]
    pub failure: Option<String>,
    /// Seconds since the device last answered gossip; `None` for this device and for one that has
    /// not answered since the node started.
    pub last_seen_secs: Option<u64>,
    pub asleep: bool,
    /// The owner paused the node: it declines every announcement.
    pub paused: bool,
    /// What the device takes and refuses, one entry for each work kind. Empty when not known.
    pub accepts: Vec<AcceptView>,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub cores: Option<u32>,
    pub memory_mb: Option<u64>,
    /// `mains` or `battery`.
    pub power: Option<String>,
    /// Tasks running now: those of this device in full.
    pub running: Vec<RunningView>,
    /// How many tasks run; for another device this is all gossip says about them.
    pub running_count: u32,
    pub warm_projects: Vec<String>,
    /// `program for project` of the language servers this device runs for the others. Only this
    /// device's own are known.
    pub language_servers: Vec<String>,
}

impl DeviceView {
    /// A device with nothing known yet but its name.
    pub fn named(name: &str) -> DeviceView {
        DeviceView {
            name: name.to_owned(),
            id: String::new(),
            device: String::new(),
            this: false,
            form_factor: None,
            online: false,
            idle: false,
            connecting: false,
            failure: None,
            last_seen_secs: None,
            asleep: false,
            paused: false,
            accepts: Vec::new(),
            os: None,
            arch: None,
            cores: None,
            memory_mb: None,
            power: None,
            running: Vec::new(),
            running_count: 0,
            warm_projects: Vec::new(),
            language_servers: Vec::new(),
        }
    }

    /// The kinds the device takes, in the order of `WorkKind::ALL`.
    pub fn takes(&self) -> Vec<&str> {
        self.accepts.iter().filter(|a| a.accepted).map(|a| a.kind.as_str()).collect()
    }

    /// The kinds the device refuses.
    pub fn refuses(&self) -> Vec<&str> {
        self.accepts.iter().filter(|a| !a.accepted).map(|a| a.kind.as_str()).collect()
    }

    /// Whether the device accepts a task of `kind` now: online, not paused and not excluding it.
    pub fn accepts_kind(&self, kind: &str) -> bool {
        self.online
            && !self.paused
            && self.accepts.iter().find(|a| a.kind == kind).is_none_or(|a| a.accepted && a.except.is_empty())
    }
}

/// Every device of the group, this one first and then the others by name.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GroupView {
    /// The first characters of the group id.
    pub group: String,
    pub devices: Vec<DeviceView>,
    /// Plain sentences about the state of the link to the group, shown above the devices: no node
    /// is running here, the device is in no group yet, the node was restarted.
    pub notes: Vec<String>,
}

impl GroupView {
    pub fn online(&self) -> usize {
        self.devices.iter().filter(|d| d.online).count()
    }
}

/// The editor's way to what the group looks like now. Cheap to call: it reads what the node
/// already knows and does not touch the network.
pub trait GroupConnector: Send + Sync {
    fn view(&self) -> GroupView;

    /// Takes this device out of its group: the node stops and the files that make the device a
    /// member are removed (the device key stays). It may take a few seconds, so callers do not
    /// ask on the UI thread. Where the connector cannot do it the answer says so.
    fn leave(&self) -> Result<(), String> {
        Err("this device cannot leave its group from here".to_owned())
    }

    /// The app came to the front (`true`) or went to the background (`false`). In the background the
    /// node closes its idle connections and stops gossiping; coming back wakes them. Where the
    /// connector has no node of its own to tell, nothing happens.
    fn set_foreground(&self, _foreground: bool) {}

    /// Something outside the node needs the network (a pairing dialog is open): `Some(why)` until it is
    /// over. A node that closes its network in the background (Android) leaves it open while this is set,
    /// up to its limit. Where the connector has no node of its own to tell, nothing happens.
    fn set_busy(&self, _reason: Option<String>) {}

    /// Gives this device a new name in the group: the node signs it with the device key and the other
    /// devices take it over. Where the connector cannot do it the answer says so.
    fn rename(&self, _name: &str) -> Result<(), String> {
        Err("this device cannot be renamed from here".to_owned())
    }

    /// Takes member lists signed with the recovery code (the bytes of `taco_identity::MemberLists`)
    /// into the group. The editor signs them in its window from the code the person typed; the
    /// node only checks, saves and spreads them, and never sees the code. The removed devices lose
    /// their connections at once and come back only by pairing again. Returns the names they had.
    /// It may take a moment, so callers do not ask on the UI thread. Where the connector cannot do
    /// it the answer says so.
    fn remove(&self, _lists: &[u8]) -> Result<Vec<String>, String> {
        Err("devices cannot be removed from here".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(accepts: &[(&str, bool)]) -> DeviceView {
        DeviceView {
            online: true,
            accepts: accepts
                .iter()
                .map(|(k, a)| AcceptView { kind: (*k).to_owned(), accepted: *a, except: Vec::new() })
                .collect(),
            ..DeviceView::named("alpha")
        }
    }

    #[test]
    fn a_device_takes_what_it_does_not_exclude() {
        let d = device(&[("build", true), ("shell", false)]);
        assert_eq!(d.takes(), ["build"]);
        assert_eq!(d.refuses(), ["shell"]);
        assert!(d.accepts_kind("build"));
        assert!(!d.accepts_kind("shell"));
    }

    #[test]
    fn an_offline_or_paused_device_accepts_nothing() {
        let mut d = device(&[("build", true)]);
        d.paused = true;
        assert!(!d.accepts_kind("build"));
        d.paused = false;
        d.online = false;
        assert!(!d.accepts_kind("build"));
    }

    #[test]
    fn a_kind_refused_for_some_projects_is_not_accepted_for_every_use() {
        let mut d = device(&[("build", true)]);
        d.accepts[0].except = vec!["demo".into()];
        assert!(!d.accepts_kind("build"));
    }
}
