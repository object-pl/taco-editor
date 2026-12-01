//! The session host: the coordinator on its own thread, with real device keys, against a bare
//! repository standing in for the remote. One device edits and its host pushes a snapshot and
//! releases the lease on stop; a host on a second device takes the session over and restores the
//! file.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use taco_identity::{DeviceKey, GroupKey, GroupState};
use taco_node_runner::session_host::{SessionConfig, SessionHost, project_git_dir};
use taco_session::{GroupCrypto, IdentityCrypto};

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taco-host-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Waits for a log line that contains `needle`.
fn wait_for(lines: &Receiver<String>, needle: &str) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        if let Ok(line) = lines.recv_timeout(Duration::from_millis(200)) {
            let hit = line.contains(needle);
            seen.push(line);
            if hit {
                return seen;
            }
        }
    }
    panic!("no log line with `{needle}`; saw {seen:#?}");
}

fn host(crypto: Arc<IdentityCrypto>, workdir: &Path, remote: &Path) -> (SessionHost, Receiver<String>) {
    let (tx, rx) = mpsc::channel();
    let cfg = SessionConfig {
        workdir: workdir.to_owned(),
        remote: remote.to_string_lossy().into_owned(),
        git_dir: project_git_dir(workdir, workdir.join(".git")),
        token: None,
    };
    let host = SessionHost::start(crypto, cfg, move |line| {
        let _ = tx.send(line);
    })
    .unwrap();
    (host, rx)
}

#[test]
fn a_host_pushes_a_snapshot_and_releases_and_another_host_restores_it() {
    let bare = temp("bare");
    git(&bare, &["init", "-q", "--bare", "-b", "main"]);
    let seed = temp("seed");
    git(&seed, &["init", "-q", "-b", "main"]);
    std::fs::write(seed.join("readme.txt"), "project\n").unwrap();
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-q", "-m", "seed"]);
    git(&seed, &["push", "-q", bare.to_str().unwrap(), "main"]);
    let (a_dir, b_dir) = (temp("a"), temp("b"));
    for d in [&a_dir, &b_dir] {
        let _ = std::fs::remove_dir_all(d);
        git(&seed, &["clone", "-q", bare.to_str().unwrap(), d.to_str().unwrap()]);
    }

    let group_key = GroupKey::generate();
    let (key_a, key_b) = (DeviceKey::generate(), DeviceKey::generate());
    let mut state = GroupState::create(&group_key, &key_a, "a", 1).unwrap();
    state.add_device(&group_key, key_b.id(), "b", 2).unwrap();
    let state = Arc::new(RwLock::new(state));
    let crypto_a = Arc::new(IdentityCrypto::new(key_a, state.clone()));
    let crypto_b = Arc::new(IdentityCrypto::new(key_b, state));
    let group = crypto_a.group().to_owned();

    let (host_a, log_a) = host(crypto_a, &a_dir, &bare);
    wait_for(&log_a, "session: open");
    std::fs::write(a_dir.join("work.txt"), "written on a\n").unwrap();
    let taken = host_a.snapshot_now().unwrap();
    assert!(taken.is_some(), "the new file is a change");
    wait_for(&log_a, "session: snapshot");
    host_a.stop();
    let after_stop: Vec<String> = log_a.try_iter().collect();
    assert!(after_stop.iter().any(|l| l.contains("lease released")), "{after_stop:#?}");

    // The remote holds the snapshot chain and the session refs.
    let refs = git(&bare, &["for-each-ref", "--format=%(refname)", &format!("refs/taco/{group}")]);
    assert!(refs.contains(&format!("refs/taco/{group}/wip/main")), "{refs}");
    assert!(refs.contains("/lease") && refs.contains("/session"), "{refs}");
    let on_remote = git(&bare, &["show", &format!("refs/taco/{group}/wip/main:work.txt")]);
    assert_eq!(on_remote, "written on a");

    // The second device opens the session and has the file without having been told.
    let (host_b, log_b) = host(crypto_b, &b_dir, &bare);
    let lines = wait_for(&log_b, "session: open");
    assert!(lines.last().unwrap().contains("restored"), "{lines:#?}");
    assert_eq!(std::fs::read_to_string(b_dir.join("work.txt")).unwrap().replace("\r\n", "\n"), "written on a\n");
    host_b.stop();

    for d in [bare, seed, a_dir, b_dir] {
        let _ = std::fs::remove_dir_all(d);
    }
}
