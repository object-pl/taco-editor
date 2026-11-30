//! One run against GitHub, on refs under `refs/taco/spike-<random>/` only, deleted afterwards.
//!
//! Ignored by default. Run with
//!     cargo test -p taco-session --test github_live -- --ignored --nocapture
//! The token comes from `gh auth token` inside the process (or TACO_GITHUB_TOKEN) and is never
//! printed. The repository is TACO_GITHUB_REPO, default `object-pl/taco-editor`.

mod common;

use std::process::Command;

use taco_session::SessionStore;
use taco_session::git::{Auth, GitCliStore, HttpStore};

fn token() -> String {
    if let Ok(t) = std::env::var("TACO_GITHUB_TOKEN") {
        return t;
    }
    let out = Command::new("gh").args(["auth", "token"]).output().expect("gh is installed");
    assert!(out.status.success(), "gh auth token failed");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
#[ignore = "talks to github.com"]
fn both_adapters_against_github() {
    let repo = std::env::var("TACO_GITHUB_REPO").unwrap_or_else(|_| "object-pl/taco-editor".into());
    let url = format!("https://github.com/{repo}.git");
    let auth = Auth::basic("x-access-token", token());

    let http = HttpStore::new(&url, auth.clone());
    let scratch =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("gh-local-{}.git", std::process::id()));
    let cli = GitCliStore::new(&url, auth, &scratch).unwrap();

    // Each adapter is checked through the other one: `git ls-remote` (upload-pack) observes what
    // the hand-built receive-pack wrote, and the advertisement observes what `git push` wrote.
    let group_a = common::random_group();
    let group_b = format!("{}b", common::random_group());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        println!("http adapter, group {group_a}");
        common::scenario(&http, &group_a, &|n| cli.read(n).unwrap().map(|v| hex(&v)));
        println!("cli adapter, group {group_b}");
        common::scenario(&cli, &group_b, &|n| http.read(n).unwrap().map(|v| hex(&v)));
    }));
    common::cleanup(&http, &format!("refs/taco/{group_a}/"));
    common::cleanup(&http, &format!("refs/taco/{group_b}/"));
    assert!(http.list("refs/taco/spike-").unwrap().iter().all(|n| !n.contains(&group_a) && !n.contains(&group_b)));
    let _ = std::fs::remove_dir_all(&scratch);
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
