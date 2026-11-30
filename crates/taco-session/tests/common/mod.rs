//! The scenario both adapters must pass, on a local server and on GitHub.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use taco_session::git::{GitSessionStore, ObjectId, Snapshot, build_snapshot};
use taco_session::{RefUpdate, SessionStore, StoreError};

pub fn random_group() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().subsec_nanos();
    format!("spike-{}{:05}", nanos % 100_000, std::process::id() % 100_000)
}

pub fn snap(files: &[(&str, &str)], parents: &[ObjectId], msg: &str) -> Snapshot {
    let map: BTreeMap<String, Vec<u8>> = files.iter().map(|(p, c)| (p.to_string(), c.as_bytes().to_vec())).collect();
    build_snapshot(&map, parents, msg, 1_700_000_000).unwrap()
}

fn assert_conflict(r: Result<(), StoreError>, name: &str) {
    match r {
        Err(StoreError::Conflict(n)) => assert_eq!(n, name, "the conflict names the wrong ref"),
        other => panic!("expected a conflict on {name}, got {other:?}"),
    }
}

/// `observe` reads a ref by a path independent of the store under test.
///
/// Steps: create refs, conditional update, rejected update that changes nothing,
/// non-fast-forward with a lease, rejected create-over-existing, delete.
pub fn scenario(store: &dyn GitSessionStore, group: &str, observe: &dyn Fn(&str) -> Option<String>) {
    let lease = format!("refs/taco/{group}/lease");
    let wip = format!("refs/taco/{group}/wip/main");
    let prefix = format!("refs/taco/{group}/");
    let hex = |id: ObjectId| Some(id.to_hex());

    // 1. create two refs in one push
    let a1 = snap(&[("src/main.rs", "fn main() {}\n"), ("README", "one\n")], &[], "lease 1");
    let w1 = snap(&[("src/main.rs", "fn main() { 1 }\n"), ("src/lib.rs", "")], &[], "wip 1");
    store.stage(&a1.objects).unwrap();
    store.stage(&w1.objects).unwrap();
    store
        .write(&[RefUpdate::create(&lease, a1.commit.to_vec()), RefUpdate::create(&wip, w1.commit.to_vec())])
        .expect("create two refs");
    assert_eq!(observe(&lease), hex(a1.commit));
    assert_eq!(observe(&wip), hex(w1.commit));
    assert_eq!(store.read(&lease).unwrap(), Some(a1.commit.to_vec()));
    assert_eq!(store.list(&prefix).unwrap(), vec![lease.clone(), wip.clone()]);
    assert_eq!(store.read(&format!("{prefix}nothing")).unwrap(), None);

    // 2. conditional update with the right expected values
    let a2 = snap(&[("src/main.rs", "fn main() { 2 }\n"), ("README", "one\n")], &[a1.commit], "lease 2");
    let w2 = snap(&[("src/main.rs", "fn main() { 3 }\n"), ("src/lib.rs", "")], &[w1.commit], "wip 2");
    store.stage(&a2.objects).unwrap();
    store.stage(&w2.objects).unwrap();
    store
        .write(&[
            RefUpdate::update(&lease, a1.commit.to_vec(), a2.commit.to_vec()),
            RefUpdate::update(&wip, w1.commit.to_vec(), w2.commit.to_vec()),
        ])
        .expect("conditional update");
    assert_eq!(observe(&lease), hex(a2.commit));
    assert_eq!(observe(&wip), hex(w2.commit));

    // 3. one stale expected value: the whole write fails and nothing moves
    let a3 = snap(&[("README", "three\n")], &[a2.commit], "lease 3");
    let w3 = snap(&[("README", "three\n"), ("x", "y")], &[w2.commit], "wip 3");
    store.stage(&a3.objects).unwrap();
    store.stage(&w3.objects).unwrap();
    let r = store.write(&[
        RefUpdate::update(&lease, a1.commit.to_vec(), a3.commit.to_vec()), // stale: lease is at a2
        RefUpdate::update(&wip, w2.commit.to_vec(), w3.commit.to_vec()),   // right
    ]);
    assert_conflict(r, &lease);
    assert_eq!(observe(&lease), hex(a2.commit), "lease moved although the write failed");
    assert_eq!(observe(&wip), hex(w2.commit), "the innocent ref moved although the write failed");
    // and the same write with the right values goes through after the failure
    store
        .write(&[
            RefUpdate::update(&lease, a2.commit.to_vec(), a3.commit.to_vec()),
            RefUpdate::update(&wip, w2.commit.to_vec(), w3.commit.to_vec()),
        ])
        .expect("retry after a rejected write");
    assert_eq!(observe(&lease), hex(a3.commit));
    assert_eq!(observe(&wip), hex(w3.commit));

    // 4. non-fast-forward with a lease: wip jumps to a commit with no common history
    let u = snap(&[("unrelated", "history\n")], &[], "unrelated");
    store.stage(&u.objects).unwrap();
    store
        .write(&[RefUpdate::update(&wip, w3.commit.to_vec(), u.commit.to_vec())])
        .expect("non-fast-forward with a lease");
    assert_eq!(observe(&wip), hex(u.commit));
    // creating a ref that exists is a conflict as well
    let r = store.write(&[RefUpdate::create(&wip, w1.commit.to_vec())]);
    assert_conflict(r, &wip);
    assert_eq!(observe(&wip), hex(u.commit));

    // 5. delete: a stale expected value deletes nothing, the right one deletes both
    let r = store.write(&[
        RefUpdate::delete(&lease, a3.commit.to_vec()),
        RefUpdate::delete(&wip, w3.commit.to_vec()), // stale: wip is at u
    ]);
    assert_conflict(r, &wip);
    assert_eq!(observe(&lease), hex(a3.commit), "lease deleted although the write failed");
    assert_eq!(observe(&wip), hex(u.commit));
    store
        .write(&[RefUpdate::delete(&lease, a3.commit.to_vec()), RefUpdate::delete(&wip, u.commit.to_vec())])
        .expect("delete both");
    assert_eq!(observe(&lease), None);
    assert_eq!(observe(&wip), None);
    assert!(store.list(&prefix).unwrap().is_empty());
}

