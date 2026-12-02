//! The adapter for desktop machines: it shells out to `git`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use super::{Auth, Fetched, GitSessionStore, Kind, Object, ObjectId, check_remote_url, commands_for, find_conflict};
use crate::{RefUpdate, SessionStore, StoreError};

/// Pushes with `git push --atomic --force-with-lease=<ref>:<expected>` from a local git
/// directory that holds the objects. Staged objects are written into that directory with
/// `git hash-object -w`, so they stay there across failed writes.
pub struct GitCliStore {
    url: String,
    auth: Auth,
    git_dir: PathBuf,
    git: String,
}

/// Keeps git from opening a console window when the process has no console (the tray on
/// Windows). Nothing elsewhere.
fn quiet(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

impl GitCliStore {
    /// `git_dir` is a git directory (a bare repository, or `.git` of a project) and is created
    /// as a bare repository if it does not exist yet.
    pub fn new(url: impl Into<String>, auth: Auth, git_dir: impl AsRef<Path>) -> Result<Self, StoreError> {
        let url: String = url.into();
        check_remote_url(&url).map_err(StoreError::Invalid)?;
        let store = Self { url, auth, git_dir: git_dir.as_ref().to_path_buf(), git: "git".to_string() };
        if !store.git_dir.join("HEAD").exists() {
            let out = quiet(Command::new(&store.git).args(["init", "--bare", "-q"]).arg(&store.git_dir))
                .output()
                .map_err(|e| StoreError::Unavailable(format!("cannot run git: {e}")))?;
            if !out.status.success() {
                return Err(StoreError::Unavailable(format!("git init: {}", text(&out.stderr))));
            }
        }
        Ok(store)
    }

    /// Uses another git program, for example a full path.
    pub fn with_git_program(mut self, program: impl Into<String>) -> Self {
        self.git = program.into();
        self
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.git);
        quiet(&mut cmd);
        cmd.arg("--git-dir").arg(&self.git_dir).env("GIT_TERMINAL_PROMPT", "0");
        if let Some(header) = self.auth.header() {
            // Through the environment, not the arguments: arguments show up in process lists.
            cmd.env("GIT_CONFIG_COUNT", "2")
                .env("GIT_CONFIG_KEY_0", "http.extraHeader")
                .env("GIT_CONFIG_VALUE_0", format!("Authorization: {header}"))
                .env("GIT_CONFIG_KEY_1", "credential.helper")
                .env("GIT_CONFIG_VALUE_1", "");
        }
        cmd
    }

    fn run(&self, mut cmd: Command, what: &str) -> Result<Output, StoreError> {
        cmd.stdin(Stdio::null()).output().map_err(|e| StoreError::Unavailable(format!("{what}: cannot run git: {e}")))
    }

    fn ls_remote(&self, pattern: &str) -> Result<Vec<(String, ObjectId)>, StoreError> {
        let mut cmd = self.command();
        cmd.args(["ls-remote", "--refs", &self.url, pattern]);
        let out = self.run(cmd, "ls-remote")?;
        if !out.status.success() {
            return Err(StoreError::Unavailable(format!("ls-remote: {}", text(&out.stderr))));
        }
        let mut refs = Vec::new();
        for line in text(&out.stdout).lines() {
            let (hex, name) =
                line.split_once('\t').ok_or_else(|| StoreError::Unavailable("odd ls-remote line".into()))?;
            let id = ObjectId::from_hex(hex).ok_or_else(|| StoreError::Unavailable("odd id in ls-remote".into()))?;
            refs.push((name.to_string(), id));
        }
        Ok(refs)
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_string()
}

impl GitSessionStore for GitCliStore {
    fn stage(&self, objects: &[Object]) -> Result<(), StoreError> {
        for o in objects {
            let mut cmd = self.command();
            cmd.args(["hash-object", "-w", "-t", o.kind.as_str(), "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd.spawn().map_err(|e| StoreError::Unavailable(format!("cannot run git: {e}")))?;
            child
                .stdin
                .take()
                .expect("piped")
                .write_all(&o.data)
                .map_err(|e| StoreError::Unavailable(e.to_string()))?;
            let out = child.wait_with_output().map_err(|e| StoreError::Unavailable(e.to_string()))?;
            if !out.status.success() || text(&out.stdout) != o.id().to_hex() {
                return Err(StoreError::Unavailable(format!("git hash-object: {}", text(&out.stderr))));
            }
        }
        Ok(())
    }

    fn clear_staged(&self) {
        // Objects live in the local git directory; `git gc` drops them when nothing refers to them.
    }

    fn fetch(&self, refs: &[String], have: &[ObjectId]) -> Result<Fetched, StoreError> {
        // A push between the list of refs and the request for objects makes the server refuse the
        // old tip ("not our ref"). That is a ref that moved: list again, a few times.
        for _ in 1..FETCH_ATTEMPTS {
            match self.fetch_once(refs, have) {
                Err(StoreError::Conflict(_)) => continue,
                other => return other,
            }
        }
        self.fetch_once(refs, have)
    }
}

/// How often a fetch starts over when a ref moved while it ran.
const FETCH_ATTEMPTS: usize = 3;

impl GitCliStore {
    fn fetch_once(&self, refs: &[String], have: &[ObjectId]) -> Result<Fetched, StoreError> {
        let remote = self.ls_remote("refs/*")?;
        let mut tips = Vec::new();
        for name in refs {
            let id = remote
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, id)| *id)
                .ok_or_else(|| StoreError::Unavailable(format!("ref {name} does not exist on the server")))?;
            tips.push((name.clone(), id));
        }
        // Fetch into scratch refs, so the objects are in the local directory, then list and read them.
        let scratch: Vec<String> = (0..tips.len()).map(|i| format!("refs/taco-fetch/{i}")).collect();
        let result = self.fetch_into(&mut tips, &scratch, have);
        for r in &scratch {
            let mut cmd = self.command();
            cmd.args(["update-ref", "-d", r]);
            let _ = self.run(cmd, "update-ref");
        }
        Ok(Fetched { tips, objects: result? })
    }
}

impl GitCliStore {
    fn fetch_into(
        &self,
        tips: &mut [(String, ObjectId)],
        scratch: &[String],
        have: &[ObjectId],
    ) -> Result<Vec<Object>, StoreError> {
        let mut cmd = self.command();
        cmd.args(["fetch", "--no-tags", "--quiet", &self.url]);
        for ((name, _), dest) in tips.iter().zip(scratch) {
            cmd.arg(format!("+{name}:{dest}"));
        }
        let out = self.run(cmd, "fetch")?;
        if !out.status.success() {
            let why = text(&out.stderr);
            return Err(if why.contains("not our ref") {
                StoreError::Conflict(format!("a ref moved while it was fetched ({})", why.trim()))
            } else {
                StoreError::Unavailable(format!("git fetch: {why}"))
            });
        }
        // `git fetch` listed the refs itself: what it brought is the tip as of that list, which
        // can be newer than the one `ls-remote` showed.
        for ((_, id), dest) in tips.iter_mut().zip(scratch) {
            let mut cmd = self.command();
            cmd.args(["rev-parse", "--verify", "-q", dest]);
            let out = self.run(cmd, "rev-parse")?;
            if let Some(now) = ObjectId::from_hex(text(&out.stdout).trim()) {
                *id = now;
            }
        }
        let mut list = self.command();
        list.args(["rev-list", "--objects"]);
        for (_, id) in tips {
            list.arg(id.to_hex());
        }
        list.arg("--not");
        for h in have {
            let mut probe = self.command();
            probe.args(["cat-file", "-e", &h.to_hex()]);
            if self.run(probe, "cat-file")?.status.success() {
                list.arg(h.to_hex());
            }
        }
        let out = self.run(list, "rev-list")?;
        if !out.status.success() {
            return Err(StoreError::Unavailable(format!("git rev-list: {}", text(&out.stderr))));
        }
        let ids: Vec<String> =
            text(&out.stdout).lines().filter_map(|l| l.split(' ').next()).map(str::to_string).collect();
        self.read_objects(&ids)
    }

    fn read_objects(&self, ids: &[String]) -> Result<Vec<Object>, StoreError> {
        use std::io::Read;
        let unavailable = |e: String| StoreError::Unavailable(format!("git cat-file: {e}"));
        let mut cmd = self.command();
        cmd.args(["cat-file", "--batch"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| unavailable(e.to_string()))?;
        let mut stdin = child.stdin.take().expect("piped");
        let input: String = ids.iter().map(|i| format!("{i}\n")).collect();
        // A thread feeds the ids, so a long list cannot block against a full output pipe.
        let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
        let mut all = Vec::new();
        child.stdout.take().expect("piped").read_to_end(&mut all).map_err(|e| unavailable(e.to_string()))?;
        let _ = writer.join();
        let _ = child.wait();
        let mut objects = Vec::new();
        let mut rest = &all[..];
        while !rest.is_empty() {
            let nl = rest.iter().position(|b| *b == b'\n').ok_or_else(|| unavailable("truncated".into()))?;
            let head = String::from_utf8_lossy(&rest[..nl]).into_owned();
            let parts: Vec<&str> = head.split(' ').collect();
            if parts.len() != 3 {
                return Err(unavailable(format!("unexpected line {head:?}")));
            }
            let size: usize = parts[2].parse().map_err(|_| unavailable("bad size".into()))?;
            let kind = match parts[1] {
                "commit" => Kind::Commit,
                "tree" => Kind::Tree,
                "blob" => Kind::Blob,
                other => return Err(unavailable(format!("object type {other}"))),
            };
            let data = rest.get(nl + 1..nl + 1 + size).ok_or_else(|| unavailable("truncated object".into()))?;
            objects.push(Object::new(kind, data.to_vec()));
            rest = rest.get(nl + 2 + size..).ok_or_else(|| unavailable("truncated".into()))?;
        }
        Ok(objects)
    }
}

impl SessionStore for GitCliStore {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let refs = self.ls_remote(name)?;
        Ok(refs.into_iter().find(|(n, _)| n == name).map(|(_, id)| id.to_vec()))
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        let mut names: Vec<String> = self
            .ls_remote(&format!("{prefix}*"))?
            .into_iter()
            .map(|(n, _)| n)
            .filter(|n| n.starts_with(prefix))
            .collect();
        names.sort();
        Ok(names)
    }

    fn write(&self, updates: &[RefUpdate]) -> Result<(), StoreError> {
        let commands = commands_for(updates)?;
        let mut cmd = self.command();
        cmd.args(["push", "--atomic", "--porcelain", "--no-verify", &self.url]);
        // An explicit lease per ref. Git treats a ref with an explicit lease as forced, so no `+`.
        for c in &commands {
            let expected = if c.old.is_zero() { String::new() } else { c.old.to_hex() };
            cmd.arg(format!("--force-with-lease={}:{}", c.name, expected));
        }
        for c in &commands {
            if c.new.is_zero() {
                cmd.arg(format!(":{}", c.name));
            } else {
                cmd.arg(format!("{}:{}", c.new, c.name));
            }
        }
        let out = self.run(cmd, "push")?;
        if out.status.success() {
            return Ok(());
        }
        if let Ok(now) = self.ls_remote("refs/*")
            && let Some(name) = find_conflict(updates, |n| now.iter().find(|(r, _)| r == n).map(|(_, id)| *id))
        {
            return Err(StoreError::Conflict(name));
        }
        let detail = text(&out.stderr);
        Err(StoreError::Unavailable(format!("git push failed: {}", detail.lines().last().unwrap_or(""))))
    }
}
