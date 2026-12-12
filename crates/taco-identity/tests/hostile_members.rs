//! The attacks of the security review of the recovery-code model (PR 132) as tests: what a stolen
//! member device R can do with entries it signs itself. Each test plays the attack and checks that
//! the state still loads and that the code still removes R. All keys are made here; nothing touches
//! the network.

use taco_identity::{
    Add, DeviceId, DeviceKey, DeviceRecord, GroupState, ListMember, MAX_ADDERS, MAX_ADDS_PER_AUTHOR,
    MAX_ADDS_PER_EPOCH, MAX_LIST_ADDERS, MAX_LISTS_PER_EPOCH, MAX_MEMBERS, MAX_NAME_CHARS, MAX_REMOVAL_LISTS,
    MAX_REMOVED, MAX_STATE_BYTES, MachineHint, MemberList, MemberLists, RawState, RecoveryKey, Signed,
};

fn group() -> (RecoveryKey, DeviceKey, GroupState) {
    let code = RecoveryKey::generate();
    let a = DeviceKey::generate();
    let state = GroupState::create(&code, &a, "desktop", 100).unwrap();
    (code, a, state)
}

fn add(state: &mut GroupState, by: &DeviceKey, name: &str) -> DeviceKey {
    let key = DeviceKey::generate();
    state.add_device(by, key.id(), name, 200).unwrap();
    key
}

fn signed_add(state: &GroupState, by: &DeviceKey, device: DeviceId, name: &str) -> Signed<Add> {
    let add = Add {
        group: state.group(),
        epoch: state.epoch(),
        device,
        name: name.to_owned(),
        machine: Some(MachineHint::from_bytes([7; 32])),
        browser: false,
        at: u64::MAX,
    };
    Signed::sign(by, &add).unwrap()
}

fn signed_record(state: &GroupState, key: &DeviceKey, name: &str) -> Signed<DeviceRecord> {
    let record = DeviceRecord {
        group: state.group(),
        device: key.id(),
        name: name.to_owned(),
        machine: Some(MachineHint::from_bytes([9; 32])),
        at: u64::MAX,
    };
    Signed::sign(key, &record).unwrap()
}

fn raw(state: &GroupState, adds: Vec<Signed<Add>>, records: Vec<Signed<DeviceRecord>>) -> Vec<u8> {
    RawState { group: state.group(), lists: Vec::new(), removals: Vec::new(), adds, records }.to_bytes().unwrap()
}

/// The state loads from its own bytes, and the code removes `targets` from the loaded copy, which
/// loads again.
fn loads_and_removes(state: &GroupState, code: &RecoveryKey, targets: &[DeviceId]) {
    let bytes = state.to_bytes().unwrap();
    assert!(bytes.len() <= MAX_STATE_BYTES, "{} bytes", bytes.len());
    let mut loaded = GroupState::from_bytes(&bytes).expect("the state loads");
    loaded.remove_with_code(code, targets, 1_000).expect("the code removes");
    for t in targets {
        assert!(!loaded.admits(t));
    }
    let again = GroupState::from_bytes(&loaded.to_bytes().unwrap()).expect("the state after the removal loads");
    assert_eq!(again.epoch(), state.epoch() + 1);
}

/// Review point 1: two `Add` entries with names of about 480 KiB each, sent in two messages that
/// each fit the limit. They are dropped: a name the group would not keep as it is makes the entry
/// invalid.
#[test]
fn adds_with_long_names_are_dropped_and_the_state_still_loads() {
    let (code, a, mut state) = group();
    let r = add(&mut state, &a, "stolen laptop");
    let long = "x".repeat(480 * 1024);
    for _ in 0..2 {
        let entry = signed_add(&state, &r, DeviceKey::generate().id(), &long);
        let bytes = raw(&state, vec![entry], Vec::new());
        assert!(bytes.len() <= MAX_STATE_BYTES);
        assert!(!state.merge_bytes(&bytes).unwrap(), "a long name is not kept");
    }
    // A name with a control character or surrounding space is not the name the group keeps either.
    for name in ["tab\tname", " padded ", &"y".repeat(MAX_NAME_CHARS + 1)] {
        let entry = signed_add(&state, &r, DeviceKey::generate().id(), name);
        assert!(!state.merge_bytes(&raw(&state, vec![entry], Vec::new())).unwrap(), "{name:?}");
    }
    assert_eq!(state.members().unwrap().len(), 2);
    loads_and_removes(&state, &code, &[r.id()]);
}

