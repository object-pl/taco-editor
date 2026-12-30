//! The attacks of the reviews of round ten as tests (docs/security.md, "The attacks of the three
//! reviews"). Each test plays the attack and checks that the group refuses it. All keys are made
//! here; nothing touches the network.

use std::collections::BTreeSet;

use taco_identity::{
    Add, DeviceId, DeviceKey, GroupState, IdentityError, MAX_ADDS_PER_AUTHOR, MAX_ADDS_PER_EPOCH, MemberList,
    MemberLists, RawState, RecoveryKey, Signed,
};

fn ids(list: &[DeviceId]) -> BTreeSet<DeviceId> {
    list.iter().copied().collect()
}

fn member_ids(state: &GroupState) -> BTreeSet<DeviceId> {
    state.members().unwrap().iter().map(|m| m.id).collect()
}

/// An `Add` signed by `by` as an attacker would make it, without the checks of `add_device`.
fn raw_add(state: &GroupState, by: &DeviceKey, device: DeviceId, epoch: u64, browser: bool) -> Signed<Add> {
    let add = Add { group: state.group(), epoch, device, name: "x".into(), machine: None, browser, at: 1 };
    Signed::sign(by, &add).unwrap()
}

fn with_adds(state: &GroupState, adds: Vec<Signed<Add>>) -> Vec<u8> {
    let raw = RawState { group: state.group(), lists: Vec::new(), removals: Vec::new(), adds, records: Vec::new() };
    raw.to_bytes().unwrap()
}

/// The group of the first device `a`, with the code.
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

/// Fix 1: a stolen device R adds L in epoch 1, the code is used for something else, and R keeps
/// adding in epoch 2. The code window ticks everything R brought in, across both epochs, and
/// leaves the devices an honest member added as well.
#[test]
fn laundering_across_epochs_is_ticked_with_the_thief() {
    let (code, a, mut state) = group();
    let r = add(&mut state, &a, "stolen laptop");
    let l = add(&mut state, &r, "laundered 1");
    let x = add(&mut state, &a, "old phone");
    // The code removes another device: epoch 2. The list carries who added L.
    state.remove_with_code(&code, &[x.id()], 300).unwrap();
    assert_eq!(state.epoch(), 2);
    assert_eq!(state.member(&l.id()).unwrap().added_by, vec![r.id()]);
    assert!(state.added_since_list().is_empty());
    // In epoch 2 R and L go on.
    let l2 = add(&mut state, &r, "laundered 2");
    let l3 = add(&mut state, &l, "laundered 3");
    let honest = add(&mut state, &a, "tablet");
    // A device both R and an honest member added.
    let both = add(&mut state, &a, "shared");
    let r_too = raw_add(&state, &r, both.id(), 2, false);
    assert!(state.merge_bytes(&with_adds(&state, vec![r_too])).unwrap());
    assert_eq!(ids(&state.member(&both.id()).unwrap().added_by), ids(&[a.id(), r.id()]));

    let ticked = ids(&state.descendants(&[r.id()]));
    assert_eq!(ticked, ids(&[l.id(), l2.id(), l3.id()]));
    // The window highlights what came since the last list.
    let since = ids(&state.added_since_list());
    assert!(since.contains(&l2.id()) && since.contains(&l3.id()) && since.contains(&honest.id()));

    let mut targets: Vec<DeviceId> = ticked.into_iter().collect();
    targets.push(r.id());
    state.remove_with_code(&code, &targets, 400).unwrap();
    for gone in [&r, &l, &l2, &l3] {
        assert!(!state.admits(&gone.id()) && state.is_removed(&gone.id()));
    }
    assert!(state.admits(&honest.id()) && state.admits(&both.id()) && state.admits(&a.id()));
    // An `Add` L signed before, or signs now, brings nobody in.
    let late = DeviceKey::generate();
    let replay = vec![raw_add(&state, &l, late.id(), 2, false), raw_add(&state, &l, late.id(), 3, false)];
    assert!(!state.merge_bytes(&with_adds(&state, replay)).unwrap());
    assert!(!state.admits(&late.id()));
}

