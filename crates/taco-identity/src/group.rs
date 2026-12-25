//! The members of a group (docs/security.md, "Membership signed by device keys and the recovery
//! key").
//!
//! - A [`MemberList`] signed with the recovery key names the members of one epoch and every device
//!   removed so far. Only a person who types the recovery code makes one.
//! - An [`Add`] signed by a member adds a device in the current epoch. That is how pairing works.
//! - A [`DeviceRecord`] signed by a device gives its own name and machine hint.
//!
//! The members follow from the held lists and entries alone ([`View::compute`]): the removed
//! devices of every list of every epoch, the devices in every list of the highest epoch, and the
//! devices that counting `Add` entries add. Which entries count is fixed by their authors and their
//! hashes, never by the order in which they arrived.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::error::{IdentityError, Result};
use crate::keys::{DeviceId, DeviceKey, GroupId};
use crate::machine::MachineHint;
use crate::recovery::RecoveryKey;
use crate::signed::{Document, Signed};

/// `Add` entries of one author that count in one epoch: the ones with the lowest hashes.
pub const MAX_ADDS_PER_AUTHOR: usize = 32;
/// `Add` entries that count in one epoch, taken by their priority, then by hash (`count_adds`).
pub const MAX_ADDS_PER_EPOCH: usize = 1024;
/// Lists of the highest epoch kept (the code typed on several devices at once).
pub const MAX_LISTS_PER_EPOCH: usize = 4;
/// Lists of lower epochs kept for the devices they remove.
pub const MAX_REMOVAL_LISTS: usize = 16;
/// Members a group holds at most: `Add` entries stop counting when the list devices and the devices
/// they added reach it, and a list with more is not taken.
pub const MAX_MEMBERS: usize = 2048;
/// Adders every member of a list keeps at least. The counting `Add` entries of one device are not
/// limited; a list holds at most [`MAX_LIST_ADDERS`] adders in all, and the code cuts the longest
/// `added_by` first, never below this.
pub const MAX_ADDERS: usize = 4;
/// Adders a list names in all, over every member. A list with more is not taken.
pub const MAX_LIST_ADDERS: usize = MAX_ADDERS * MAX_MEMBERS;
/// Devices a group removes over its life. The code refuses a removal beyond it, and a list that
/// names more is not taken.
pub const MAX_REMOVED: usize = 4096;
/// The largest encoded state a device takes. The limits above keep every state a device can hold
/// below it (the test `the_largest_possible_state_fits_the_limit` builds the largest), so a device
/// always loads its own file; the rest is room under the 16 MiB a network message may have.
pub const MAX_STATE_BYTES: usize = 12 * 1024 * 1024;
/// The longest device name, in characters.
pub const MAX_NAME_CHARS: usize = 64;
/// `Add` entries read from one message; a held state carries at most [`MAX_ADDS_PER_EPOCH`]. With
/// the lists and records read from one message (at most as many as a held state carries), it
/// bounds the signatures one message makes a device check.
const MAX_INCOMING_ADDS: usize = 2 * MAX_ADDS_PER_EPOCH;

/// A name as the group keeps it: no control characters, trimmed, at most [`MAX_NAME_CHARS`].
/// Empty if nothing is left.
pub fn clean_name(name: &str) -> String {
    let no_control: String = name.chars().filter(|c| !c.is_control()).collect();
    let cut: String = no_control.trim().chars().take(MAX_NAME_CHARS).collect();
    cut.trim().to_owned()
}

/// One member as a list names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListMember {
    pub id: DeviceId,
    /// The devices that added it, carried from list to list. Empty for the first device and for a
    /// device the code put in directly.
    pub added_by: Vec<DeviceId>,
    /// Joined through the browser pairing of a node: its `Add` entries do not count.
    pub browser: bool,
    /// When it was added, as the adding device wrote it (for display).
    pub added_at: u64,
}

/// The members of one epoch, signed with the recovery key. It holds no names and no machine hints,
/// so it can lie on the session remote in clear.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberList {
    pub group: GroupId,
    pub epoch: u64,
    pub members: Vec<ListMember>,
    /// The devices removed so far, in any epoch, that a list named as members. Each list carries them
    /// into the next one, at most [`MAX_REMOVED`].
    pub removed: Vec<DeviceId>,
    /// The devices this list removes that no list named: devices `Add` entries brought in since the
    /// previous list. Later lists do not carry them, so a thief's keys use up nothing of
    /// [`MAX_REMOVED`]; this list is held as long as it is the only one that removes one of them
    /// (docs/security.md, "Removed devices"). With the members, at most [`MAX_MEMBERS`].
    pub removed_unlisted: Vec<DeviceId>,
    /// Further recovery public keys (a passkey in a later round). Empty in this version.
    pub recovery: Vec<[u8; 32]>,
    /// When it was written (for display).
    pub written_at: u64,
}

impl Document for MemberList {
    const CONTEXT: &'static str = "taco/member-list/1";
}

impl MemberList {
    /// Every device the list removes: the carried ones and its own unlisted ones.
    pub fn all_removed(&self) -> impl Iterator<Item = &DeviceId> {
        self.removed.iter().chain(&self.removed_unlisted)
    }
}

/// A member's statement that a device joins the group in this epoch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Add {
    pub group: GroupId,
    pub epoch: u64,
    pub device: DeviceId,
    /// The name and machine of the device as its request gave them, until it signs its own record.
    pub name: String,
    pub machine: Option<MachineHint>,
    /// The device joined through the browser pairing of a node.
    pub browser: bool,
    pub at: u64,
}

impl Document for Add {
    const CONTEXT: &'static str = "taco/add/1";
}

/// A device's own name and machine hint. Only the device itself signs it, and it changes nothing
/// about membership.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub group: GroupId,
    pub device: DeviceId,
    pub name: String,
    pub machine: Option<MachineHint>,
    pub at: u64,
}

impl Document for DeviceRecord {
    const CONTEXT: &'static str = "taco/device-record/1";
}

/// A message one device signs for another. The signer is the sender.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub sent_at: u64,
    pub body: Vec<u8>,
}

impl Document for Message {
    const CONTEXT: &'static str = "taco/message/1";
}

/// A member as the group shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceEntry {
    pub id: DeviceId,
    pub name: String,
    pub added_at: u64,
    /// The devices that added it: from the list, or the authors of its counting `Add` entries.
    pub added_by: Vec<DeviceId>,
    pub browser: bool,
    /// Added since the newest list, by an `Add`.
    pub since_list: bool,
}

/// The group state as it travels and lies on disk, before any check. A device builds a
/// [`GroupState`] from it with [`GroupState::from_bytes`] or takes it in with
/// [`GroupState::merge_bytes`]; both check every signature they keep.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RawState {
    pub group: GroupId,
    pub lists: Vec<Signed<MemberList>>,
    pub removals: Vec<Signed<MemberList>>,
    pub adds: Vec<Signed<Add>>,
    pub records: Vec<Signed<DeviceRecord>>,
}

impl RawState {
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        postcard::to_stdvec(self).map_err(|e| IdentityError::Encoding(e.to_string()))
    }
}