/// Review point 1: R fills the epoch: 1024 counting `Add` entries and a record for every member,
/// every name 64 characters of four bytes each, every machine hint set, every time the largest.
/// The state still loads and the code removes R with everything it brought in.
#[test]
fn a_full_epoch_of_the_longest_entries_still_loads_and_is_removed() {
    let (code, a, mut state) = group();
    let r = add(&mut state, &a, "stolen laptop");
    let name: String = "\u{1F600}".repeat(MAX_NAME_CHARS);
    assert_eq!(name.len(), 4 * MAX_NAME_CHARS);

    let first: Vec<DeviceKey> = (0..MAX_ADDS_PER_AUTHOR).map(|_| DeviceKey::generate()).collect();
    let adds: Vec<Signed<Add>> = first.iter().map(|k| signed_add(&state, &r, k.id(), &name)).collect();
    assert!(state.merge_bytes(&raw(&state, adds, Vec::new())).unwrap());
    let mut keys: Vec<DeviceKey> = Vec::new();
    for k in &first {
        let children: Vec<DeviceKey> = (0..MAX_ADDS_PER_AUTHOR).map(|_| DeviceKey::generate()).collect();
        let adds = children.iter().map(|c| signed_add(&state, k, c.id(), &name)).collect();
        state.merge_bytes(&raw(&state, adds, Vec::new())).unwrap();
        keys.extend(children);
    }
    keys.extend(first);
    let r_id = r.id();
    keys.push(r);
    // Records in parts that each fit the limit.
    let members: Vec<&DeviceKey> = keys.iter().filter(|k| state.admits(&k.id())).collect();
    assert!(members.len() >= MAX_ADDS_PER_EPOCH);
    for part in members.chunks(256) {
        let records = part.iter().map(|k| signed_record(&state, k, &name)).collect();
        state.merge_bytes(&raw(&state, Vec::new(), records)).unwrap();
    }
    assert_eq!(state.name_of(&r_id).unwrap(), name);

    let mut targets = state.descendants(&[r_id]);
    targets.push(r_id);
    assert_eq!(targets.len(), state.members().unwrap().len() - 1, "everything but A leaves with R");
    loads_and_removes(&state, &code, &targets);
}

/// Review point 2: R adds K1, K1 adds K2, and K2 adds K1 as well, so each of R's keys has an adder
/// outside R. The code removes another device and the person leaves the devices added since the
/// list as they are; the list carries the cycle. Removing R still ticks K1 and K2, since no device
/// outside the targets reaches them, and leaves the devices an honest member added.
#[test]
fn keys_that_add_each_other_in_a_cycle_are_ticked_with_the_thief() {
    let (code, a, mut state) = group();
    let r = add(&mut state, &a, "stolen laptop");
    let x = add(&mut state, &a, "old phone");
    let k1 = add(&mut state, &r, "k1");
    let k2 = add(&mut state, &k1, "k2");
    let back = signed_add(&state, &k2, k1.id(), "k1");
    assert!(state.merge_bytes(&raw(&state, vec![back], Vec::new())).unwrap());
    let mut adders = state.member(&k1.id()).unwrap().added_by;
    adders.sort();
    let mut expected = vec![r.id(), k2.id()];
    expected.sort();
    assert_eq!(adders, expected);
    let honest = add(&mut state, &a, "tablet");
    let shared = add(&mut state, &k1, "shared");
    let also = signed_add(&state, &a, shared.id(), "shared");
    assert!(state.merge_bytes(&raw(&state, vec![also], Vec::new())).unwrap());

    let ticked = |state: &GroupState| {
        let mut t = state.descendants(&[r.id()]);
        t.sort();
        t
    };
    let mut cycle = vec![k1.id(), k2.id()];
    cycle.sort();
    assert_eq!(ticked(&state), cycle);

    // The code removes X alone; K1 and K2 pass into the list of epoch 2 with their adders.
    state.remove_with_code(&code, &[x.id()], 300).unwrap();
    assert_eq!(state.epoch(), 2);
    assert!(state.admits(&k1.id()) && state.admits(&k2.id()));
    assert_eq!(ticked(&state), cycle);

    let mut targets = ticked(&state);
    targets.push(r.id());
    state.remove_with_code(&code, &targets, 400).unwrap();
    for gone in [&r, &k1, &k2] {
        assert!(!state.admits(&gone.id()));
    }
    for stays in [&a, &honest, &shared] {
        assert!(state.admits(&stays.id()));
    }
}

