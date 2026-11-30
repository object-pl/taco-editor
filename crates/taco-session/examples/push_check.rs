//! Runs the store scenario with the HTTP adapter against a repository URL. Built for
//! aarch64-linux-android it shows that the adapter works on the tablet without a git binary.
//!
//! usage: push_check <repository-url>
//! A token, if the server needs one, is read from TACO_TOKEN (never printed).

#[path = "../tests/common/mod.rs"]
mod common;

use taco_session::SessionStore;
use taco_session::git::{Auth, HttpStore};

fn main() {
    let url = std::env::args().nth(1).expect("usage: push_check <repository-url>");
    let auth = match std::env::var("TACO_TOKEN") {
        Ok(t) => Auth::basic("x-access-token", t),
        Err(_) => Auth::None,
    };
    let store = HttpStore::new(url, auth);
    let group = common::random_group();
    println!("group {group}");
    // The store is its own observer here; the local-server tests check against git itself.
    common::scenario(&store, &group, &|n| {
        store.read(n).unwrap().map(|v| v.iter().map(|b| format!("{b:02x}")).collect())
    });
    common::cleanup(&store, &format!("refs/taco/{group}/"));
    println!("scenario passed: create, conditional update, rejected update, non-fast-forward, delete");
}
