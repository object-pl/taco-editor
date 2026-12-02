//! A session remote must be reached over an encrypted connection (spec 11, docs/security.md):
//! https, ssh, a place on this machine, or plain http to a loopback address only.

use taco_session::config::RemoteSpec;
use taco_session::git::{Auth, GitCliStore, HttpStore};
use taco_session::{SessionStore, StoreError};

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("taco-remote-policy-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn the_smart_http_store_refuses_plain_http_to_another_machine() {
    let store = HttpStore::new("http://192.0.2.10/repo.git", Auth::basic("u", "[REDACTED_SECRET]"));
    for result in [store.read("refs/taco/g/lease").map(|_| ()), store.list("refs/taco").map(|_| ())] {
        match result {
            Err(StoreError::Invalid(msg)) => assert!(msg.contains("refused") && msg.contains("https"), "{msg}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
}

#[test]
fn the_git_store_refuses_plain_http_git_and_helpers_before_it_creates_anything() {
    for url in ["http://192.0.2.10/repo.git", "git://192.0.2.10/repo.git", "ext::sh -c id"] {
        let dir = scratch("cli");
        let refused = GitCliStore::new(url, Auth::None, &dir).err();
        assert!(matches!(refused, Some(StoreError::Invalid(_))), "{url}: {refused:?}");
        assert!(!dir.exists(), "{url}: nothing is created for a refused remote");
    }
}

#[test]
fn both_adapters_are_refused_through_the_remote_spec() {
    let dir = scratch("spec");
    assert!(matches!(
        RemoteSpec::git_cli("http://192.0.2.10/repo.git", Auth::None, &dir).open().err(),
        Some(StoreError::Invalid(_))
    ));
    // The smart HTTP store is created, and refuses on its first request.
    let http = RemoteSpec::http("http://192.0.2.10/repo.git", Auth::None).open().unwrap();
    assert!(matches!(http.read("refs/taco/g/lease"), Err(StoreError::Invalid(_))));
}

#[test]
fn encrypted_and_local_remotes_are_accepted() {
    let dir = scratch("ok");
    assert!(GitCliStore::new("https://git.example.com/me/p.git", Auth::None, &dir).is_ok());
    assert!(GitCliStore::new("git@git.example.com:me/p.git", Auth::None, &dir).is_ok());
    assert!(GitCliStore::new("http://127.0.0.1:8080/p.git", Auth::None, &dir).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}