/// The lists alone, as `refs/taco/<group>/members` on the session remote holds them.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemberLists {
    pub group: GroupId,
    pub lists: Vec<Signed<MemberList>>,
    pub removals: Vec<Signed<MemberList>>,
}

impl MemberLists {
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        postcard::to_stdvec(self).map_err(|e| IdentityError::Encoding(e.to_string()))
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_STATE_BYTES {
            return Err(IdentityError::Malformed("member lists too large"));
        }
        postcard::from_bytes(bytes).map_err(|_| IdentityError::Malformed("member lists"))
    }
}

/// What the held lists and entries say. Computed after every change, never sent.
#[derive(Clone, Debug, Default)]
struct View {
    epoch: u64,
    members: Vec<DeviceEntry>,
    index: HashMap<DeviceId, usize>,
    /// Removed devices with the time of the earliest list that removes each.
    removed: BTreeMap<DeviceId, u64>,
    machines: HashMap<DeviceId, MachineHint>,
    /// Hashes of the `Add` entries that count.
    counted: HashSet<[u8; 32]>,
    /// For each device added since the list, the author of each counting `Add` and its browser mark.
    marks: HashMap<DeviceId, Vec<(DeviceId, bool)>>,
}

struct AddItem {
    add: Add,
    author: DeviceId,
    hash: [u8; 32],
    /// Its place in `stored.adds`.
    at: usize,
}

impl View {
    /// The members from stored items that were checked when they came in.
    fn compute(stored: &RawState) -> View {
        Self::compute_checking(stored, &HashSet::new())
    }

    /// The members from stored items, where the `Add` entries with a hash in `unchecked` are not
    /// verified yet. Such an entry is verified when its author becomes a member and only then, so an
    /// entry whose author never becomes a member costs no verification.
    fn compute_checking(stored: &RawState, unchecked: &HashSet<[u8; 32]>) -> View {
        let group = stored.group;
        let lists: Vec<MemberList> = stored.lists.iter().filter_map(|s| s.peek().ok()).collect();
        let removals: Vec<MemberList> = stored.removals.iter().filter_map(|s| s.peek().ok()).collect();
        let mut removed: BTreeMap<DeviceId, u64> = BTreeMap::new();
        for list in lists.iter().chain(&removals) {
            for d in list.all_removed() {
                let at = removed.entry(*d).or_insert(list.written_at);
                *at = (*at).min(list.written_at);
            }
        }
        let Some(first) = lists.first() else { return View { removed, ..View::default() } };
        let epoch = first.epoch;

        // The base: devices in every list of the epoch, in the order of the first.
        let mut members: Vec<DeviceEntry> = Vec::new();
        let mut taken: HashSet<DeviceId> = HashSet::new();
        let other_lists: Vec<HashMap<DeviceId, &ListMember>> =
            lists[1..].iter().map(|l| l.members.iter().rev().map(|x| (x.id, x)).collect()).collect();
        for m in &first.members {
            if removed.contains_key(&m.id) || !taken.insert(m.id) {
                continue;
            }
            let others: Vec<&ListMember> = other_lists.iter().filter_map(|l| l.get(&m.id).copied()).collect();
            if others.len() + 1 != lists.len() {
                continue;
            }
            let mut added_by = m.added_by.clone();
            for a in others.iter().flat_map(|o| &o.added_by) {
                if !added_by.contains(a) {
                    added_by.push(*a);
                }
            }
            members.push(DeviceEntry {
                id: m.id,
                name: String::new(),
                added_at: others.iter().map(|o| o.added_at).fold(m.added_at, u64::min),
                added_by,
                browser: m.browser || others.iter().any(|o| o.browser),
                since_list: false,
            });
        }

        let adds: Vec<AddItem> = stored
            .adds
            .iter()
            .enumerate()
            .filter_map(|(at, s)| {
                Some(AddItem {
                    add: s.peek().ok()?,
                    author: DeviceId::from_bytes(*s.signer()).ok()?,
                    hash: s.hash(),
                    at,
                })
            })
            .collect();
        let mut valid = |i: usize| {
            let item = &adds[i];
            !unchecked.contains(&item.hash) || stored.adds[item.at].verify().is_ok()
        };
        let counted = count_adds(group, epoch, &members, &removed, &adds, &mut valid);
        let mut index: HashMap<DeviceId, usize> = members.iter().enumerate().map(|(i, m)| (m.id, i)).collect();
        let mut machines: HashMap<DeviceId, MachineHint> = HashMap::new();
        let mut marks: HashMap<DeviceId, Vec<(DeviceId, bool)>> = HashMap::new();
        for &i in &counted {
            let item = &adds[i];
            marks.entry(item.add.device).or_default().push((item.author, item.add.browser));
            match index.get(&item.add.device) {
                Some(&at) => {
                    let entry = &mut members[at];
                    if !entry.added_by.contains(&item.author) {
                        entry.added_by.push(item.author);
                    }
                    // A browser only while every counting `Add` says so (count_adds).
                    entry.browser &= item.add.browser;
                    entry.added_at = entry.added_at.min(item.add.at);
                }
                None => {
                    index.insert(item.add.device, members.len());
                    members.push(DeviceEntry {
                        id: item.add.device,
                        name: clean_name(&item.add.name),
                        added_at: item.add.at,
                        added_by: vec![item.author],
                        browser: item.add.browser,
                        since_list: true,
                    });
                }
            }
            if let Some(hint) = item.add.machine {
                machines.entry(item.add.device).or_insert(hint);
            }
        }
        for signed in &stored.records {
            let Ok(record) = signed.peek() else { continue };
            if let Some(&at) = index.get(&record.device) {
                members[at].name = record.name.clone();
                if let Some(hint) = record.machine {
                    machines.insert(record.device, hint);
                }
            }
        }
        for entry in &mut members {
            if entry.name.is_empty() {
                entry.name = entry.id.short();
            }
        }
        View {
            epoch,
            members,
            index,
            removed,
            machines,
            counted: counted.iter().map(|&i| adds[i].hash).collect(),
            marks,
        }
    }

    fn member(&self, id: &DeviceId) -> Option<&DeviceEntry> {
        self.index.get(id).map(|&i| &self.members[i])
    }
}