/// Review point 2: a member whose adders were all removed earlier, and kept by the person then, is
/// not ticked with an unrelated device.
#[test]
fn a_member_whose_adders_are_gone_is_not_ticked() {
    let (code, a, mut state) = group();
    let b = add(&mut state, &a, "laptop");
    let c = add(&mut state, &b, "phone");
    let other = add(&mut state, &a, "tablet");
    state.remove_with_code(&code, &[b.id()], 300).unwrap();
    assert!(state.admits(&c.id()));
    assert!(state.descendants(&[other.id()]).is_empty());
}

fn browser_add(state: &GroupState, by: &DeviceKey, device: DeviceId, browser: bool) -> Signed<Add> {
    let add =
        Add { group: state.group(), epoch: state.epoch(), device, name: "x".into(), machine: None, browser, at: 1 };
    Signed::sign(by, &add).unwrap()
}

/// Review point 3: R signs an `Add` with `browser: true` for a laptop an honest member paired, once
/// in the same round as the honest `Add` and once a round earlier. The laptop stays a full device
/// and the devices it pairs count. A device that only browser pairings added stays a browser.
#[test]
fn an_add_by_the_thief_does_not_make_a_laptop_a_browser() {
    let (code, a, mut state) = group();
    let r = add(&mut state, &a, "stolen laptop");

    // Same round: A and R are both in the first round.
    let laptop = DeviceKey::generate();
    let honest = browser_add(&state, &a, laptop.id(), false);
    let forged = browser_add(&state, &r, laptop.id(), true);
    state.merge_bytes(&raw(&state, vec![forged, honest], Vec::new())).unwrap();
    assert!(!state.member(&laptop.id()).unwrap().browser);
    let phone = add(&mut state, &laptop, "phone");
    assert!(state.admits(&phone.id()));

    // R a round earlier than the honest adder: the code removes another device, so R is a device of
    // the list; N joins in round 1 and pairs L in round 2; R adds L in round 1, so L's first round
    // is R's.
    let x = add(&mut state, &a, "old phone");
    state.remove_with_code(&code, &[x.id()], 300).unwrap();
    let n = add(&mut state, &a, "node");
    let l = DeviceKey::generate();
    let child = DeviceKey::generate();
    let entries = vec![
        browser_add(&state, &n, l.id(), false),
        browser_add(&state, &r, l.id(), true),
        browser_add(&state, &l, child.id(), false),
    ];
    let mut fresh = GroupState::from_bytes(&state.to_bytes().unwrap()).unwrap();
    fresh.merge_bytes(&raw(&state, entries, Vec::new())).unwrap();
    assert!(!fresh.member(&l.id()).unwrap().browser);
    assert!(fresh.admits(&child.id()), "the device L paired counts");
    let again = GroupState::from_bytes(&fresh.to_bytes().unwrap()).unwrap();
    assert!(again.admits(&child.id()) && !again.member(&l.id()).unwrap().browser);

    // A browser pairing alone makes a browser, and its `Add` entries do not count.
    let web = DeviceKey::generate();
    state.merge_bytes(&raw(&state, vec![browser_add(&state, &n, web.id(), true)], Vec::new())).unwrap();
    assert!(state.member(&web.id()).unwrap().browser);
    let by_web = DeviceKey::generate();
    state.merge_bytes(&raw(&state, vec![browser_add(&state, &web, by_web.id(), false)], Vec::new())).unwrap();
    assert!(!state.admits(&by_web.id()));
}

