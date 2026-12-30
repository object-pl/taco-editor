//! The git command line, for what the diff view needs: which files changed, what a file was in
//! the index or in HEAD, and staging one hunk. Everything runs `git` in the workspace folder and
//! takes the answer from its output; a machine without git (the tablet) gets an error to show.
//!
//! The diff view's sources are the working tree against the index (what `git diff` shows) and
//! the index against HEAD (what `git diff --cached` shows). Staging a hunk of the first moves it
//! into the second.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// One line of `git status`: a file and what happened to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Relative to the workspace folder, with `/`.
    pub path: String,
    /// The index column of the status (`M`, `A`, `D`, `R` or a space).
    pub index: char,
    /// The working tree column (`M`, `D`, a space, or `?` for an untracked file).
    pub worktree: char,
}

impl Entry {
    pub fn untracked(&self) -> bool {
        self.worktree == '?'
    }

    /// Something in the working tree differs from the index.
    pub fn unstaged(&self) -> bool {
        self.worktree != ' ' && !self.untracked()
    }

    /// What happened, in words.
    pub fn describe(&self) -> String {
        let word = |c: char| match c {
            'M' => "modified",
            'A' => "added",
            'D' => "deleted",
            'R' => "renamed",
            'C' => "copied",
            'U' => "conflicted",
            _ => "changed",
        };
        if self.untracked() {
            "untracked".to_owned()
        } else if self.unstaged() {
            word(self.worktree).to_owned()
        } else {
            format!("staged, {}", word(self.index))
        }
    }

    /// Single-letter status badge and whether the change is staged in the index.
    pub fn badge(&self) -> (char, bool) {
        if self.untracked() {
            ('U', false)
        } else if self.unstaged() {
            (self.worktree, false)
        } else {
            (self.index, true)
        }
    }
}

fn git(root: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(root).env("GIT_OPTIONAL_LOCKS", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A GUI program must not open a console window for the child.
        c.creation_flags(0x0800_0000);
    }
    c
}

fn output(mut c: Command) -> Result<Vec<u8>, String> {
    let out = c.stdin(Stdio::null()).output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound { "git is not installed here".to_owned() } else { e.to_string() }
    })?;
    if out.status.success() { Ok(out.stdout) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()) }
}