/// The `Add` entries that count, in the order they are applied. Each entry has a priority: the
/// depth of its author (0 for a device of the list, else one more than the depth of the author of
/// the entry that brought it in) plus its place among the author's own entries by hash (1 for the
/// lowest). An author has at most [`MAX_ADDS_PER_AUTHOR`] entries, one per device. Entries count
/// by priority, then by hash, at most [`MAX_ADDS_PER_EPOCH`] in all, and none that would bring a
/// new device once the group has [`MAX_MEMBERS`]. A device may have any number of adders.
///
/// No other limit drops an entry, and the epoch and member limits reach the entries of an author
/// only after everything of a lower priority: the first entry of every device of the list has
/// priority 1, whatever any other device signs (docs/security.md, "Which `Add` entries count").
///
/// `valid` is asked about an entry when its author becomes a member that is not a browser, before
/// the entry takes a place in the author's budget. The entries are indexed by author once and each
/// passes the heap once: the cost is the entries times a logarithm, however long a chain of authors.
fn count_adds(
    group: GroupId,
    epoch: u64,
    base: &[DeviceEntry],
    removed: &BTreeMap<DeviceId, u64>,
    adds: &[AddItem],
    valid: &mut dyn FnMut(usize) -> bool,
) -> Vec<usize> {
    type Heap = BinaryHeap<Reverse<(u64, [u8; 32], usize)>>;
    /// Puts the entries of a member that adds into the heap. An author comes here once, or a second
    /// time when its browser mark is cleared; then none of its entries was looked at before.
    fn open(
        author: DeviceId,
        depth: u64,
        by_author: &mut HashMap<DeviceId, Vec<usize>>,
        adds: &[AddItem],
        valid: &mut dyn FnMut(usize) -> bool,
        heap: &mut Heap,
    ) {
        let Some(mut own) = by_author.remove(&author) else { return };
        own.sort_by_key(|&i| adds[i].hash);
        let mut seen: HashSet<DeviceId> = HashSet::new();
        for i in own {
            if seen.len() >= MAX_ADDS_PER_AUTHOR {
                break;
            }
            if !seen.contains(&adds[i].add.device) && valid(i) {
                seen.insert(adds[i].add.device);
                heap.push(Reverse((depth + seen.len() as u64, adds[i].hash, i)));
            }
        }
    }

    let base_ids: HashSet<DeviceId> = base.iter().map(|m| m.id).collect();
    let mut by_author: HashMap<DeviceId, Vec<usize>> = HashMap::new();
    for (i, item) in adds.iter().enumerate() {
        let a = &item.add;
        if a.group == group
            && a.epoch == epoch
            && a.device != item.author
            && !removed.contains_key(&a.device)
            && !base_ids.contains(&a.device)
        {
            by_author.entry(item.author).or_default().push(i);
        }
    }
    let mut members = base_ids;
    let mut browsers: HashSet<DeviceId> = base.iter().filter(|m| m.browser).map(|m| m.id).collect();
    let mut depth: HashMap<DeviceId, u64> = base.iter().map(|m| (m.id, 0)).collect();
    let mut heap: Heap = BinaryHeap::new();
    for m in base.iter().filter(|m| !m.browser) {
        open(m.id, 0, &mut by_author, adds, valid, &mut heap);
    }
    let mut out: Vec<usize> = Vec::new();
    while let Some(Reverse((_, _, i))) = heap.pop() {
        if out.len() >= MAX_ADDS_PER_EPOCH {
            break;
        }
        let a = &adds[i].add;
        if !members.contains(&a.device) && members.len() >= MAX_MEMBERS {
            continue;
        }
        out.push(i);
        if members.insert(a.device) {
            let d = depth[&adds[i].author] + 1;
            depth.insert(a.device, d);
            if a.browser {
                browsers.insert(a.device);
            } else {
                open(a.device, d, &mut by_author, adds, valid, &mut heap);
            }
        } else if !a.browser && browsers.remove(&a.device) {
            // A device is a browser only while every counting `Add` says so. This one does not, so
            // the device's own entries come in now.
            open(a.device, depth[&a.device], &mut by_author, adds, valid, &mut heap);
        }
    }
    out
}

/// Cuts the `added_by` of list members so that the list names at most [`MAX_LIST_ADDERS`] adders:
/// every member keeps its first `k` in the order of `GroupState::adder_rank`, with `k` as large as
/// fits, and never less than [`MAX_ADDERS`]
/// since a list has at most [`MAX_MEMBERS`] members. A member with at most `k` adders keeps all.
fn cut_adders(members: &mut [ListMember]) {
    let total = |k: usize| members.iter().map(|m| m.added_by.len().min(k)).sum::<usize>();
    let longest = members.iter().map(|m| m.added_by.len()).max().unwrap_or(0);
    if total(longest) <= MAX_LIST_ADDERS {
        return;
    }
    // `total` grows with `k`; the largest `k` that fits lies in [MAX_ADDERS, longest).
    let (mut low, mut high) = (MAX_ADDERS, longest);
    while low + 1 < high {
        let mid = (low + high) / 2;
        if total(mid) <= MAX_LIST_ADDERS { low = mid } else { high = mid }
    }
    for m in members {
        m.added_by.truncate(low);
    }
}

/// The members of one group, checked on every load and merge.
#[derive(Clone)]
pub struct GroupState {
    stored: RawState,
    view: View,
}

impl std::fmt::Debug for GroupState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroupState")
            .field("group", &self.stored.group)
            .field("epoch", &self.view.epoch)
            .field("members", &self.view.members.len())
            .field("removed", &self.view.removed.len())
            .finish()
    }
}

impl Serialize for GroupState {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.stored.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for GroupState {
    /// Every signature is checked: a `GroupState` in memory is always a checked one.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = RawState::deserialize(deserializer)?;
        GroupState::from_raw(raw).map_err(serde::de::Error::custom)
    }
}

impl GroupState {
    fn empty(group: GroupId) -> Self {
        Self {
            stored: RawState { group, lists: Vec::new(), removals: Vec::new(), adds: Vec::new(), records: Vec::new() },
            view: View::default(),
        }
    }

    /// Starts a group: the first list, signed with the recovery key, holds `first` alone.
    pub fn create(recovery: &RecoveryKey, first: &DeviceKey, name: &str, now: u64) -> Result<Self> {
        Self::create_with(recovery, first, name, None, now)
    }

    /// [`create`](Self::create) with the machine the first device is on.
    pub fn create_with(
        recovery: &RecoveryKey,
        first: &DeviceKey,
        name: &str,
        machine: Option<MachineHint>,
        now: u64,
    ) -> Result<Self> {
        let group = recovery.id();
        let name = clean_name(name);
        if name.is_empty() {
            return Err(IdentityError::Malformed("device name"));
        }
        let list = MemberList {
            group,
            epoch: 1,
            members: vec![ListMember { id: first.id(), added_by: Vec::new(), browser: false, added_at: now }],
            removed: Vec::new(),
            removed_unlisted: Vec::new(),
            recovery: Vec::new(),
            written_at: now,
        };
        let record = DeviceRecord { group, device: first.id(), name, machine, at: now };
        let mut state = Self::empty(group);
        state.take(
            RawState {
                group,
                lists: vec![Signed::sign(recovery, &list)?],
                removals: Vec::new(),
                adds: Vec::new(),
                records: vec![Signed::sign(first, &record)?],
            },
            true,
        )?;
        Ok(state)
    }

    pub fn group(&self) -> GroupId {
        self.stored.group
    }

    /// The epoch of the newest list: it grows by one with each use of the recovery code.
    pub fn epoch(&self) -> u64 {
        self.view.epoch
    }

    /// Whether a node accepts a connection or a signed entry from this device.
    pub fn admits(&self, id: &DeviceId) -> bool {
        self.view.index.contains_key(id)
    }

    /// Whether a list signed with the code removed this device. It stays removed for good.
    pub fn is_removed(&self, id: &DeviceId) -> bool {
        self.view.removed.contains_key(id)
    }

    /// The members, the devices of the list first.
    pub fn members(&self) -> Result<Vec<DeviceEntry>> {
        Ok(self.view.members.clone())
    }

