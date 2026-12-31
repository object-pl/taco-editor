//! Publishing an agent's branch from the node that hosts it: `git push -u <remote> agent/<name>`
//! and, when the GitHub CLI `gh` is installed on the node, `gh pr create`. Both leave the
//! machine, so the editor asks for a confirmation first; this module only does what it is told.
//!
//! The push includes what Review shows: work the agent has not committed is committed on its
//! branch first, with the message Accept uses. The pull request needs the branch on the remote
//! at its current tip, so it is a separate step after a push and never pushes by itself.
//!
//! `gh` signs in on its own (`gh auth login` on the node); Taco never passes it a token.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{AgentError, Result};
use crate::review::{self, git_as, identity_args};
use crate::worktree::git;

/// How long `git push` and `gh pr create` may run before they are stopped.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// The remote a session publishes to when the device names none and the repository has it.
pub const DEFAULT_REMOTE: &str = "origin";

/// What the confirmation dialog shows before a push or a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishInfo {
    pub agent: String,
    /// The remote the action would use; `None` when the repository has no remote.
    pub remote: Option<String>,
    /// Where the remote points (`git remote get-url`), for the person to check.
    pub remote_url: String,
    /// Every remote of the repository, for choosing another one.
    pub remotes: Vec<String>,
    /// `agent/<name>`.
    pub branch: String,
    /// The branch a pull request would target.
    pub base: String,
    /// Commits a push would send: against the remote's copy of the branch, or against `base`
    /// when the branch was never pushed to this remote.
    pub ahead: usize,
    /// Files the agent changed and did not commit; a push commits them first.
    pub uncommitted: usize,
    /// The remote has the branch at its current tip (as of the last push or fetch).
    pub pushed: bool,
    /// `gh` was found on the node.
    pub gh: bool,
}

/// What a push came to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pushed {
    pub remote: String,
    pub branch: String,
    /// The pushed tip, abbreviated.
    pub commit: String,
    /// Files that were committed before the push (0 when the worktree was clean).
    pub committed_files: usize,
}

/// A pull request `gh` created.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub url: String,
    pub base: String,
    pub branch: String,
}

/// Where one session's work lies on the node.
pub struct Session<'a> {
    pub agent: &'a str,
    /// Shown as the pull request's title when the branch has several commits.
    pub title: &'a str,
    pub repo: &'a Path,
    pub worktree: &'a Path,
    pub branch: &'a str,
    /// The base the session started from (`StartSpec::base`, a branch or a commit).
    pub started_from: &'a str,
}

/// A remote name as git allows it and as nothing would read as an option.
pub fn validate_remote(remote: &str) -> Result<()> {
    let ok = !remote.is_empty()
        && remote.len() <= 100
        && !remote.starts_with(['-', '.', '/'])
        && !remote.contains("..")
        && remote.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'));
    if ok { Ok(()) } else { Err(AgentError::Protocol(format!("`{remote}` is not a remote name"))) }
}

fn remotes(repo: &Path) -> Result<Vec<String>> {
    Ok(git(repo, &["remote"])?.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect())
}

fn remote_url(repo: &Path, remote: &str) -> Result<String> {
    validate_remote(remote)?;
    git(repo, &["remote", "get-url", remote])
        .map(|u| u.trim().to_owned())
        .map_err(|_| AgentError::Protocol(format!("the repository has no remote `{remote}`")))
}

