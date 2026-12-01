//! Both adapters against a bare repository served by `git http-backend`.
//! Needs `git` and `python3` on the PATH; the test says so and passes when they are missing
//! only if TACO_REQUIRE_GIT is unset.

mod common;

use taco_session::git::{Auth, GitCliStore, HttpStore};

use common::{git, observer, start, url};

#[test]
fn http_adapter_without_git_binary() {
    let Some((server, bare)) = start("http-adapter") else { return };
    let store = HttpStore::new(url(&server), Auth::None);
    common::scenario(&store, &common::random_group(), &observer(bare.clone()));
    let (ok, out) = git(&bare, &["fsck", "--strict", "--no-dangling"]);
    assert!(ok, "fsck of the server repository failed: {out}");
}

#[test]
fn git_cli_adapter() {
    let Some((server, bare)) = start("cli-adapter") else { return };
    let scratch = server.root.join("local.git");
    let store = GitCliStore::new(url(&server), Auth::None, &scratch).unwrap();
    common::scenario(&store, &common::random_group(), &observer(bare.clone()));
    let (ok, out) = git(&bare, &["fsck", "--strict", "--no-dangling"]);
    assert!(ok, "fsck of the server repository failed: {out}");
}

#[test]
fn http_adapter_refuses_a_server_that_cannot_do_atomic() {
    let Some((server, bare)) = start("no-atomic") else { return };
    git(&bare, &["config", "receive.advertiseAtomic", "false"]);
    let store = HttpStore::new(url(&server), Auth::None);
    let snap = common::snap(&[("a", "b")], &[], "x");
    taco_session::git::GitSessionStore::stage(&store, &snap.objects).unwrap();
    let r = taco_session::SessionStore::write(
        &store,
        &[taco_session::RefUpdate::create("refs/taco/g/lease", snap.commit.to_vec())],
    );
    assert!(matches!(r, Err(taco_session::StoreError::Unavailable(m)) if m.contains("atomic")), "no atomic, no write");
    assert_eq!(git(&bare, &["for-each-ref"]).1, "");
}

#[test]
fn http_adapter_reports_a_dead_server_as_unavailable() {
    let store = HttpStore::new("http://127.0.0.1:1/repo.git", Auth::None);
    assert!(matches!(
        taco_session::SessionStore::read(&store, "refs/taco/g/lease"),
        Err(taco_session::StoreError::Unavailable(_))
    ));
}

/// The protocol is stateless: refs are listed in one request and objects asked for in another. A
/// push between the two makes upload-pack refuse the old tip. The fetch starts over and brings the
/// new one. The server is left as it is: upload-pack still refuses a want that is not a tip.
#[test]
fn a_fetch_survives_a_push_between_the_list_and_the_request() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use taco_session::git::GitSessionStore;
    use taco_session::{RefUpdate, SessionStore};

    let Some((server, _bare)) = start("fetch-race") else { return };
    let name = "refs/taco/g/lease";
    let writer = HttpStore::new(url(&server), Auth::None);
    let first = common::snap(&[("a", "one\n")], &[], "one");
    writer.stage(&first.objects).unwrap();
    writer.write(&[RefUpdate::create(name, first.commit.to_vec())]).unwrap();

    // Between the list and the request of the first attempt, another device moves the ref to a
    // commit that does not contain the old tip.
    let second = Arc::new(common::snap(&[("a", "two\n")], &[], "two"));
    let moves = Arc::new(AtomicUsize::new(0));
    let (second_for_hook, moves_for_hook, other) =
        (second.clone(), moves.clone(), HttpStore::new(url(&server), Auth::None));
    let reader = HttpStore::new(url(&server), Auth::None).with_fetch_window_hook(move || {
        if moves_for_hook.fetch_add(1, Ordering::SeqCst) == 0 {
            other.stage(&second_for_hook.objects).unwrap();
            other.write(&[RefUpdate::update(name, first.commit.to_vec(), second_for_hook.commit.to_vec())]).unwrap();
        }
    });
    let fetched = reader.fetch(&[name.to_string()], &[]).expect("the fetch starts over instead of failing");
    assert_eq!(moves.load(Ordering::SeqCst), 2, "one attempt refused, one succeeded");
    assert_eq!(fetched.tip(name), Some(second.commit));
    assert!(fetched.objects.iter().any(|o| o.id() == second.commit));
}