/// Deletes whatever is left under the prefix, so a failed run leaves nothing behind.
pub fn cleanup(store: &dyn SessionStore, prefix: &str) {
    if let Ok(names) = store.list(prefix) {
        for n in names {
            if let Ok(Some(v)) = store.read(&n) {
                let _ = store.write(&[RefUpdate::delete(&n, v)]);
            }
        }
    }
}

// ----- a bare repository behind `git http-backend` (needs git and python3) -----

pub struct Server {
    child: Child,
    pub root: PathBuf,
    pub port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub fn have(program: &str) -> bool {
    Command::new(program).arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

pub fn python() -> Option<&'static str> {
    ["python3", "python"].into_iter().find(|p| have(p))
}

pub fn git(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new("git").arg("--git-dir").arg(dir).args(args).output().unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn start(name: &str) -> Option<(Server, PathBuf)> {
    let py = python();
    if !have("git") || py.is_none() {
        assert!(std::env::var_os("TACO_REQUIRE_GIT").is_none(), "git or python3 missing");
        eprintln!("skipped: git or python3 not found");
        return None;
    }
    let root = option_env!("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let bare = root.join("repo.git");
    assert!(
        Command::new("git")
            .args(["init", "--bare", "-q", "--initial-branch=main"])
            .arg(&bare)
            .status()
            .unwrap()
            .success()
    );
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

pub fn url(server: &Server) -> String {
    format!("http://127.0.0.1:{}/repo.git", server.port)
}

pub fn observer(bare: PathBuf) -> impl Fn(&str) -> Option<String> {
    move |name| {
        let (ok, out) = git(&bare, &["rev-parse", "--verify", "-q", name]);
        ok.then_some(out)
    }
}

// ----- a test implementation of GroupCrypto (fake keys, fake data) -----

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use sha1::{Digest, Sha1};
use taco_session::{CryptoError, DeviceId, GroupCrypto};

/// The device list of a test group. Removing a device is a revocation.
pub struct TestGroup {
    id: String,
    devices: Mutex<HashSet<String>>,
}

impl TestGroup {
    pub fn new(devices: &[&str]) -> Arc<Self> {
        Arc::new(Self { id: random_group(), devices: Mutex::new(devices.iter().map(|d| d.to_string()).collect()) })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn revoke(&self, device: &str) {
        self.devices.lock().unwrap().remove(device);
    }

    pub fn device(self: &Arc<Self>, name: &str) -> Arc<TestCrypto> {
        Arc::new(TestCrypto { group: self.clone(), device: DeviceId(name.to_string()) })
    }
}

/// Signatures are SHA-1 over a per-device fake secret; the "encryption" is a XOR with a keystream
/// from the group id. Enough to check that the session code signs, verifies, encrypts and
/// decrypts through the interface. Not cryptography.
pub struct TestCrypto {
    group: Arc<TestGroup>,
    device: DeviceId,
}

fn sign_with(device: &str, bytes: &[u8]) -> Vec<u8> {
    let mut h = Sha1::new();
    h.update(format!("test-secret-of-{device}").as_bytes());
    h.update(bytes);
    h.finalize().to_vec()
}

fn keystream_xor(group: &str, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for (i, chunk) in data.chunks(20).enumerate() {
        let block = Sha1::digest(format!("{group}/{i}").as_bytes());
        out.extend(chunk.iter().zip(block.iter()).map(|(a, b)| a ^ b));
    }
    out
}

impl GroupCrypto for TestCrypto {
    fn group(&self) -> &str {
        &self.group.id
    }

    fn device(&self) -> &DeviceId {
        &self.device
    }

    fn sign(&self, bytes: &[u8]) -> Vec<u8> {
        sign_with(&self.device.0, bytes)
    }

    fn verify(&self, signer: &DeviceId, bytes: &[u8], signature: &[u8]) -> bool {
        self.group.devices.lock().unwrap().contains(&signer.0) && sign_with(&signer.0, bytes) == signature
    }

    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let mut out = b"AGE-TEST\0".to_vec();
        out.extend(keystream_xor(&self.group.id, plaintext));
        Ok(out)
    }

    fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let body =
            ciphertext.strip_prefix(b"AGE-TEST\0").ok_or_else(|| CryptoError("not encrypted to this group".into()))?;
        Ok(keystream_xor(&self.group.id, body))
    }
}

// ----- working trees: a seeded project repository and device clones -----

/// Runs git in a working tree and returns its stdout. Panics on failure.
pub fn wgit(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

pub fn write(dir: &Path, rel: &str, content: &str) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, content).unwrap();
}

pub fn read(dir: &Path, rel: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(rel)).ok()
}

pub struct Fixture {
    pub server: Server,
    pub bare: PathBuf,
    pub url: String,
}

/// A bare repository behind http-backend that holds a project with one commit on `main`.
pub fn fixture(name: &str) -> Option<Fixture> {
    let (server, bare) = start(name)?;
    let url = url(&server);
    let seed = server.root.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    wgit(&seed, &["init", "-q", "-b", "main"]);
    wgit(&seed, &["config", "user.name", "Test User"]);
    wgit(&seed, &["config", "user.email", "me@example.invalid"]);
    write(&seed, ".gitignore", "*.log\n/build/\n");
    write(&seed, "src/main.rs", "fn main() {}\n");
    write(&seed, "src/lib.rs", "pub fn lib() {}\n");
    write(&seed, "README.md", "readme\n");
    wgit(&seed, &["add", "-A"]);
    wgit(&seed, &["commit", "-q", "-m", "init"]);
    wgit(&seed, &["push", "-q", &url, "main:main"]);
    Some(Fixture { server, bare, url })
}

/// A device's clone of the project.
pub fn clone_device(fx: &Fixture, name: &str) -> PathBuf {
    clone_device_with(fx, name, "false")
}

/// A device's clone with the given `core.autocrlf`, so that a test does not depend on the
/// machine's git configuration (Git for Windows defaults to `true`).
pub fn clone_device_with(fx: &Fixture, name: &str, autocrlf: &str) -> PathBuf {
    let dir = fx.server.root.join(name);
    let out = Command::new("git")
        .args(["clone", "-q", "-c", &format!("core.autocrlf={autocrlf}")])
        .arg(&fx.url)
        .arg(&dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "clone: {}", String::from_utf8_lossy(&out.stderr));
    wgit(&dir, &["config", "user.name", "Test User"]);
    wgit(&dir, &["config", "user.email", "me@example.invalid"]);
    dir
}