    /// One member.
    pub fn member(&self, id: &DeviceId) -> Option<DeviceEntry> {
        self.view.member(id).cloned()
    }

    /// The removed devices with the time of the list that removed each (as the list says).
    pub fn removed_devices(&self) -> Vec<(DeviceId, u64)> {
        self.view.removed.iter().map(|(d, at)| (*d, *at)).collect()
    }

    /// The name of a member as the group shows it: its own record, else the name of its `Add`,
    /// else its short id.
    pub fn name_of(&self, id: &DeviceId) -> Option<String> {
        self.view.member(id).map(|d| d.name.clone())
    }

    /// The machine hint of a member: its own record, else its `Add`.
    pub fn machine_of(&self, id: &DeviceId) -> Option<MachineHint> {
        self.view.machines.get(id).copied().filter(|_| self.admits(id))
    }

    /// The member, other than those in `except`, whose machine hint is `hint`. When several are,
    /// the one added last. The pairing dialog names it when a device of the same machine joins.
    pub fn same_machine(&self, hint: &MachineHint, except: &[DeviceId]) -> Option<DeviceEntry> {
        self.view
            .members
            .iter()
            .filter(|d| !except.contains(&d.id) && self.machine_of(&d.id).as_ref() == Some(hint))
            .max_by_key(|d| d.added_at)
            .cloned()
    }

    /// The devices that leave with `targets` when they are removed: every member that no chain of
    /// adders, through every epoch the lists record, links to a root outside the targets. A root is
    /// a member none of whose adders is a member: the first device, a device the code put in, a
    /// device whose adders were removed earlier. A member that a device outside the targets added
    /// as well stays; keys that only add each other, in a chain or a cycle, leave.
    pub fn descendants(&self, targets: &[DeviceId]) -> Vec<DeviceId> {
        self.descendants_keeping(targets, &[])
    }

    /// [`descendants`](Self::descendants) where the members in `keep` stay whoever added them, and
    /// so do the devices they link to: the device a person removes from is one, since it does not
    /// remove itself, and neither do the devices it paired.
    pub fn descendants_keeping(&self, targets: &[DeviceId], keep: &[DeviceId]) -> Vec<DeviceId> {
        let targets: HashSet<DeviceId> = targets.iter().copied().collect();
        let members = &self.view.members;
        let mut children: HashMap<DeviceId, Vec<DeviceId>> = HashMap::new();
        let mut reached: HashSet<DeviceId> = HashSet::new();
        let mut queue: Vec<DeviceId> = Vec::new();
        for m in members {
            let mut root = true;
            for a in m.added_by.iter().filter(|a| self.view.index.contains_key(a)) {
                children.entry(*a).or_default().push(m.id);
                root = false;
            }
            if (root || keep.contains(&m.id)) && !targets.contains(&m.id) && reached.insert(m.id) {
                queue.push(m.id);
            }
        }
        while let Some(d) = queue.pop() {
            for c in children.get(&d).into_iter().flatten() {
                if !targets.contains(c) && reached.insert(*c) {
                    queue.push(*c);
                }
            }
        }
        members.iter().map(|m| m.id).filter(|id| !targets.contains(id) && !reached.contains(id)).collect()
    }

    /// The members added by an `Add` since the newest list.
    pub fn added_since_list(&self) -> Vec<DeviceId> {
        self.view.members.iter().filter(|m| m.since_list).map(|m| m.id).collect()
    }

    /// The member a person means by `query`: its whole id, the first characters of the id (at least
    /// four, as the panel and `taco-node group list` show eight), or its name, compared without
    /// regard to case. A query that fits several members is refused with their names and ids,
    /// so that nothing is removed by a guess.
    pub fn find_member(&self, query: &str) -> std::result::Result<DeviceEntry, String> {
        let query = query.trim();
        if query.is_empty() {
            return Err("name a device by its name or its id".to_owned());
        }
        let members = &self.view.members;
        let lower = query.to_lowercase();
        let by_id: Vec<&DeviceEntry> = if query.len() >= 4 && query.chars().all(|c| c.is_ascii_hexdigit()) {
            members.iter().filter(|d| d.id.to_hex().starts_with(&lower)).collect()
        } else {
            Vec::new()
        };
        let found: Vec<&DeviceEntry> =
            if by_id.is_empty() { members.iter().filter(|d| d.name.to_lowercase() == lower).collect() } else { by_id };
        match found.as_slice() {
            [one] => Ok((*one).clone()),
            [] => Err(format!("no device of the group is called or has the id `{query}`")),
            many => Err(format!(
                "`{query}` fits {} devices: {}; name one by its id",
                many.len(),
                many.iter().map(|d| format!("{} ({})", d.name, d.id.short())).collect::<Vec<_>>().join(", ")
            )),
        }
    }

    /// A member adds a device in the current epoch (pairing). `by` must be a member that is not a
    /// browser. Fails, and changes nothing, when the device is removed or a member already, or
    /// when the `Add` would not count (the budget of `by` or of the epoch is used up).
    pub fn add_device(&mut self, by: &DeviceKey, id: DeviceId, name: &str, now: u64) -> Result<()> {
        self.add_device_from(by, id, name, None, false, now)
    }

    /// [`add_device`](Self::add_device) with the machine the device is on and whether it joined
    /// through the browser pairing of a node.
    pub fn add_device_from(
        &mut self,
        by: &DeviceKey,
        id: DeviceId,
        name: &str,
        machine: Option<MachineHint>,
        browser: bool,
        now: u64,
    ) -> Result<()> {
        let author = self.view.member(&by.id()).ok_or(IdentityError::NotMember)?;
        if author.browser {
            return Err(IdentityError::Malformed("a browser does not add devices"));
        }
        if self.is_removed(&id) {
            return Err(IdentityError::Removed);
        }
        if self.admits(&id) {
            return Err(IdentityError::AlreadyMember);
        }
        // The held entries are the counted ones of this epoch. A further entry of a device that
        // used its budget could only push out one of its own earlier devices.
        let own = self.stored.adds.iter().filter(|s| s.signer() == by.id().as_bytes()).count();
        if own >= MAX_ADDS_PER_AUTHOR {
            return Err(IdentityError::Budget);
        }
        let add = Add {
            group: self.group(),
            epoch: self.epoch(),
            device: id,
            name: clean_name(name),
            machine,
            browser,
            at: now,
        };
        let mut next = self.clone();
        next.take(self.only(Vec::new(), vec![Signed::sign(by, &add)?], Vec::new()), true)?;
        if !next.admits(&id) {
            return Err(IdentityError::Budget);
        }
        *self = next;
        Ok(())
    }

