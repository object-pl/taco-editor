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