fn text(c: Command) -> Result<String, String> {
    output(c).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Current branch name (or short HEAD when detached) for the repository containing `root`.
pub fn branch(root: &Path) -> Option<String> {
    let mut c = git(root);
    c.args(["rev-parse", "--abbrev-ref", "HEAD"]);
    let name = text(c).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())?;
    if name != "HEAD" {
        return Some(name);
    }
    let mut short = git(root);
    short.args(["rev-parse", "--short", "HEAD"]);
    text(short).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// The folder of `root` inside its repository: empty at the top, else `sub/dir/`. An error
/// when `root` is not in a repository.
pub fn prefix(root: &Path) -> Result<String, String> {
    let mut c = git(root);
    c.args(["rev-parse", "--show-prefix"]);
    text(c).map(|s| s.trim().to_owned())
}

/// The changed files under `root`, paths relative to it, sorted by path.
pub fn status(root: &Path) -> Result<Vec<Entry>, String> {
    let prefix = prefix(root)?;
    let mut c = git(root);
    c.args(["status", "--porcelain=v1", "-z", "--untracked-files=all"]);
    let raw = output(c)?;
    let raw = String::from_utf8_lossy(&raw);
    let mut parts = raw.split('\0').filter(|p| !p.is_empty());
    let mut out = Vec::new();
    while let Some(entry) = parts.next() {
        let mut chars = entry.chars();
        let (x, y) = (chars.next().unwrap_or(' '), chars.next().unwrap_or(' '));
        let path = entry.get(3..).unwrap_or("");
        // A rename lists the old name as the next field.
        if x == 'R' || x == 'C' {
            parts.next();
        }
        if let Some(rel) = path.strip_prefix(prefix.as_str()) {
            out.push(Entry { path: rel.to_owned(), index: x, worktree: y });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// A file as the index has it, or in HEAD with `head`. `None` when git has no such file there
/// (a new file has no HEAD version).
pub fn show(root: &Path, path: &str, head: bool) -> Option<String> {
    let prefix = prefix(root).ok()?;
    let spec = format!("{}:{prefix}{path}", if head { "HEAD" } else { "" });
    let mut c = git(root);
    c.args(["show", &spec]);
    output(c).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Stages a patch made by `DiffModel::hunk_patch` for `path` (relative to `root`).
pub fn stage_patch(root: &Path, patch: &str) -> Result<(), String> {
    let mut c = git(root);
    // The patch names the file relative to `root`; `--directory` puts the prefix in front.
    let prefix = prefix(root)?;
    c.args(["apply", "--cached", "--unidiff-zero", "--whitespace=nowarn"]);
    if !prefix.is_empty() {
        c.arg(format!("--directory={}", prefix.trim_end_matches('/')));
    }
    c.arg("-").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| e.to_string())?;
    child.stdin.take().ok_or("no stdin")?.write_all(patch.as_bytes()).map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) {
        let ok = git(dir)
            .args(["-c", "user.name=Demo", "-c", "user.email=demo@example.invalid"])
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "git {args:?}");
    }

    fn have_git() -> bool {
        Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success())
    }

    #[test]
    fn status_show_and_stage_against_a_real_repository() {
        if !have_git() {
            return;
        }
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("taco-gitcli-{}-{n}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        run(&dir, &["init", "-q"]);
        std::fs::write(dir.join("src/a.txt"), "one\ntwo\nthree\nfour\n").unwrap();
        std::fs::write(dir.join("b.txt"), "b\n").unwrap();
        run(&dir, &["add", "."]);
        run(&dir, &["commit", "-q", "-m", "first"]);

        std::fs::write(dir.join("src/a.txt"), "one\nTWO\nX\nY\nthree\nfour\nfive\n").unwrap();
        std::fs::write(dir.join("c.txt"), "new\n").unwrap();
        std::fs::remove_file(dir.join("b.txt")).unwrap();

        let entries = status(&dir).unwrap();
        let find = |p: &str| entries.iter().find(|e| e.path == p).unwrap_or_else(|| panic!("{p} in {entries:?}"));
        assert_eq!(find("src/a.txt").describe(), "modified");
        assert_eq!(find("b.txt").describe(), "deleted");
        assert_eq!(find("c.txt").describe(), "untracked");
        assert_eq!(show(&dir, "src/a.txt", true).as_deref(), Some("one\ntwo\nthree\nfour\n"));
        assert_eq!(show(&dir, "c.txt", true), None);

        // Staging a hunk moves it from the working tree's diff to the staged one, also when
        // an earlier hunk has shifted the line numbers.
        let new_text = "one\nTWO\nX\nY\nthree\nfour\nfive\n";
        let model = taco_ui::widgets::DiffModel::new(&show(&dir, "src/a.txt", false).unwrap(), new_text);
        assert_eq!(model.hunk_count(), 2);
        stage_patch(&dir, &model.hunk_patch(1, "src/a.txt")).unwrap();
        assert_eq!(show(&dir, "src/a.txt", false).as_deref(), Some("one\ntwo\nthree\nfour\nfive\n"));
        let model = taco_ui::widgets::DiffModel::new(&show(&dir, "src/a.txt", false).unwrap(), new_text);
        assert_eq!(model.hunk_count(), 1);
        stage_patch(&dir, &model.hunk_patch(0, "src/a.txt")).unwrap();
        assert_eq!(show(&dir, "src/a.txt", false).as_deref(), Some(new_text));
        let entries = status(&dir).unwrap();
        let e = entries.iter().find(|e| e.path == "src/a.txt").unwrap();
        assert!(e.index == 'M' && e.worktree == ' ', "{e:?}");
        assert_eq!(e.describe(), "staged, modified");

        // From a subfolder the paths are relative to it.
        let sub = status(&dir.join("src")).unwrap();
        assert_eq!(sub.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), ["a.txt"]);
        assert_eq!(show(&dir.join("src"), "a.txt", true).as_deref(), Some("one\ntwo\nthree\nfour\n"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_folder_outside_a_repository_is_an_error() {
        if !have_git() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("taco-gitcli-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A temporary folder may sit inside a repository on a developer's machine; only the
        // error path is asserted when it does not.
        if let Err(e) = status(&dir) {
            assert!(!e.is_empty());
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
