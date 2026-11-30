//! Both adapters against a bare repository served by `git http-backend`.
//! Needs `git` and `python3` on the PATH; the test says so and passes when they are missing
//! only if TACO_REQUIRE_GIT is unset.

mod common;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use taco_session::git::{Auth, GitCliStore, HttpStore};

struct Server {
    child: Child,
    root: PathBuf,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn have(program: &str) -> bool {
    Command::new(program).arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn python() -> Option<&'static str> {
    ["python3", "python"].into_iter().find(|p| have(p))
}

fn git(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new("git").arg("--git-dir").arg(dir).args(args).output().unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn start(name: &str) -> Option<(Server, PathBuf)> {
    let py = python();
    if !have("git") || py.is_none() {
        assert!(std::env::var_os("TACO_REQUIRE_GIT").is_none(), "git or python3 missing");
        eprintln!("skipped: git or python3 not found");
        return None;
    }
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let bare = root.join("repo.git");
    assert!(Command::new("git").args(["init", "--bare", "-q"]).arg(&bare).status().unwrap().success());
    git(&bare, &["config", "http.receivepack", "true"]);
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/http_backend.py");
    let mut child = Command::new(py.unwrap())
        .arg(script)
        .arg(&root)
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the http-backend wrapper");
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port: u16 = line.trim().parse().expect("the wrapper prints its port");
    Some((Server { child, root, port }, bare))
}

fn url(server: &Server) -> String {
    format!("http://127.0.0.1:{}/repo.git", server.port)
}

fn observer(bare: PathBuf) -> impl Fn(&str) -> Option<String> {
    move |name| {
        let (ok, out) = git(&bare, &["rev-parse", "--verify", "-q", name]);
        ok.then_some(out)
    }
}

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