    /// This device's own record: its name and machine. Only a member may write one, and only for
    /// itself. Returns false when nothing would change.
    pub fn describe_self(
        &mut self,
        key: &DeviceKey,
        name: &str,
        machine: Option<MachineHint>,
        now: u64,
    ) -> Result<bool> {
        let name = clean_name(name);
        if name.is_empty() {
            return Err(IdentityError::Malformed("device name"));
        }
        let me = key.id();
        if !self.admits(&me) {
            return Err(IdentityError::NotMember);
        }
        let held = self.record_of(&me);
        if held.as_ref().is_some_and(|r| r.name == name && r.machine == machine) {
            return Ok(false);
        }
        let at = now.max(held.map_or(0, |r| r.at + 1));
        let record = DeviceRecord { group: self.group(), device: me, name, machine, at };
        self.take(self.only(Vec::new(), Vec::new(), vec![Signed::sign(key, &record)?]), true)?;
        Ok(true)
    }

    /// Renames this device and keeps its machine hint. Returns false when the name is the one
    /// already shown by its own record.
    pub fn rename_self(&mut self, key: &DeviceKey, name: &str, now: u64) -> Result<bool> {
        let machine = self.record_of(&key.id()).and_then(|r| r.machine).or_else(|| self.machine_of(&key.id()));
        self.describe_self(key, name, machine, now)
    }

    /// Removes devices with the recovery key: signs the list of the next epoch with every member
    /// except `targets`, and adds `targets` to the removed devices. Fails, and changes nothing, when
    /// the key is not this group's, a target is not a member, or no member would be left.
    pub fn remove_with_code(&mut self, recovery: &RecoveryKey, targets: &[DeviceId], now: u64) -> Result<()> {
        if recovery.id() != self.group() {
            return Err(IdentityError::WrongGroup);
        }
        if targets.is_empty() || targets.iter().any(|t| !self.admits(t)) {
            return Err(IdentityError::NotMember);
        }
        // The adders a list carries are the members that stay; one that leaves or left adds no
        // chain to a root (`descendants`).
        let stays = |id: &DeviceId| self.admits(id) && !targets.contains(id);
        let rank = self.adder_rank();
        let adders = |m: &DeviceEntry| {
            let mut kept: Vec<DeviceId> = m.added_by.iter().copied().filter(|a| stays(a)).collect();
            kept.sort_by_key(|a| rank.get(a).copied().unwrap_or((true, u64::MAX, usize::MAX)));
            kept
        };
        let mut members: Vec<ListMember> = self
            .view
            .members
            .iter()
            .filter(|m| stays(&m.id))
            .map(|m| ListMember {
                id: m.id,
                added_by: adders(m),
                browser: self.browser_mark(m, &stays),
                added_at: m.added_at,
            })
            .collect();
        if members.is_empty() {
            return Err(IdentityError::Malformed("a group keeps at least one device"));
        }
        cut_adders(&mut members);
        // A removed device comes back only through a list that names it as a member, so the list
        // carries the removed devices some held list names, and the ones carried so far. A device
        // only `Add` entries brought in is removed by this list alone (`removed_unlisted`).
        let held: Vec<MemberList> =
            self.stored.lists.iter().chain(&self.stored.removals).filter_map(|s| s.peek().ok()).collect();
        let named: HashSet<DeviceId> = held.iter().flat_map(|l| l.members.iter().map(|m| m.id)).collect();
        let mut removed: BTreeSet<DeviceId> = held.iter().flat_map(|l| l.removed.iter().copied()).collect();
        removed.extend(self.view.removed.keys().copied().filter(|d| named.contains(d)));
        let mut removed_unlisted: BTreeSet<DeviceId> = BTreeSet::new();
        for t in targets {
            if named.contains(t) {
                removed.insert(*t);
            } else {
                removed_unlisted.insert(*t);
            }
        }
        if removed.len() > MAX_REMOVED {
            return Err(IdentityError::Malformed(
                "the group has removed as many listed devices as it may; create it again",
            ));
        }
        let list = MemberList {
            group: self.group(),
            epoch: self.epoch() + 1,
            members,
            removed: removed.into_iter().collect(),
            removed_unlisted: removed_unlisted.into_iter().collect(),
            recovery: Vec::new(),
            written_at: now,
        };
        self.take(self.lists_only(vec![Signed::sign(recovery, &list)?]), true)?;
        Ok(())
    }

    /// The order in which a new list names the adders of a member, so that [`cut_adders`] keeps the
    /// first: devices of the list before devices added since, then those nearer a root (fewer adders
    /// between them and a member none of whose adders is a member), then the order of the members.
    /// None of it follows from the hash of an entry, which its author can choose.
    fn adder_rank(&self) -> HashMap<DeviceId, (bool, u64, usize)> {
        let members = &self.view.members;
        let mut children: HashMap<DeviceId, Vec<DeviceId>> = HashMap::new();
        let mut depth: HashMap<DeviceId, u64> = HashMap::new();
        let mut queue: std::collections::VecDeque<DeviceId> = std::collections::VecDeque::new();
        for m in members {
            let mut root = true;
            for a in m.added_by.iter().filter(|a| self.view.index.contains_key(a)) {
                children.entry(*a).or_default().push(m.id);
                root = false;
            }
            if root {
                depth.insert(m.id, 0);
                queue.push_back(m.id);
            }
        }
        while let Some(d) = queue.pop_front() {
            let next = depth[&d] + 1;
            for c in children.get(&d).into_iter().flatten() {
                if !depth.contains_key(c) {
                    depth.insert(*c, next);
                    queue.push_back(*c);
                }
            }
        }
        members
            .iter()
            .enumerate()
            .map(|(i, m)| (m.id, (m.since_list, depth.get(&m.id).copied().unwrap_or(u64::MAX), i)))
            .collect()
    }

    /// The browser mark a new list writes for `m`. A device of the list keeps the list's mark. For a
    /// device added since, only the `Add` entries of authors that stay vote, and it is a browser when
    /// all of them say so: an author that leaves with this removal can neither make a laptop a
    /// browser nor a browser a full device. With no such entry the device keeps the mark it has.
    fn browser_mark(&self, m: &DeviceEntry, stays: &dyn Fn(&DeviceId) -> bool) -> bool {
        let mut staying =
            self.view.marks.get(&m.id).into_iter().flatten().filter(|(author, _)| stays(author)).peekable();
        if !m.since_list || staying.peek().is_none() {
            return m.browser;
        }
        staying.all(|(_, browser)| *browser)
    }

    fn record_of(&self, id: &DeviceId) -> Option<DeviceRecord> {
        self.stored.records.iter().find(|s| s.signer() == id.as_bytes()).and_then(|s| s.peek().ok())
    }

    fn only(
        &self,
        lists: Vec<Signed<MemberList>>,
        adds: Vec<Signed<Add>>,
        records: Vec<Signed<DeviceRecord>>,
    ) -> RawState {
        RawState { group: self.group(), lists, removals: Vec::new(), adds, records }
    }

    fn lists_only(&self, lists: Vec<Signed<MemberList>>) -> RawState {
        self.only(lists, Vec::new(), Vec::new())
    }

    /// Takes in another copy of the state. Returns an error and changes nothing if it belongs to
    /// another group.
    pub fn merge(&mut self, other: &GroupState) -> Result<()> {
        self.take(other.stored.clone(), true).map(|_| ())
    }