/// Review 2, point 14: a node N pairs a browser B; R signs `Add(B)` without the browser mark. Until
/// the code is used B counts as a full device (every counting `Add` has to say browser). The list
/// that removes R takes the marks of the devices that stay only, so it writes B as a browser.
#[test]
fn the_thief_cannot_make_a_browser_a_full_device_in_the_list() {
    let (code, a, mut state) = group();
    let r = add(&mut state, &a, "stolen laptop");
    let n = add(&mut state, &a, "node");
    let b = DeviceKey::generate();
    state.add_device_from(&n, b.id(), "web", None, true, 200).unwrap();
    assert!(state.member(&b.id()).unwrap().browser);
    state.merge_bytes(&raw(&state, vec![browser_add(&state, &r, b.id(), false)], Vec::new())).unwrap();
    assert!(!state.member(&b.id()).unwrap().browser, "in the epoch, R's entry clears the mark");

    // While R is kept, its entry is a member's like any other and the list writes what the group shows.
    let mut kept = state.clone();
    let x = add(&mut kept, &a, "old phone");
    kept.remove_with_code(&code, &[x.id()], 300).unwrap();
    assert!(!kept.member(&b.id()).unwrap().browser);

    let mut targets = state.descendants(&[r.id()]);
    targets.push(r.id());
    state.remove_with_code(&code, &targets, 300).unwrap();
    assert!(state.member(&b.id()).unwrap().browser, "the list takes N's mark, not R's");
    let by_b = DeviceKey::generate();
    state.merge_bytes(&raw(&state, vec![browser_add(&state, &b, by_b.id(), false)], Vec::new())).unwrap();
    assert!(!state.admits(&by_b.id()), "a browser adds nobody");
}

/// Review 3, point 15: the list of epoch 2 holds A, an honest H, R, 1023 keys R added and other
/// devices, 8172 adders in all. H pairs a phone P; all 1023 keys sign `Add(P)` with hashes ground
/// below H's. The next list has more than 8192 adders to write and cuts P to its first ones. Before
/// the fix they were the first by hash, R's keys: H was cut, and P left with R as "added only by" it.
#[test]
fn cutting_the_adders_keeps_the_honest_one_whatever_the_hashes() {
    let code = RecoveryKey::generate();
    let a = DeviceKey::generate();
    let mut state = GroupState::create(&code, &a, "desktop", 100).unwrap();
    let (h, r) = (DeviceKey::generate(), DeviceKey::generate());
    let keys: Vec<DeviceKey> = (0..MAX_ADDS_PER_EPOCH - 1).map(|_| DeviceKey::generate()).collect();
    let others: Vec<DeviceId> = (0..MAX_MEMBERS - 1 - 1026).map(|_| DeviceKey::generate().id()).collect();
    let member = |id: DeviceId, added_by: Vec<DeviceId>| ListMember { id, added_by, browser: false, added_at: 100 };
    let mut members = vec![member(a.id(), vec![]), member(h.id(), vec![a.id()]), member(r.id(), vec![a.id()])];
    members.extend(keys.iter().map(|k| member(k.id(), vec![r.id()])));
    let seven: Vec<DeviceId> = [a.id(), h.id(), r.id()].into_iter().chain(keys[..4].iter().map(|k| k.id())).collect();
    members.extend(others.iter().map(|o| member(*o, seven.clone())));
    let total: usize = members.iter().map(|m| m.added_by.len()).sum();
    assert!(total <= MAX_LIST_ADDERS && total + MAX_ADDS_PER_EPOCH > MAX_LIST_ADDERS, "{total}");
    let list = MemberList {
        group: code.id(),
        epoch: 2,
        members,
        removed: Vec::new(),
        removed_unlisted: Vec::new(),
        recovery: Vec::new(),
        written_at: 200,
    };
    let lists =
        MemberLists { group: code.id(), lists: vec![Signed::sign(&code, &list).unwrap()], removals: Vec::new() };
    assert!(state.merge_member_lists(&lists).unwrap());
    assert_eq!(state.members().unwrap().len(), MAX_MEMBERS - 1);

    let p = DeviceKey::generate().id();
    let honest = ground_add(&state, &h, p, false, |hash| hash[0] >= 0xf0);
    let below = honest.hash();
    let mut entries: Vec<Signed<Add>> =
        keys.iter().map(|k| ground_add(&state, k, p, false, |hash| *hash < below)).collect();
    entries.push(honest);
    assert!(state.merge_bytes(&raw(&state, entries, Vec::new())).unwrap());
    assert_eq!(state.member(&p).unwrap().added_by.len(), MAX_ADDS_PER_EPOCH, "every entry counts");

    state.remove_with_code(&code, &[others[0]], 300).unwrap();
    let kept = state.member(&p).unwrap().added_by;
    assert!(kept.len() < MAX_ADDS_PER_EPOCH, "the list cut P's adders: {}", kept.len());
    assert!(kept.contains(&h.id()), "H stays an adder of P");
    assert!(!state.descendants(&[r.id()]).contains(&p), "P does not leave with R");
}

