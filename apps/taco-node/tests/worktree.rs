//! Warm worktrees and the executor: a snapshot is fetched from a remote the node has never seen,
//! the next snapshot is laid over the same worktree and `target/` survives, files of the old
//! snapshot go, and a cancelled task ends.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use taco_exec::{SnapshotSource, Task, TaskId, WorkKind};
use taco_node_runner::executor::Executor;
use taco_node_runner::worktree::WarmWorktrees;
use taco_policy::NodeId;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taco-wt-{name}-{}", std::process::id()));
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

fn commit(repo: &Path, file: &str, text: &str) -> String {
    std::fs::write(repo.join(file), text).unwrap();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", file]);
    git(repo, &["rev-parse", "HEAD"])
}

fn task(id: u64, snapshot: &str, remote: &Path, program: &str, args: &[&str]) -> Task {
    Task::new(id, "demo", snapshot, WorkKind::Test, taco_exec::Command::new(program, args))
        .with_source(SnapshotSource { remote: remote.to_string_lossy().into_owned(), refname: None })
}

#[test]
fn a_new_snapshot_is_laid_over_the_worktree_and_target_stays() {
    let repo = temp("src");
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    let one = commit(&repo, "a.txt", "first\n");
    let root = temp("root");
    let trees = WarmWorktrees::new(&root, BTreeMap::new(), None);

    let first = trees.prepare(&task(1, &one, &repo, "git", &[])).unwrap();
    assert!(!first.warm);
    assert_eq!(git(&first.path, &["rev-parse", "HEAD"]), one);
    // A build leaves target/, and a stray file the snapshot does not have.
    std::fs::create_dir_all(first.path.join("target")).unwrap();
    std::fs::write(first.path.join("target/artifact"), "built").unwrap();
    std::fs::write(first.path.join("stray.txt"), "left by a run").unwrap();
    drop(first);

    // A second snapshot: a.txt is gone, b.txt is new.
    std::fs::remove_file(repo.join("a.txt")).unwrap();
    let two = commit(&repo, "b.txt", "second\n");
    let second = trees.prepare(&task(2, &two, &repo, "git", &[])).unwrap();
    assert!(second.warm, "target/ was there");
    assert_eq!(git(&second.path, &["rev-parse", "HEAD"]), two);
    assert!(second.path.join("target/artifact").is_file(), "target/ survives");
    assert!(second.path.join("b.txt").is_file());
    assert!(!second.path.join("a.txt").exists() && !second.path.join("stray.txt").exists());
    drop(second);

    // Running the first snapshot again needs no fetch.
    let again = trees.prepare(&task(3, &one, &repo, "git", &[])).unwrap();
    assert_eq!(again.note, "snapshot already here");
    drop(again);
    // A snapshot that is not on the remote is an error that says so, not a stale checkout.
    let missing = "0123456789abcdef0123456789abcdef01234567";
    let err = trees.prepare(&task(4, missing, &repo, "git", &[])).err().expect("an error");
    assert!(err.contains("git fetch") || err.contains("snapshot"), "{err}");
    for d in [repo, root] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[test]
fn a_node_uses_its_own_remote_for_a_project_when_it_has_one() {
    let repo = temp("own-src");
    git(&repo, &["init", "-q"]);
    let one = commit(&repo, "a.txt", "x\n");
    let root = temp("own-root");
    let mut remotes = BTreeMap::new();
    remotes.insert("demo".to_owned(), repo.to_string_lossy().into_owned());
    let trees = WarmWorktrees::new(&root, remotes, None);
    // The announcer named a path that does not exist on this machine.
    let nowhere = Path::new("/definitely/not/here.git");
    let prepared = trees.prepare(&task(1, &one, nowhere, "git", &[])).unwrap();
    assert_eq!(git(&prepared.path, &["rev-parse", "HEAD"]), one);
    drop(prepared);
    for d in [repo, root] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[test]
fn the_executor_streams_output_reports_the_exit_code_and_cancels() {
    let repo = temp("exec-src");
    git(&repo, &["init", "-q"]);
    let one = commit(&repo, "a.txt", "x\n");
    let root = temp("exec-root");
    let trees = Arc::new(WarmWorktrees::new(&root, BTreeMap::new(), None));
    let exec = Executor::with_options(NodeId::new("n"), 8, trees, Duration::from_millis(800), false);

    let mut out = Vec::new();
    let report = exec.run(&task(1, &one, &repo, "git", &["rev-parse", "HEAD"]), &mut |b| out.extend_from_slice(b));
    assert_eq!(report.exit_code, 0, "{}", report.tail);
    assert!(String::from_utf8_lossy(&out).contains(&one));
    assert!(!report.cancelled && !report.warm);

    let failing = exec.run(&task(2, &one, &repo, "git", &["no-such-subcommand"]), &mut |_| {});
    assert_ne!(failing.exit_code, 0);

    // Cancel a long task from another thread, as the announcer's Ctrl+C does.
    let (program, args): (&str, Vec<&str>) =
        if cfg!(windows) { ("ping", vec!["-n", "60", "127.0.0.1"]) } else { ("sleep", vec!["60"]) };
    let long = task(3, &one, &repo, program, &args);
    let canceller = {
        let exec = exec.clone();
        std::thread::spawn(move || {
            while !exec.is_running(TaskId(3)) {
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_millis(1500));
            exec.cancel(TaskId(3));
        })
    };
    let started = Instant::now();
    let report = exec.run(&long, &mut |_| {});
    canceller.join().unwrap();
    assert!(report.cancelled);
    assert!(started.elapsed() < Duration::from_secs(30), "{:?}", started.elapsed());
    assert!(!exec.is_running(TaskId(3)), "the slot is cleared");
    for d in [repo, root] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[test]
fn a_remote_named_by_another_device_must_be_encrypted_and_cannot_run_a_program() {
    let root = temp("policy-root");
    let trees = WarmWorktrees::new(&root, BTreeMap::new(), None);
    let oid = "0123456789abcdef0123456789abcdef01234567";
    for remote in ["http://192.0.2.10/demo.git", "git://192.0.2.10/demo.git", "ext::sh -c touch% /tmp/pwned"] {
        let mut t = Task::new(9, "demo", oid, WorkKind::Test, taco_exec::Command::new("git", &[]));
        t = t.with_source(SnapshotSource { remote: remote.to_owned(), refname: None });
        let err = match trees.prepare(&t) {
            Err(e) => e,
            Ok(_) => panic!("{remote} was fetched from"),
        };
        assert!(err.contains("snapshot remote") && err.contains("refused"), "{remote}: {err}");
    }
    let _ = std::fs::remove_dir_all(&root);
}