    /// Takes in a state as it came over the network or from a file, checking what it keeps.
    /// Returns whether anything changed.
    pub fn merge_bytes(&mut self, bytes: &[u8]) -> Result<bool> {
        if bytes.len() > MAX_STATE_BYTES {
            return Err(IdentityError::Malformed("group state too large"));
        }
        let raw: RawState = postcard::from_bytes(bytes).map_err(|_| IdentityError::Malformed("group state"))?;
        self.take(raw, false)
    }

    /// The lists for `refs/taco/<group>/members`.
    pub fn member_lists(&self) -> MemberLists {
        MemberLists { group: self.group(), lists: self.stored.lists.clone(), removals: self.stored.removals.clone() }
    }

    /// Takes in the lists of the remote. Returns whether anything changed.
    pub fn merge_member_lists(&mut self, lists: &MemberLists) -> Result<bool> {
        self.take(
            RawState {
                group: lists.group,
                lists: lists.lists.clone(),
                removals: lists.removals.clone(),
                adds: Vec::new(),
                records: Vec::new(),
            },
            false,
        )
    }

    /// The core of every change. Lists first, then `Add` entries, then records. When
    /// `checked` is false, every item is checked before it is kept, and the cheap checks (group,
    /// epoch, author) come before the signature. When true, the items come from a `GroupState`
    /// or were signed here.
    fn take(&mut self, incoming: RawState, checked: bool) -> Result<bool> {
        let group = self.group();
        if incoming.group != group {
            return Err(IdentityError::WrongGroup);
        }
        let before = self.to_bytes()?;

        // Lists.
        let mut held: HashSet<[u8; 32]> =
            self.stored.lists.iter().chain(&self.stored.removals).map(Signed::hash).collect();
        for signed in incoming.lists.iter().chain(&incoming.removals).take(MAX_LISTS_PER_EPOCH + MAX_REMOVAL_LISTS) {
            let hash = signed.hash();
            if held.contains(&hash) || signed.signer() != group.as_bytes() {
                continue;
            }
            let Ok(body) = signed.peek() else { continue };
            // The code never signs a list beyond the limits, so one that is comes from nowhere.
            if body.group != group
                || body.members.is_empty()
                || body.members.len() + body.removed_unlisted.len() > MAX_MEMBERS
                || body.members.iter().map(|m| m.added_by.len()).sum::<usize>() > MAX_LIST_ADDERS
                || body.removed.len() > MAX_REMOVED
            {
                continue;
            }
            let top = self.view.epoch;
            let new_removal = body.all_removed().any(|d| !self.view.removed.contains_key(d));
            // Of the lists of the top epoch the lowest hashes stay, whatever order they come in.
            let fits = body.epoch > top
                || (body.epoch == top
                    && (self.stored.lists.len() < MAX_LISTS_PER_EPOCH
                        || self.stored.lists.iter().any(|held| held.hash() > hash)));
            if !fits && !new_removal {
                continue;
            }
            if !checked && signed.verify_from(group.as_bytes()).is_err() {
                continue;
            }
            held.insert(hash);
            if body.epoch > top {
                let old = std::mem::take(&mut self.stored.lists);
                self.stored.removals.extend(old);
                self.stored.lists.push(signed.clone());
                self.stored.adds.clear();
            } else if fits {
                self.stored.lists.push(signed.clone());
            } else {
                self.stored.removals.push(signed.clone());
            }
            self.normalize_lists();
            self.view = View::compute(&self.stored);
        }

        // `Add` entries. The cheap checks here; the signature of an entry is checked when its
        // author becomes a member (`count_adds`), so an entry whose author an entry of the same message
        // adds is checked after that one, and an entry whose author never becomes a member is not
        // checked at all. One computation for the whole message.
        let held_adds: HashSet<[u8; 32]> = self.stored.adds.iter().map(Signed::hash).collect();
        let mut seen: HashSet<[u8; 32]> = HashSet::new();
        let mut unchecked: HashSet<[u8; 32]> = HashSet::new();
        for s in incoming.adds.into_iter().take(MAX_INCOMING_ADDS) {
            let hash = s.hash();
            if held_adds.contains(&hash) || !seen.insert(hash) {
                continue;
            }
            let cheap = s.peek().is_ok_and(|a| {
                a.group == group
                    && a.epoch == self.view.epoch
                    && !self.view.removed.contains_key(&a.device)
                    && a.device.as_bytes() != s.signer()
                    && a.name.len() <= 4 * MAX_NAME_CHARS
                    && clean_name(&a.name) == a.name
            });
            if !cheap {
                continue;
            }
            if !checked {
                unchecked.insert(hash);
            }
            self.stored.adds.push(s);
        }
        if self.stored.adds.len() > held_adds.len() {
            self.view = View::compute_checking(&self.stored, &unchecked);
            let counted = &self.view.counted;
            self.stored.adds.retain(|s| counted.contains(&s.hash()));
        }
        self.stored.adds.sort_by_key(Signed::hash);

        // Records: one per member, signed by the member, newer than the one held.
        for signed in incoming.records.into_iter().take(MAX_MEMBERS) {
            let Ok(record) = signed.peek() else { continue };
            if record.group != group
                || record.device.as_bytes() != signed.signer()
                || !self.admits(&record.device)
                || record.name.is_empty()
                || clean_name(&record.name) != record.name
                || self.record_of(&record.device).is_some_and(|held| record.at <= held.at)
            {
                continue;
            }
            if !checked && signed.verify().is_err() {
                continue;
            }
            self.stored.records.retain(|s| s.signer() != signed.signer());
            self.stored.records.push(signed);
        }
        let view = View::compute(&self.stored);
        self.stored.records.retain(|s| DeviceId::from_bytes(*s.signer()).is_ok_and(|d| view.index.contains_key(&d)));
        self.stored.records.sort_by_key(|s| *s.signer());
        self.view = View::compute(&self.stored);
        Ok(self.to_bytes()? != before)
    }

    /// Lists of the highest epoch by hash; lower lists only while they remove a device that no
    /// list held before them removes, newest first, at most [`MAX_REMOVAL_LISTS`].
    fn normalize_lists(&mut self) {
        self.stored.lists.sort_by_key(Signed::hash);
        let top = self.stored.lists.first().and_then(|s| s.peek().ok()).map_or(0, |l| l.epoch);
        // Lists of the top epoch that did not fit go to the removals as well.
        let mut lists = std::mem::take(&mut self.stored.lists);
        let extra: Vec<Signed<MemberList>> = lists.iter().skip(MAX_LISTS_PER_EPOCH).cloned().collect();
        lists.truncate(MAX_LISTS_PER_EPOCH);
        self.stored.lists = lists;
        let mut covered: HashSet<DeviceId> = self
            .stored
            .lists
            .iter()
            .filter_map(|s| s.peek().ok())
            .flat_map(|l| l.all_removed().copied().collect::<Vec<_>>())
            .collect();
        let mut candidates: Vec<(u64, [u8; 32], Signed<MemberList>, MemberList)> = self
            .stored
            .removals
            .drain(..)
            .chain(extra)
            .filter_map(|s| {
                let body = s.peek().ok()?;
                (body.epoch <= top).then(|| (body.epoch, s.hash(), s, body))
            })
            .collect();
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        candidates.dedup_by(|a, b| a.1 == b.1);
        for (_, _, signed, body) in candidates {
            if self.stored.removals.len() >= MAX_REMOVAL_LISTS {
                break;
            }
            if body.all_removed().any(|d| !covered.contains(d)) {
                covered.extend(body.all_removed().copied());
                self.stored.removals.push(signed);
            }
        }
    }