/// Fix 2: the code is typed on a device two epochs behind. Its list has a lower epoch than the
/// group, so it does not win, but the device it removes is removed, and the devices the newer
/// lists removed stay out.
#[test]
fn a_code_used_on_a_device_two_epochs_behind_loses_no_removal() {
    let (code, a, mut state) = group();
    let b = add(&mut state, &a, "b");
    let x = add(&mut state, &a, "x");
    let y = add(&mut state, &a, "y");
    let mut stale = state.clone();
    state.remove_with_code(&code, &[x.id()], 300).unwrap();
    state.remove_with_code(&code, &[y.id()], 310).unwrap();
    assert_eq!(state.epoch(), 3);
    // On the stale device X and Y are still members; the code removes B there.
    stale.remove_with_code(&code, &[b.id()], 320).unwrap();
    assert_eq!(stale.epoch(), 2);

    let mut here = state.clone();
    here.merge(&stale).unwrap();
    let mut there = stale.clone();
    there.merge(&state).unwrap();
    for s in [&here, &there] {
        assert_eq!(s.epoch(), 3);
        assert_eq!(member_ids(s), ids(&[a.id()]));
        assert!(s.is_removed(&b.id()) && s.is_removed(&x.id()) && s.is_removed(&y.id()));
    }
    assert_eq!(here.to_bytes().unwrap(), there.to_bytes().unwrap());
}

/// Fix 2: two lists of epoch 2 remove different devices; epoch 3 is built from one of them by a
/// device that never saw the other. The device the other list removed stays out.
#[test]
fn the_intersection_of_a_lost_list_is_not_lost() {
    let (code, a, mut state) = group();
    let b = add(&mut state, &a, "b");
    let x = add(&mut state, &a, "x");
    let y = add(&mut state, &a, "y");
    let w = add(&mut state, &a, "w");
    let mut first = state.clone();
    let mut second = state.clone();
    first.remove_with_code(&code, &[x.id()], 300).unwrap();
    second.remove_with_code(&code, &[y.id()], 301).unwrap();
    // Built from the first list alone: Y is in it.
    let mut third = first.clone();
    third.remove_with_code(&code, &[w.id()], 400).unwrap();
    assert!(third.admits(&y.id()));

    third.merge(&second).unwrap();
    assert_eq!(third.epoch(), 3);
    assert!(!third.admits(&y.id()) && third.is_removed(&y.id()));
    assert_eq!(member_ids(&third), ids(&[a.id(), b.id()]));
    // Only the remote lists carry it as well.
    let mut from_remote = first.clone();
    from_remote.remove_with_code(&code, &[w.id()], 400).unwrap();
    from_remote.merge_member_lists(&second.member_lists()).unwrap();
    assert!(!from_remote.admits(&y.id()));
}

/// Fix 3: a stolen device uses up its own budget and its children's, and the epoch fills. An
/// honest member, which was in the group before the thief, still adds a device.
#[test]
fn a_thief_does_not_use_up_the_budget_of_the_others() {
    let (_, a, mut state) = group();
    let r = add(&mut state, &a, "stolen");
    let mut adds = Vec::new();
    let children: Vec<DeviceKey> = (0..MAX_ADDS_PER_AUTHOR + 8).map(|_| DeviceKey::generate()).collect();
    for child in &children {
        adds.push(raw_add(&state, &r, child.id(), 1, false));
    }
    // Every child adds; only those of the 32 counting `Add` entries of R are members.
    for child in &children {
        for _ in 0..MAX_ADDS_PER_AUTHOR {
            adds.push(raw_add(&state, child, DeviceKey::generate().id(), 1, false));
        }
    }
    state.merge_bytes(&with_adds(&state, adds)).unwrap();
    let r_children = state.members().unwrap().iter().filter(|m| m.added_by == vec![r.id()]).count();
    assert_eq!(r_children, MAX_ADDS_PER_AUTHOR);
    assert_eq!(state.members().unwrap().len(), 1 + MAX_ADDS_PER_EPOCH);
    // R's 33rd device is refused up front and pushes out none of its own.
    assert!(matches!(state.add_device(&r, DeviceKey::generate().id(), "more", 300), Err(IdentityError::Budget)));
    // A adds in the first round: it counts, and a device of the last round leaves.
    let honest = add(&mut state, &a, "tablet");
    assert!(state.admits(&honest.id()));
    assert_eq!(state.members().unwrap().len(), 1 + MAX_ADDS_PER_EPOCH);
}

/// Fix 3: the creator's budget is its own; the devices it added do not share it.
#[test]
fn the_budget_is_per_author() {
    let (_, a, mut state) = group();
    let b = add(&mut state, &a, "b");
    for n in 0..MAX_ADDS_PER_AUTHOR - 1 {
        add(&mut state, &a, &format!("a{n}"));
    }
    assert!(matches!(state.add_device(&a, DeviceKey::generate().id(), "one more", 300), Err(IdentityError::Budget)));
    add(&mut state, &b, "added by b");
}