/// R adds 32 keys and each key adds 31 devices, in one message: the epoch is full. Returns R and
/// every device that leaves with it.
fn flood(state: &mut GroupState, a: &DeviceKey) -> (DeviceKey, Vec<DeviceId>) {
    let r = add(state, a, "stolen laptop");
    let keys: Vec<DeviceKey> = (0..MAX_ADDS_PER_AUTHOR).map(|_| DeviceKey::generate()).collect();
    let mut entries: Vec<Signed<Add>> = keys.iter().map(|k| signed_add(state, &r, k.id(), "k")).collect();
    for k in &keys {
        entries.extend((1..MAX_ADDS_PER_AUTHOR).map(|_| signed_add(state, k, DeviceKey::generate().id(), "k")));
    }
    state.merge_bytes(&raw(state, entries, Vec::new())).unwrap();
    let mut targets = state.descendants(&[r.id()]);
    targets.push(r.id());
    assert!(targets.len() >= MAX_ADDS_PER_EPOCH - 2, "{}", targets.len());
    (r, targets)
}

/// Review 2, point 12: R fills an epoch with keys and the code removes R with them, five times: more
/// than 4096 devices in all. Every removal goes through. The keys of the first incident do not come
/// back: their old `Add` entries are of an old epoch, the list that removed them is held as long as it
/// is the only one that does, a member's new `Add` for one is refused, and a list signed meanwhile on
/// a device that had not seen the removal, which names them as members, does not bring them in.
#[test]
fn removing_a_thief_with_its_keys_again_and_again_does_not_use_up_the_removals() {
    let (code, a, mut state) = group();
    // X first: an honest `Add` after the flood would push one of R's keys out of the full epoch.
    let x = add(&mut state, &a, "old phone");
    let (_, first) = flood(&mut state, &a);
    let old_adds = state.raw().adds;
    let mut stale = state.clone();
    state.remove_with_code(&code, &first, 300).expect("the code removes the thief and its keys");

    // Another device typed the code at the same time for X, then once more, without the list above:
    // both of its lists name R's keys as members.
    stale.remove_with_code(&code, &[x.id()], 301).unwrap();
    let y = add(&mut stale, &a, "old tablet");
    stale.remove_with_code(&code, &[y.id()], 302).unwrap();
    assert!(stale.admits(&first[0]));
    state.merge_member_lists(&stale.member_lists()).unwrap();
    assert_eq!(state.epoch(), 3);
    assert!(first.iter().all(|k| !state.admits(k)), "the list that removed them is held");
    assert!(!state.admits(&x.id()) && !state.admits(&y.id()));

    let mut removed = first.len() + 2;
    for round in 0..4 {
        let (_, targets) = flood(&mut state, &a);
        state.remove_with_code(&code, &targets, 400 + round).expect("the code removes the thief and its keys");
        removed += targets.len();
    }
    assert!(removed > MAX_REMOVED, "{removed}");

    assert!(first.iter().all(|k| state.is_removed(k) && !state.admits(k)));
    assert!(!state.merge_bytes(&raw(&state, old_adds, Vec::new())).unwrap(), "an Add of an old epoch is dropped");
    assert!(state.add_device(&a, first[1], "again", 500).is_err(), "a member cannot add a removed key");
    let loaded = GroupState::from_bytes(&state.to_bytes().unwrap()).unwrap();
    assert!(first.iter().all(|k| loaded.is_removed(k) && !loaded.admits(k)));
}

/// An `Add` signed with the first `at` from 0 whose hash `keep` accepts: what a thief does to put its
/// entries before an honest one, or what the test does to put the honest one late.
fn ground_add(
    state: &GroupState,
    by: &DeviceKey,
    device: DeviceId,
    browser: bool,
    keep: impl Fn(&[u8; 32]) -> bool,
) -> Signed<Add> {
    (0u64..)
        .map(|at| {
            let add = Add {
                group: state.group(),
                epoch: state.epoch(),
                device,
                name: "x".into(),
                machine: None,
                browser,
                at,
            };
            Signed::sign(by, &add).unwrap()
        })
        .find(|s| keep(&s.hash()))
        .unwrap()
}