    /// Verifies a signed message and that its sender is a member.
    pub fn open_message(&self, signed: &Signed<Message>) -> Result<(DeviceId, Message)> {
        let message = signed.verify()?;
        let sender = DeviceId::from_bytes(*signed.signer())?;
        if !self.admits(&sender) {
            return Err(if self.is_removed(&sender) { IdentityError::Removed } else { IdentityError::NotMember });
        }
        Ok((sender, message))
    }

    /// Verifies any document signed by a member.
    pub fn open_from_member<T: Document>(&self, signed: &Signed<T>) -> Result<(DeviceId, T)> {
        let document = signed.verify()?;
        let sender = DeviceId::from_bytes(*signed.signer())?;
        if !self.admits(&sender) {
            return Err(IdentityError::NotMember);
        }
        Ok((sender, document))
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        postcard::to_stdvec(&self.stored).map_err(|e| IdentityError::Encoding(e.to_string()))
    }

    /// Decodes and checks. A state that is too large, that does not decode (also one of an earlier
    /// format) or that has no authentic list is refused.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_STATE_BYTES {
            return Err(IdentityError::Malformed("group state too large"));
        }
        let raw: RawState = postcard::from_bytes(bytes).map_err(|_| IdentityError::Malformed("group state"))?;
        Self::from_raw(raw)
    }

    fn from_raw(raw: RawState) -> Result<Self> {
        let mut state = Self::empty(raw.group);
        state.take(raw, false)?;
        if state.view.members.is_empty() {
            return Err(IdentityError::Malformed("group state without an authentic member list"));
        }
        Ok(state)
    }

    /// The state as it travels, for tests that build what an attacker would send.
    pub fn raw(&self) -> RawState {
        self.stored.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signed::work::{self, Work};

    struct Setup {
        code: RecoveryKey,
        a: DeviceKey,
        b: DeviceKey,
        state: GroupState,
    }

    fn setup() -> Setup {
        let code = RecoveryKey::generate();
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let mut state = GroupState::create(&code, &a, "desktop", 100).unwrap();
        state.add_device(&a, b.id(), "tablet", 200).unwrap();
        Setup { code, a, b, state }
    }

    #[test]
    fn members_are_admitted_and_strangers_are_not() {
        let s = setup();
        assert!(s.state.admits(&s.a.id()));
        assert!(s.state.admits(&s.b.id()));
        assert!(!s.state.admits(&DeviceKey::generate().id()));
        assert_eq!(s.state.epoch(), 1);
        assert_eq!(s.state.group(), s.code.id());
        assert_eq!(s.state.name_of(&s.b.id()).as_deref(), Some("tablet"));
        assert_eq!(s.state.member(&s.b.id()).unwrap().added_by, vec![s.a.id()]);
    }

    #[test]
    fn a_member_adds_and_a_stranger_does_not() {
        let mut s = setup();
        let c = DeviceKey::generate();
        // The device added by an `Add` adds a further one.
        s.state.add_device(&s.b, c.id(), "laptop", 300).unwrap();
        assert!(s.state.admits(&c.id()));
        let stranger = DeviceKey::generate();
        assert!(matches!(
            s.state.add_device(&stranger, DeviceKey::generate().id(), "x", 1),
            Err(IdentityError::NotMember)
        ));
        assert!(matches!(s.state.add_device(&s.a, c.id(), "again", 1), Err(IdentityError::AlreadyMember)));
    }

    #[test]
    fn only_the_code_removes_and_the_removed_stay_out() {
        let mut s = setup();
        s.state.remove_with_code(&s.code, &[s.b.id()], 400).unwrap();
        assert!(!s.state.admits(&s.b.id()));
        assert!(s.state.is_removed(&s.b.id()));
        assert_eq!(s.state.epoch(), 2);
        assert_eq!(s.state.removed_devices(), vec![(s.b.id(), 400)]);
        assert!(matches!(s.state.add_device(&s.a, s.b.id(), "tablet", 500), Err(IdentityError::Removed)));
        // A code of another group signs nothing here.
        let mut t = setup();
        assert!(matches!(t.state.remove_with_code(&s.code, &[t.b.id()], 1), Err(IdentityError::WrongGroup)));
        // Nobody removes the last device.
        assert!(s.state.remove_with_code(&s.code, &[s.a.id()], 500).is_err());
    }

    #[test]
    fn merge_and_bytes_round_trip() {
        let s = setup();
        let mut other = GroupState::from_bytes(&s.state.to_bytes().unwrap()).unwrap();
        assert!(other.admits(&s.b.id()));
        let c = DeviceKey::generate();
        let mut more = s.state.clone();
        more.add_device(&s.a, c.id(), "laptop", 300).unwrap();
        assert!(other.merge_bytes(&more.to_bytes().unwrap()).unwrap());
        assert!(other.admits(&c.id()));
        assert!(!other.merge_bytes(&more.to_bytes().unwrap()).unwrap(), "merging twice changes nothing");
        // A flipped bit breaks a signature or the encoding: it admits nobody new.
        for at in 0..s.state.to_bytes().unwrap().len() {
            let mut bytes = s.state.to_bytes().unwrap();
            bytes[at] ^= 0x01;
            if let Ok(g) = GroupState::from_bytes(&bytes) {
                assert!(g.members().unwrap().iter().all(|m| s.state.admits(&m.id)), "byte {at}");
            }
        }
    }

    #[test]
    fn merge_refuses_another_group() {
        let s = setup();
        let other = GroupState::create(&RecoveryKey::generate(), &s.a, "x", 1).unwrap();
        let mut mine = s.state.clone();
        assert!(matches!(mine.merge(&other), Err(IdentityError::WrongGroup)));
    }

    #[test]
    fn a_device_renames_itself_and_nobody_else() {
        let s = setup();
        let mut at_b = s.state.clone();
        assert!(at_b.rename_self(&s.b, "  Fake Tab S9 ", 300).unwrap());
        assert!(!at_b.rename_self(&s.b, "Fake Tab S9", 301).unwrap());
        let mut at_a = s.state.clone();
        at_a.merge(&at_b).unwrap();
        assert_eq!(at_a.name_of(&s.b.id()).as_deref(), Some("Fake Tab S9"));
        // A record for `a` signed by `b` is not taken.
        let forged =
            DeviceRecord { group: s.state.group(), device: s.a.id(), name: "mine".into(), machine: None, at: 999 };
        let mut raw = s.state.raw();
        raw.records.push(Signed::sign(&s.b, &forged).unwrap());
        let mut fresh = s.state.clone();
        fresh.merge_bytes(&raw.to_bytes().unwrap()).unwrap();
        assert_eq!(fresh.name_of(&s.a.id()).as_deref(), Some("desktop"));
    }

    #[test]
    fn a_member_is_found_by_id_prefix_or_name_and_a_guess_is_refused() {
        let mut s = setup();
        assert_eq!(s.state.find_member(&s.b.id().short()).unwrap().id, s.b.id());
        assert_eq!(s.state.find_member(" Tablet ").unwrap().id, s.b.id());
        assert!(s.state.find_member("phone").is_err());
        let twin = DeviceKey::generate();
        s.state.add_device(&s.a, twin.id(), "tablet", 250).unwrap();
        assert!(s.state.find_member("tablet").unwrap_err().contains("fits 2 devices"));
    }

    #[test]
    fn messages_from_members_open_and_others_do_not() {
        let mut s = setup();
        let msg = Message { sent_at: 1, body: b"hi".to_vec() };
        let signed = Signed::sign(&s.b, &msg).unwrap();
        assert_eq!(s.state.open_message(&signed).unwrap().0, s.b.id());
        let stranger = Signed::sign(&DeviceKey::generate(), &msg).unwrap();
        assert!(matches!(s.state.open_message(&stranger), Err(IdentityError::NotMember)));
        s.state.remove_with_code(&s.code, &[s.b.id()], 500).unwrap();
        assert!(matches!(s.state.open_message(&signed), Err(IdentityError::Removed)));
    }

    #[test]
    fn the_machine_hint_finds_the_member_on_the_same_machine() {
        let s = setup();
        let mut state = s.state.clone();
        let hint = MachineHint::derive(&state.group(), "fake-tablet-id").unwrap();
        state.describe_self(&s.b, "tablet", Some(hint), 300).unwrap();
        assert_eq!(state.machine_of(&s.b.id()), Some(hint));
        assert_eq!(state.same_machine(&hint, &[]).map(|d| d.id), Some(s.b.id()));
        assert!(state.same_machine(&hint, &[s.b.id()]).is_none());
        // A rename keeps the hint.
        state.rename_self(&s.b, "tablet 2", 301).unwrap();
        assert_eq!(state.machine_of(&s.b.id()), Some(hint));
    }

    /// Review 2, point 11: a list over the total of adders cuts the longest `added_by` first, keeps
    /// the first adders of each, and leaves a member with few adders as it is.
    #[test]
    fn a_list_cuts_the_longest_adders_first() {
        // Ids from a small pool: the cut looks at counts and order only.
        let pool: Vec<DeviceId> = (0..16).map(|_| DeviceKey::generate().id()).collect();
        let member = |n: usize, adders: usize| ListMember {
            id: pool[n % 16],
            added_by: (0..adders).map(|a| pool[(n + a) % 16]).collect(),
            browser: false,
            added_at: 0,
        };
        let mut few: Vec<ListMember> = (0..10).map(|n| member(n, 3)).collect();
        let before = few.clone();
        cut_adders(&mut few);
        assert_eq!(few, before);

        let mut many: Vec<ListMember> = (0..MAX_MEMBERS - 1).map(|n| member(n, 2)).collect();
        many.push(member(7, MAX_LIST_ADDERS));
        let first = many.last().unwrap().added_by[..10].to_vec();
        cut_adders(&mut many);
        let total: usize = many.iter().map(|m| m.added_by.len()).sum();
        assert!(total <= MAX_LIST_ADDERS, "{total}");
        assert!(many[..MAX_MEMBERS - 1].iter().all(|m| m.added_by.len() == 2), "the short ones stay");
        let long = &many.last().unwrap().added_by;
        assert_eq!(long.len(), MAX_LIST_ADDERS - 2 * (MAX_MEMBERS - 1));
        assert_eq!(long[..10], first[..]);
    }

    #[test]
    fn a_state_of_the_earlier_format_is_refused() {
        assert!(GroupState::from_bytes(&[1, 2, 3, 4]).is_err());
        assert!(GroupState::from_bytes(&vec![0u8; MAX_STATE_BYTES + 1]).is_err());
    }

    /// Review point 4 of PR 132: R adds K1, K1 adds K2, and so on. Takes a chain of `links` such entries in, loads
    /// the state and takes one more entry in, and answers what each step cost. The node does all three under the
    /// write lock that `admits()` waits for.
    fn work_for_a_chain(links: usize) -> [(&'static str, Work); 3] {
        let code = RecoveryKey::generate();
        let a = DeviceKey::generate();
        let mut state = GroupState::create(&code, &a, "desktop", 100).unwrap();
        let r = DeviceKey::generate();
        state.add_device(&a, r.id(), "stolen laptop", 200).unwrap();
        let (group, epoch) = (state.group(), state.epoch());
        let entry = |by: &DeviceKey, device: DeviceId| {
            let add = Add { group, epoch, device, name: "k".into(), machine: None, browser: false, at: u64::MAX };
            Signed::sign(by, &add).unwrap()
        };
        let message = |adds: Vec<Signed<Add>>| {
            RawState { group, lists: Vec::new(), removals: Vec::new(), adds, records: Vec::new() }.to_bytes().unwrap()
        };
        let keys: Vec<DeviceKey> = (0..links).map(|_| DeviceKey::generate()).collect();
        let authors = std::iter::once(&r).chain(&keys);
        let mut chain: Vec<Signed<Add>> = authors.zip(&keys).map(|(by, k)| entry(by, k.id())).collect();
        // In reverse, so that each entry waits for the one before it.
        chain.reverse();
        let chain = message(chain);

        let (changed, merge) = work::of(|| state.merge_bytes(&chain).unwrap());
        assert!(changed);
        assert_eq!(state.members().unwrap().len(), 2 + links);
        assert!(state.admits(&keys.last().unwrap().id()), "the whole chain counts");
        assert_eq!(merge.signatures, links, "each entry of the message is checked once");

        let saved = state.to_bytes().unwrap();
        let (loaded, load) = work::of(|| GroupState::from_bytes(&saved).unwrap());
        let held = state.stored.lists.len() + state.stored.adds.len() + state.stored.records.len();
        assert_eq!(load.signatures, held, "each document of the state is checked once");

        let mut loaded = loaded;
        let late = message(vec![entry(&a, DeviceKey::generate().id())]);
        let (changed, one_more) = work::of(|| loaded.merge_bytes(&late).unwrap());
        assert!(changed);
        assert_eq!(one_more.signatures, 1, "the entries held are not checked again");
        [("merge", merge), ("load", load), ("one more", one_more)]
    }

    #[test]
    fn a_chain_of_adds_as_long_as_the_epoch_allows_costs_each_entry_no_more_than_a_short_one() {
        // The first entry of the epoch brought R in.
        let long = MAX_ADDS_PER_EPOCH - 1;
        let short = long / 4;
        for ((step, few), (_, many)) in work_for_a_chain(short).into_iter().zip(work_for_a_chain(long)) {
            eprintln!("{step}: {short} links {few:?}, {long} links {many:?}");
            // Sorting reads an entry a little more often in a long chain, by the logarithm of the length. Computing the
            // members again for every link, as before the fix, reads each entry four times as often in a chain four
            // times as long. Twice as often lies between the two. Work that reads no `Signed`, such as a scan of the
            // decoded entries, is not counted.
            assert!(many.reads * short < 2 * few.reads * long, "{step}: {few:?} for {short}, {many:?} for {long}");
        }
    }
}