/// Fix 4: the thief adds a device an honest member added. The device stays when the thief is
/// removed, and it does not matter which `Add` came first.
#[test]
fn a_device_added_by_the_thief_as_well_stays() {
    let (code, a, base) = group();
    let mut state = base.clone();
    let r = add(&mut state, &a, "stolen");
    let d = DeviceKey::generate();
    let by_a = raw_add(&state, &a, d.id(), 1, false);
    let by_r = raw_add(&state, &r, d.id(), 1, false);

    let mut r_first = state.clone();
    r_first.merge_bytes(&with_adds(&state, vec![by_r.clone()])).unwrap();
    r_first.merge_bytes(&with_adds(&state, vec![by_a.clone()])).unwrap();
    let mut a_first = state.clone();
    a_first.merge_bytes(&with_adds(&state, vec![by_a])).unwrap();
    a_first.merge_bytes(&with_adds(&state, vec![by_r])).unwrap();
    assert_eq!(r_first.to_bytes().unwrap(), a_first.to_bytes().unwrap());

    assert!(r_first.descendants(&[r.id()]).is_empty());
    r_first.remove_with_code(&code, &[r.id()], 400).unwrap();
    assert!(r_first.admits(&d.id()));
    // Removing both adders ticks it.
    assert_eq!(a_first.descendants(&[r.id(), a.id()]), vec![d.id()]);
}

/// Fix 4: which entries of an author count is fixed by their hashes; the same entries in any
/// order, in one merge or in several, give the same state.
#[test]
fn arrival_order_does_not_change_the_result() {
    let (_, a, mut base) = group();
    let b = add(&mut base, &a, "b");
    // Pieces as different devices hold them.
    let mut p1 = base.clone();
    let c = add(&mut p1, &b, "c");
    let mut p2 = p1.clone();
    add(&mut p2, &c, "e");
    let mut p3 = base.clone();
    add(&mut p3, &a, "d");
    let mut p4 = base.clone();
    p4.rename_self(&b, "tablet", 300).unwrap();
    let flood: Vec<Signed<Add>> =
        (0..MAX_ADDS_PER_AUTHOR + 8).map(|_| raw_add(&base, &b, DeviceKey::generate().id(), 1, false)).collect();
    let mut p5 = base.clone();
    p5.merge_bytes(&with_adds(&base, flood.clone())).unwrap();
    let pieces = [p1, p2, p3, p4, p5];

    let mut results = BTreeSet::new();
    for perm in permutations(pieces.len()) {
        let mut s = base.clone();
        for &i in &perm {
            s.merge(&pieces[i]).unwrap();
        }
        results.insert(s.to_bytes().unwrap());
    }
    assert_eq!(results.len(), 1, "every order gives the same state");

    // The flood in reverse and split in two gives the same counted entries.
    let mut reversed = base.clone();
    let mut back = flood.clone();
    back.reverse();
    let (first, second) = back.split_at(20);
    reversed.merge_bytes(&with_adds(&base, second.to_vec())).unwrap();
    reversed.merge_bytes(&with_adds(&base, first.to_vec())).unwrap();
    assert_eq!(reversed.to_bytes().unwrap(), pieces[4].to_bytes().unwrap());
}

fn permutations(n: usize) -> Vec<Vec<usize>> {
    if n == 0 {
        return vec![Vec::new()];
    }
    let mut out = Vec::new();
    for rest in permutations(n - 1) {
        for at in 0..=rest.len() {
            let mut p = rest.clone();
            p.insert(at, n - 1);
            out.push(p);
        }
    }
    out
}

/// More lists in one epoch than are kept (the code typed on several devices): the same lists are
/// kept in any order, and every device any of them removes is removed.
#[test]
fn many_lists_of_one_epoch_keep_every_removal_in_any_order() {
    let (code, a, mut base) = group();
    let targets: Vec<DeviceKey> = (0..6).map(|n| add(&mut base, &a, &format!("t{n}"))).collect();
    let forks: Vec<GroupState> = targets
        .iter()
        .map(|t| {
            let mut s = base.clone();
            s.remove_with_code(&code, &[t.id()], 300).unwrap();
            s
        })
        .collect();
    let mut forward = base.clone();
    for f in &forks {
        forward.merge(f).unwrap();
    }
    let mut backward = base.clone();
    for f in forks.iter().rev() {
        backward.merge(f).unwrap();
    }
    assert_eq!(forward.to_bytes().unwrap(), backward.to_bytes().unwrap());
    assert_eq!(member_ids(&forward), ids(&[a.id()]));
    assert!(targets.iter().all(|t| forward.is_removed(&t.id())));
}