/// The two orders the entries can come in end in the same state, and in both the honest `Add` of
/// `m` for `h` counts, `h` is a full device, and removing `r` does not tick `h`.
fn honest_add_counts_in_either_order(
    before: &GroupState,
    honest: Signed<Add>,
    thief: Vec<Signed<Add>>,
    m: DeviceId,
    h: DeviceId,
    r: DeviceId,
) {
    let mut first = before.clone();
    assert!(first.merge_bytes(&raw(before, vec![honest.clone()], Vec::new())).unwrap());
    assert!(first.admits(&h));
    first.merge_bytes(&raw(before, thief.clone(), Vec::new())).unwrap();
    let mut second = before.clone();
    second.merge_bytes(&raw(before, thief, Vec::new())).unwrap();
    second.merge_bytes(&raw(before, vec![honest], Vec::new())).unwrap();
    assert_eq!(first.to_bytes().unwrap(), second.to_bytes().unwrap(), "the order of arrival does not matter");
    for state in [&first, &second] {
        let entry = state.member(&h).unwrap();
        assert!(entry.added_by.contains(&m), "the honest Add still counts: {:?}", entry.added_by);
        assert!(!entry.browser, "the thief's Add entries do not make the phone a browser");
        assert!(!state.descendants(&[r]).contains(&h), "the phone does not leave with the thief");
    }
}

/// Review 2, point 11: an earlier use of the code kept R and three of its keys, so all four are
/// devices of the list. An honest member M pairs a phone H; R signs `Add(H, browser)` from all four
/// keys with hashes below the hash of M's entry. Before the fix the four took every place a device
/// had for its adders and M's entry was dropped from every copy.
#[test]
fn keys_of_the_thief_do_not_push_out_the_add_of_an_honest_member() {
    let (code, a, mut state) = group();
    let r = add(&mut state, &a, "stolen laptop");
    let keys: Vec<DeviceKey> = (0..3).map(|n| add(&mut state, &r, &format!("k{n}"))).collect();
    let m = add(&mut state, &a, "desk");
    let x = add(&mut state, &a, "old phone");
    state.remove_with_code(&code, &[x.id()], 300).unwrap();
    for k in keys.iter().chain([&r, &m]) {
        assert!(!state.member(&k.id()).unwrap().since_list, "a device of the list");
    }

    let h = DeviceKey::generate().id();
    let honest = ground_add(&state, &m, h, false, |hash| hash[0] >= 0xc0);
    let below = honest.hash();
    let thief: Vec<Signed<Add>> =
        keys.iter().chain([&r]).map(|k| ground_add(&state, k, h, true, |hash| *hash < below)).collect();
    honest_add_counts_in_either_order(&state, honest, thief, m.id(), h, r.id());
}

/// Review 2, point 11: R and 32 keys are devices of the list, and the keys sign 1024 `Add` entries for
/// new devices, all with hashes below the hash of M's entry, enough to fill the epoch. M's entry
/// still counts.
#[test]
fn a_flood_of_the_thief_does_not_use_up_the_epoch_for_an_honest_member() {
    let (code, a, mut state) = group();
    let r = add(&mut state, &a, "stolen laptop");
    let keys: Vec<DeviceKey> = (0..MAX_ADDS_PER_AUTHOR).map(|n| add(&mut state, &r, &format!("k{n}"))).collect();
    let m = add(&mut state, &a, "desk");
    let x = add(&mut state, &a, "old phone");
    state.remove_with_code(&code, &[x.id()], 300).unwrap();

    let h = DeviceKey::generate().id();
    let honest = ground_add(&state, &m, h, false, |hash| hash[0] >= 0xf0);
    let below = honest.hash();
    let thief: Vec<Signed<Add>> = keys
        .iter()
        .flat_map(|k| (0..MAX_ADDS_PER_AUTHOR).map(move |_| (k, DeviceKey::generate().id())))
        .map(|(k, d)| ground_add(&state, k, d, false, |hash| *hash < below))
        .collect();
    assert_eq!(thief.len(), MAX_ADDS_PER_EPOCH);
    honest_add_counts_in_either_order(&state, honest, thief, m.id(), h, r.id());
}