fn resolve(repo: &Path, r: &str) -> Option<String> {
    git(repo, &["rev-parse", "--verify", "--quiet", r]).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// The branch a pull request targets: the branch the session started from, or the branch
/// checked out in the repository when the session started from a commit or a remote branch.
pub fn base_branch(repo: &Path, started_from: &str) -> Result<String> {
    if !started_from.is_empty()
        && !started_from.starts_with('-')
        && resolve(repo, &format!("refs/heads/{started_from}")).is_some()
    {
        return Ok(started_from.to_owned());
    }
    review::current_branch(repo)
}

/// Stages the worktree (as Review does) and counts the files that differ from its last commit.
fn uncommitted(worktree: &Path) -> Result<usize> {
    git(worktree, &["add", "-A"])?;
    let out = git(worktree, &["diff", "--cached", "--name-only", "-z", "HEAD"])?;
    Ok(out.split('\0').filter(|p| !p.is_empty()).count())
}

fn count(repo: &Path, range: &str) -> usize {
    git(repo, &["rev-list", "--count", range]).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}

fn tracking(remote: &str, branch: &str) -> String {
    format!("refs/remotes/{remote}/{branch}")
}

/// `gh` from `configured` when set (a missing file means no `gh`), else from `PATH`.
pub fn find_gh(configured: Option<&Path>) -> Option<PathBuf> {
    match configured {
        Some(p) => p.is_file().then(|| p.to_owned()),
        None => find_in_path("gh", std::env::var_os("PATH").as_deref()),
    }
}

/// The first file called `name` in the directories of `path`; on Windows also with the
/// extensions of `PATHEXT` (`.exe`, `.cmd`, `.bat` when it is not set).
pub fn find_in_path(name: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let exts: Vec<String> = if cfg!(windows) {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT".into());
        pathext.split(';').filter(|e| !e.is_empty()).map(str::to_ascii_lowercase).collect()
    } else {
        Vec::new()
    };
    for dir in std::env::split_paths(path?) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let plain = dir.join(name);
        if plain.is_file() {
            return Some(plain);
        }
        for ext in &exts {
            let candidate = dir.join(format!("{name}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// What the dialog needs. `remote` `None` picks `origin`, or the only remote when there is one.
pub fn info(s: &Session, remote: Option<&str>, gh: Option<&Path>) -> Result<PublishInfo> {
    let all = remotes(s.repo)?;
    let remote = match remote {
        Some(r) => {
            validate_remote(r)?;
            if !all.iter().any(|x| x == r) {
                return Err(AgentError::Protocol(format!("the repository has no remote `{r}`")));
            }
            Some(r.to_owned())
        }
        None if all.iter().any(|x| x == DEFAULT_REMOTE) => Some(DEFAULT_REMOTE.to_owned()),
        None if all.len() == 1 => all.first().cloned(),
        None => None,
    };
    let base = base_branch(s.repo, s.started_from)?;
    let uncommitted = uncommitted(s.worktree)?;
    let tip = resolve(s.repo, &format!("refs/heads/{}", s.branch));
    let (remote_url, ahead, pushed) = match &remote {
        Some(r) => {
            let url = remote_url(s.repo, r)?;
            let theirs = resolve(s.repo, &tracking(r, s.branch));
            let ahead = match &theirs {
                Some(_) => count(s.repo, &format!("{}..{}", tracking(r, s.branch), s.branch)),
                None => count(s.repo, &format!("{base}..{}", s.branch)),
            };
            (url, ahead, theirs.is_some() && theirs == tip)
        }
        None => (String::new(), count(s.repo, &format!("{base}..{}", s.branch)), false),
    };
    Ok(PublishInfo {
        agent: s.agent.to_owned(),
        remote,
        remote_url,
        remotes: all,
        branch: s.branch.to_owned(),
        base,
        ahead,
        uncommitted,
        pushed,
        gh: find_gh(gh).is_some(),
    })
}

/// What a process said and whether it succeeded.
struct Ran {
    ok: bool,
    stdout: String,
    stderr: String,
}

/// Kills `child` and everything it started; on Unix that is its process group, which it leads.
fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        // The system call, not the `kill` program: the one in Debian 12 and Ubuntu 24.04 takes `-KILL -1234`
        // for pid -1, which is every process of the user.
        if let Ok(group) = libc::pid_t::try_from(child.id()) {
            // SAFETY: `killpg` only sends a signal; `child` leads its own group and is not reaped yet.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .status();
    }
    let _ = child.kill();
}

fn collect(mut pipe: impl Read + Send + 'static) -> (Arc<Mutex<Vec<u8>>>, std::thread::JoinHandle<()>) {
    let sink = Arc::new(Mutex::new(Vec::new()));
    let out = sink.clone();
    let handle = std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 {
                break;
            }
            if let Ok(mut v) = out.lock()
                && v.len() < 1 << 20
            {
                v.extend_from_slice(&buf[..n]);
            }
        }
    });
    (sink, handle)
}

/// Runs `command` with stdin closed for at most `timeout`. Past it the process and its children
/// are killed and the error says `what` did not finish, so the caller's locks are released.
fn run_limited(mut command: Command, what: &str, timeout: Duration) -> Result<Ran> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let (stdout, out_thread) = collect(child.stdout.take().expect("piped stdout"));
    let (stderr, err_thread) = collect(child.stderr.take().expect("piped stderr"));
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            kill_tree(&mut child);
            let _ = child.wait();
            // The reader threads end when the killed processes close their pipes; they are
            // not waited for, so a grandchild that escaped cannot hold the caller.
            return Err(AgentError::Protocol(format!(
                "{what} did not finish in {} s and was stopped; check the network and the credentials on the node",
                timeout.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = out_thread.join();
    let _ = err_thread.join();
    let text =
        |v: &Arc<Mutex<Vec<u8>>>| String::from_utf8_lossy(&v.lock().unwrap_or_else(|e| e.into_inner())).into_owned();
    Ok(Ran { ok: status.success(), stdout: text(&stdout), stderr: text(&stderr) })
}

/// Commits the agent's uncommitted work with `message` and pushes its branch to `remote`,
/// setting the upstream. The push is stopped after `timeout`.
pub fn push(s: &Session, remote: &str, message: &str, timeout: Duration) -> Result<Pushed> {
    remote_url(s.repo, remote)?;
    let committed_files = uncommitted(s.worktree)?;
    if committed_files > 0 {
        git_as(s.worktree, &identity_args(s.repo), &["commit", "-q", "-m", message])?;
    }
    let refspec = format!("refs/heads/{0}:refs/heads/{0}", s.branch);
    let mut command = Command::new("git");
    command.arg("-C").arg(s.repo).args(["push", "-u", "--", remote, &refspec]).env("GIT_TERMINAL_PROMPT", "0");
    let ran = run_limited(command, &format!("git push to {remote}"), timeout)?;
    if !ran.ok {
        return Err(AgentError::Protocol(format!("pushing {} to {remote} failed: {}", s.branch, ran.stderr.trim())));
    }
    let commit = git(s.repo, &["rev-parse", "--short=8", &format!("refs/heads/{}", s.branch)])?.trim().to_owned();
    Ok(Pushed { remote: remote.to_owned(), branch: s.branch.to_owned(), commit, committed_files })
}

/// The pull request's title and body from the branch's commits since `base`: one commit gives
/// its subject and body; several give the session's title and a list of their subjects.
pub fn title_and_body(repo: &Path, base: &str, branch: &str, session_title: &str) -> Result<(String, String)> {
    let out = git(repo, &["log", "--reverse", "--no-merges", "--format=%s%x1f%b%x1e", &format!("{base}..{branch}")])?;
    let commits: Vec<(String, String)> = out
        .split('\u{1e}')
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(|c| {
            let (subject, body) = c.split_once('\u{1f}').unwrap_or((c, ""));
            (subject.trim().to_owned(), body.trim().to_owned())
        })
        .collect();
    Ok(compose(&commits, session_title, branch))
}

fn compose(commits: &[(String, String)], session_title: &str, branch: &str) -> (String, String) {
    match commits {
        [(subject, body)] => (subject.clone(), body.clone()),
        _ => {
            let title =
                if session_title.trim().is_empty() { branch.to_owned() } else { session_title.trim().to_owned() };
            let body = commits.iter().map(|(s, _)| format!("- {s}")).collect::<Vec<_>>().join("\n");
            (title, body)
        }
    }
}

/// The URL `gh pr create` prints as its last `http(s)` line.
pub fn url_of(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| (l.starts_with("https://") || l.starts_with("http://")) && !l.contains(char::is_whitespace))
        .map(str::to_owned)
}

/// `gh pr create --base <base> --head <branch>` in the worktree, after checking that `remote`
/// has the branch at its current tip. `gh` is stopped after `timeout`.
pub fn open_pull_request(s: &Session, remote: &str, gh: Option<&Path>, timeout: Duration) -> Result<PullRequest> {
    let program =
        find_gh(gh).ok_or_else(|| AgentError::Protocol("the GitHub CLI `gh` is not installed on this node".into()))?;
    remote_url(s.repo, remote)?;
    if uncommitted(s.worktree)? > 0 {
        return Err(AgentError::Protocol(format!("{} has uncommitted work; push the branch first", s.branch)));
    }
    let tip = resolve(s.repo, &format!("refs/heads/{}", s.branch));
    if tip.is_none() || resolve(s.repo, &tracking(remote, s.branch)) != tip {
        return Err(AgentError::Protocol(format!(
            "{remote} does not have {} at its last commit; push the branch first",
            s.branch
        )));
    }
    let base = base_branch(s.repo, s.started_from)?;
    let (title, body) = title_and_body(s.repo, &base, s.branch, s.title)?;
    let mut command = Command::new(&program);
    command
        .args(["pr", "create", "--base", &base, "--head", s.branch, "--title", &title, "--body", &body])
        .current_dir(s.worktree)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("NO_COLOR", "1");
    let ran = run_limited(command, "gh pr create", timeout)?;
    if !ran.ok {
        return Err(AgentError::Protocol(format!("gh pr create failed: {}", ran.stderr.trim())));
    }
    let url = url_of(&ran.stdout)
        .ok_or_else(|| AgentError::Protocol(format!("gh pr create printed no URL: {}", ran.stdout.trim())))?;
    Ok(PullRequest { url, base, branch: s.branch.to_owned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_names_that_read_as_options_or_paths_are_refused() {
        for ok in ["origin", "upstream", "my-fork", "team/a", "a.b_c"] {
            assert!(validate_remote(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-x", "--upload-pack=sh", ".", "../x", "/tmp/x", "a b", "a..b", "a;b"] {
            assert!(validate_remote(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_url_is_the_last_http_line_of_gh() {
        let out =
            "Creating pull request for agent/x into develop in org/repo\n\nhttps://github.example/org/repo/pull/7\n";
        assert_eq!(url_of(out).as_deref(), Some("https://github.example/org/repo/pull/7"));
        assert_eq!(url_of("nothing here\n"), None);
        assert_eq!(url_of("see https://a.example and more\n"), None);
    }

    #[test]
    fn one_commit_gives_its_subject_several_give_the_session_title() {
        let one = [("Add totals".to_owned(), "Sums the lines.".to_owned())];
        assert_eq!(compose(&one, "Session", "agent/x"), ("Add totals".into(), "Sums the lines.".into()));
        let two = [("Add totals".to_owned(), String::new()), ("Fix rounding".to_owned(), "body".to_owned())];
        assert_eq!(
            compose(&two, "Totals work", "agent/x"),
            ("Totals work".into(), "- Add totals\n- Fix rounding".into())
        );
        assert_eq!(compose(&two, "  ", "agent/x").0, "agent/x");
    }

    #[test]
    fn gh_is_found_in_path_and_a_configured_missing_file_means_none() {
        let dir = std::env::temp_dir().join(format!("taco-publish-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let name = if cfg!(windows) { "gh.exe" } else { "gh" };
        std::fs::write(dir.join("bin").join(name), "").unwrap();
        let path = std::env::join_paths([dir.join("empty"), dir.join("bin")]).unwrap();
        assert_eq!(find_in_path("gh", Some(&path)), Some(dir.join("bin").join(name)));
        assert_eq!(find_in_path("gh", Some(std::ffi::OsStr::new(""))), None);
        assert_eq!(find_gh(Some(&dir.join("nope"))), None);
        assert_eq!(find_gh(Some(&dir.join("bin").join(name))), Some(dir.join("bin").join(name)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A process in a group of its own, which stopping another command must leave alone.
    #[cfg(unix)]
    struct Witness(std::process::Child);
    #[cfg(unix)]
    impl Witness {
        fn start() -> Witness {
            use std::os::unix::process::CommandExt;
            let mut sleep = Command::new("sleep");
            sleep.arg("60").process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            Witness(sleep.spawn().unwrap())
        }
        fn alive(&mut self) -> bool {
            self.0.try_wait().unwrap().is_none()
        }
    }
    #[cfg(unix)]
    impl Drop for Witness {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Starts a child in the background, writes its pid to `child.pid` and waits for it.
    #[cfg(unix)]
    const WITH_A_CHILD: &str = "sleep 60 & echo $! > pid.tmp && mv pid.tmp child.pid; wait";

    /// Whether the process runs. A killed one that nobody has reaped, as in a container without an init, does not.
    #[cfg(unix)]
    fn running(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only asks whether the process exists.
        let exists = unsafe { libc::kill(pid, 0) } == 0;
        exists && !std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.contains(") Z "))
    }

    /// Whether the process is gone within five seconds.
    #[cfg(unix)]
    fn ends(pid: libc::pid_t) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while running(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        !running(pid)
    }

    #[cfg(unix)]
    fn child_pid(dir: &Path) -> libc::pid_t {
        let pid =
            std::fs::read_to_string(dir.join("child.pid")).expect("the child was started").trim().parse().unwrap();
        assert!(pid > 1, "{pid}");
        pid
    }

    #[cfg(unix)]
    #[test]
    fn a_process_past_its_time_is_stopped_with_its_children_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("taco-publish-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut witness = Witness::start();
        let mut command = Command::new("sh");
        command.args(["-c", WITH_A_CHILD]).current_dir(&dir);
        let error = run_limited(command, "the script", Duration::from_secs(5)).err().expect("it was stopped");
        assert!(error.to_string().contains("the script did not finish in 5 s"), "{error}");
        assert!(ends(child_pid(&dir)), "the child of the process is still running");
        assert!(witness.alive(), "a process outside the command was killed");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