/// Fix 5: what a hostile server or a former member can put on the remote.
#[test]
fn a_hostile_blob_on_the_remote_changes_nothing() {
    let (code, a, mut state) = group();
    let x = add(&mut state, &a, "x");
    let old = state.member_lists();
    state.remove_with_code(&code, &[x.id()], 300).unwrap();
    let before = state.to_bytes().unwrap();

    // The older lists alone: the state does not go back.
    assert!(!state.merge_member_lists(&old).unwrap());
    assert!(!state.admits(&x.id()));
    // A list of epoch 9 signed by a device key, not the code.
    let forged = MemberList {
        group: state.group(),
        epoch: 9,
        members: vec![taco_identity::ListMember { id: x.id(), added_by: vec![], browser: false, added_at: 1 }],
        removed: vec![],
        removed_unlisted: vec![],
        recovery: vec![],
        written_at: 1,
    };
    let fake = MemberLists { group: state.group(), lists: vec![Signed::sign(&a, &forged).unwrap()], removals: vec![] };
    assert!(!state.merge_member_lists(&fake).unwrap());
    // A list signed by another group's code, with this group's id inside.
    let other = MemberLists {
        group: state.group(),
        lists: vec![Signed::sign(&RecoveryKey::generate(), &forged).unwrap()],
        removals: vec![],
    };
    assert!(!state.merge_member_lists(&other).unwrap());
    // Another group.
    let foreign = group().2.member_lists();
    assert!(matches!(state.merge_member_lists(&foreign), Err(IdentityError::WrongGroup)));
    // Bytes that are no lists.
    assert!(MemberLists::from_bytes(&[0xff; 64]).is_err());
    assert!(MemberLists::from_bytes(&vec![0; taco_identity::MAX_STATE_BYTES + 1]).is_err());
    assert_eq!(state.to_bytes().unwrap(), before);
    // The lists hold no names: they can lie in clear.
    let text = String::from_utf8_lossy(&state.member_lists().to_bytes().unwrap()).into_owned();
    assert!(!text.contains("desktop"));
}

/// Fix 8: a browser that joined through a node adds nobody, by the API or by a signed entry.
#[test]
fn a_browser_adds_nobody() {
    let (_, a, mut state) = group();
    let browser = DeviceKey::generate();
    state.add_device_from(&a, browser.id(), "browser", None, true, 200).unwrap();
    assert!(state.member(&browser.id()).unwrap().browser);
    let target = DeviceKey::generate();
    assert!(state.add_device(&browser, target.id(), "x", 300).is_err());
    let signed = raw_add(&state, &browser, target.id(), 1, false);
    state.merge_bytes(&with_adds(&state, vec![signed])).unwrap();
    assert!(!state.admits(&target.id()));
}

/// An `Add` of an earlier epoch, held back and sent after the code was used, adds nobody.
#[test]
fn an_add_of_an_earlier_epoch_is_dropped() {
    let (code, a, mut state) = group();
    let x = add(&mut state, &a, "x");
    let held_back = DeviceKey::generate();
    let old = raw_add(&state, &a, held_back.id(), 1, false);
    state.remove_with_code(&code, &[x.id()], 300).unwrap();
    state.merge_bytes(&with_adds(&state, vec![old])).unwrap();
    assert!(!state.admits(&held_back.id()));
    // The same device added in the current epoch joins.
    state.add_device(&a, held_back.id(), "now", 400).unwrap();
    assert!(state.admits(&held_back.id()));
}

/// An `Add` signed by a stranger, or by a device for itself, adds nobody.
#[test]
fn an_add_by_a_stranger_or_of_itself_is_dropped() {
    let (_, a, mut state) = group();
    let stranger = DeviceKey::generate();
    let own = raw_add(&state, &stranger, stranger.id(), 1, false);
    let from_stranger = raw_add(&state, &stranger, DeviceKey::generate().id(), 1, false);
    state.merge_bytes(&with_adds(&state, vec![own, from_stranger])).unwrap();
    assert_eq!(member_ids(&state), ids(&[a.id()]));
}

/// A state larger than the limit is refused before it is read.
#[test]
fn an_oversized_state_is_refused() {
    let (_, _, mut state) = group();
    let big = vec![0u8; taco_identity::MAX_STATE_BYTES + 1];
    assert!(state.merge_bytes(&big).is_err());
    assert!(GroupState::from_bytes(&big).is_err());
}