/// Review point 1: the largest state any device can hold fits [`MAX_STATE_BYTES`]. Each part is
/// built at its largest: every list of the top epoch and every removal list with the most members,
/// the most adders each and the most removed devices; the most counting `Add` entries; a record of
/// the longest name for every member.
#[test]
fn the_largest_possible_state_fits_the_limit() {
    let code = RecoveryKey::generate();
    let id = |n: u32| {
        let mut b = [0u8; 32];
        b[..4].copy_from_slice(&n.to_be_bytes());
        b[31] = 1;
        b
    };
    let device = |n: u32| DeviceKey::from_secret_bytes(id(n)).id();
    let adders: Vec<DeviceId> = (0..MAX_ADDERS as u32).map(device).collect();
    let list = MemberList {
        group: code.id(),
        epoch: u64::MAX,
        members: (0..MAX_MEMBERS as u32)
            .map(|n| ListMember { id: device(n), added_by: adders.clone(), browser: true, added_at: u64::MAX })
            .collect(),
        removed: (0..MAX_REMOVED as u32).map(|n| device(1_000_000 + n)).collect(),
        // Members and unlisted removed devices are at most MAX_MEMBERS together, and a member takes
        // more bytes than an id, so the list is largest with every place a member.
        removed_unlisted: Vec::new(),
        recovery: Vec::new(),
        written_at: u64::MAX,
    };
    let list = Signed::sign(&code, &list).unwrap();
    let name: String = "\u{1F600}".repeat(MAX_NAME_CHARS);
    let author = DeviceKey::generate();
    let add = Add {
        group: code.id(),
        epoch: u64::MAX,
        device: device(1),
        name: name.clone(),
        machine: Some(MachineHint::from_bytes([1; 32])),
        browser: true,
        at: u64::MAX,
    };
    let add = Signed::sign(&author, &add).unwrap();
    let record = DeviceRecord {
        group: code.id(),
        device: author.id(),
        name,
        machine: Some(MachineHint::from_bytes([1; 32])),
        at: u64::MAX,
    };
    let record = Signed::sign(&author, &record).unwrap();
    let largest = RawState {
        group: code.id(),
        lists: vec![list.clone(); MAX_LISTS_PER_EPOCH],
        removals: vec![list; MAX_REMOVAL_LISTS],
        adds: vec![add; MAX_ADDS_PER_EPOCH],
        records: vec![record; MAX_MEMBERS],
    };
    let size = largest.to_bytes().unwrap().len();
    assert!(size <= MAX_STATE_BYTES, "{size} > {MAX_STATE_BYTES}");
}

/// Review point 4: R adds K1, K1 adds K2, and so on: a chain of `Add` entries as long as the epoch
/// allows, one round per link. Taking it in and loading the state each take under a second in a
/// debug build beyond the signature checks they need, and one more entry under a second in all;
/// the node does all three under the write lock that `admits()` waits for.
#[test]
fn a_chain_of_adds_as_long_as_the_epoch_allows_is_taken_in_quickly() {
    use std::time::{Duration, Instant};
    let (_, a, mut state) = group();
    let r = add(&mut state, &a, "stolen laptop");
    let keys: Vec<DeviceKey> = (0..MAX_ADDS_PER_EPOCH - 1).map(|_| DeviceKey::generate()).collect();
    let mut chain = Vec::new();
    let mut by = &r;
    for k in &keys {
        chain.push(signed_add(&state, by, k.id(), "k"));
        by = k;
    }
    // In reverse, so that each entry waits for the one before it.
    chain.reverse();
    let started = Instant::now();
    assert!(chain.iter().all(|s| s.verify().is_ok()));
    let signatures = started.elapsed();
    let bytes = raw(&state, chain, Vec::new());
    let limit = Duration::from_secs(1);

    let started = Instant::now();
    assert!(state.merge_bytes(&bytes).unwrap());
    let merged = started.elapsed();
    assert_eq!(state.members().unwrap().len(), 1 + MAX_ADDS_PER_EPOCH);
    assert!(state.admits(&keys.last().unwrap().id()), "the whole chain counts");

    let saved = state.to_bytes().unwrap();
    let started = Instant::now();
    let mut loaded = GroupState::from_bytes(&saved).unwrap();
    let load = started.elapsed();

    let late = DeviceKey::generate();
    let one = raw(&state, vec![signed_add(&state, &a, late.id(), "late")], Vec::new());
    let started = Instant::now();
    loaded.merge_bytes(&one).unwrap();
    let one_more = started.elapsed();
    eprintln!(
        "chain of {}: signatures alone {signatures:?}, merge {merged:?}, load {load:?}, one more {one_more:?}",
        MAX_ADDS_PER_EPOCH
    );
    // Each entry needs one signature check, about 6 ms in a debug build where the dependencies are
    // not optimised; the limit is on the rest. Before the fix the rest was about 85 s.
    assert!(merged.saturating_sub(signatures) < limit, "merge {merged:?}");
    assert!(load.saturating_sub(signatures) < limit, "load {load:?}");
    assert!(one_more < limit, "one more {one_more:?}");
}
