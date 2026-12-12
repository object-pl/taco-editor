//! The recovery code on the command line: `init` shows it only on a terminal or writes it to a new
//! private file (on Unix; elsewhere it refuses the file), and `group remove` takes it on standard
//! input with `--recovery-code-stdin`. The binary runs with its output in a pipe, as in a script or a
//! log. No network; names are invented.
//!
//! Tests where the code file is not the point make the group with `GroupDir` and keep the code in
//! memory, so that they run on every system.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use taco_identity::{DeviceId, DeviceKey, RecoveryCode};
use taco_node_runner::groupdir::GroupDir;

const BIN: &str = env!("CARGO_BIN_EXE_taco-node");

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taco-recovery-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(args: &[&str], stdin: &str) -> (bool, String, String) {
    let mut child = Command::new(BIN)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A command that refuses before it reads may have closed its end already.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let out = child.wait_with_output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A group in `group` made without `init`, the code kept in memory, and a tablet enrolled with the
/// command line.
fn group_with_tablet(group: &Path) -> (RecoveryCode, DeviceId) {
    let (_, code) = GroupDir::new(group).init_with_code("desk").unwrap();
    let tablet = DeviceKey::generate().id();
    let g = group.to_str().unwrap();
    let (ok, _, err) = run(&["enroll", "--group-dir", g, "--device", &tablet.to_hex(), "--name", "tablet"], "");
    assert!(ok, "{err}");
    (code, tablet)
}

#[test]
fn init_does_not_print_the_code_into_a_pipe() {
    let dir = temp("pipe");
    let group = dir.join("group");
    let (ok, out, err) = run(&["init", "--group-dir", group.to_str().unwrap(), "--name", "desk"], "");
    assert!(!ok, "{out}");
    assert!(err.contains("only on a terminal") && err.contains("--recovery-code-file"), "{err}");
    assert!(!group.join("device.key").exists(), "nothing was created");
    let _ = std::fs::remove_dir_all(dir);
}

/// Review point 7: the code file is opened before the group is made. A file that cannot be made (its
/// folder is missing) leaves no group behind, so no group exists whose code nobody saw.
#[cfg(unix)]
#[test]
fn a_code_file_that_cannot_be_made_creates_no_group() {
    let dir = temp("nofolder");
    let group = dir.join("group");
    let file = dir.join("missing").join("code.txt");
    let (ok, out, err) = run(
        &[
            "init",
            "--group-dir",
            group.to_str().unwrap(),
            "--name",
            "desk",
            "--recovery-code-file",
            file.to_str().unwrap(),
        ],
        "",
    );
    assert!(!ok, "{out}");
    assert!(err.contains("code.txt"), "{err}");
    assert!(!group.join("device.key").exists() && !group.join("group.state").exists(), "no group was made");
    assert!(!out.contains("group created"), "{out}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Review point 7: where a new file cannot be made private, `init` refuses the code file, makes no
/// group and writes no file.
#[cfg(not(unix))]
#[test]
fn init_refuses_the_code_file_here_and_creates_no_group() {
    let dir = temp("nofile");
    let group = dir.join("group");
    let file = dir.join("code.txt");
    let (ok, out, err) = run(
        &[
            "init",
            "--group-dir",
            group.to_str().unwrap(),
            "--name",
            "desk",
            "--recovery-code-file",
            file.to_str().unwrap(),
        ],
        "",
    );
    assert!(!ok, "{out}");
    assert!(err.contains("on a terminal only"), "{err}");
    assert!(!group.join("device.key").exists() && !group.join("group.state").exists(), "no group was made");
    assert!(!file.exists(), "no file was written");
    let _ = std::fs::remove_dir_all(dir);
}

/// The code file of `init`: twelve numbered words, mode 0600, the words not in the output, an
/// existing file not written over. Its use on standard input is the next test.
#[cfg(unix)]
#[test]
fn the_code_file_of_init_is_private_and_not_written_over() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp("file");
    let group = dir.join("group");
    let file = dir.join("code.txt");
    let g = group.to_str().unwrap();
    let (ok, out, err) =
        run(&["init", "--group-dir", g, "--name", "desk", "--recovery-code-file", file.to_str().unwrap()], "");
    assert!(ok, "{err}");
    assert!(out.contains("delete the file"), "{out}");
    let words: Vec<String> = std::fs::read_to_string(&file)
        .unwrap()
        .split_whitespace()
        .filter(|w| !w.ends_with('.'))
        .map(str::to_owned)
        .collect();
    assert_eq!(words.len(), 12, "{words:?}");
    assert!(!out.contains(&format!("1. {}", words[0])), "the words stay out of the output: {out}");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    let again = dir.join("again");
    let (ok, _, err) =
        run(&["init", "--group-dir", again.to_str().unwrap(), "--recovery-code-file", file.to_str().unwrap()], "");
    assert!(!ok && err.contains("exists"), "{err}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Point 10: the file `init` wrote, numbers and three lines as they are, given whole on standard
/// input, removes a device.
#[cfg(unix)]
#[test]
fn the_file_of_init_on_standard_input_removes_a_device() {
    let dir = temp("whole");
    let group = dir.join("group");
    let g = group.to_str().unwrap();
    let file = dir.join("code.txt");
    assert!(run(&["init", "--group-dir", g, "--name", "desk", "--recovery-code-file", file.to_str().unwrap()], "").0);
    let tablet = DeviceKey::generate().id();
    assert!(run(&["enroll", "--group-dir", g, "--device", &tablet.to_hex(), "--name", "tablet"], "").0);
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(text.lines().count(), 3, "{text}");
    let (ok, out, err) = run(&["group", "remove", "tablet", "--group-dir", g, "--yes", "--recovery-code-stdin"], &text);
    assert!(ok, "{err}");
    assert!(out.contains("is removed from the group"), "{out}");
    let (_, list, _) = run(&["group", "list", "--group-dir", g], "");
    assert!(list.lines().any(|l| l.contains(&tablet.to_hex()) && l.contains("removed")), "{list}");
    let _ = std::fs::remove_dir_all(dir);
}

/// The code on standard input: another group's code and input over 4 KiB are refused and change
/// nothing; the right code, numbered in three lines as `init` shows it, removes the device.
#[test]
fn the_right_code_on_standard_input_removes_a_device_and_a_wrong_code_does_not() {
    let dir = temp("stdin");
    let group = dir.join("group");
    let g = group.to_str().unwrap();
    let (code, tablet) = group_with_tablet(&group);
    let remove = ["group", "remove", "tablet", "--group-dir", g, "--yes", "--recovery-code-stdin"];

    let other = RecoveryCode::generate().to_text();
    let (ok, _, err) = run(&remove, &other);
    assert!(!ok, "a stranger's code removed a device");
    assert!(!err.is_empty());
    let shown = taco_node_runner::secret_input::show(&code);
    let (ok, _, err) = run(&remove, &format!("{}{}", shown.as_str(), " ".repeat(4096)));
    assert!(!ok && err.contains("4 KiB"), "{err}");
    let (_, list, _) = run(&["group", "list", "--group-dir", g], "");
    assert!(list.contains("tablet") && !list.contains("Removed"), "{list}");

    let (ok, out, err) = run(&remove, &shown);
    assert!(ok, "{err}");
    assert!(out.contains("tablet") && out.contains("is removed from the group"), "{out}");
    assert!(!out.contains(code.to_text().as_str()) && !out.contains(shown.as_str()), "the code is not echoed: {out}");
    let (_, list, _) = run(&["group", "list", "--group-dir", g], "");
    assert!(list.contains("Removed with the recovery code:"), "{list}");
    assert!(list.lines().any(|l| l.contains(&tablet.to_hex()) && l.contains("removed")), "{list}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Review 3, point 16: without `--yes` the question "Type yes" and `--recovery-code-stdin` would read
/// the same input, and the answer would be the first line of the code. The two together are refused
/// before anything is read, and nothing is removed.
#[test]
fn the_code_on_standard_input_needs_yes() {
    let dir = temp("needs-yes");
    let group = dir.join("group");
    let g = group.to_str().unwrap();
    let (code, _) = group_with_tablet(&group);
    let text = code.to_text();
    let (ok, out, err) = run(&["group", "remove", "tablet", "--group-dir", g, "--recovery-code-stdin"], &text);
    assert!(!ok, "{out}");
    assert!(err.contains("--recovery-code-stdin") && err.contains("--yes"), "{err}");
    assert!(!out.contains("Type yes"), "nothing is asked: {out}");
    let (_, list, _) = run(&["group", "list", "--group-dir", g], "");
    assert!(!list.contains("Removed"), "{list}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn group_remove_without_a_terminal_and_without_the_switch_asks_for_none() {
    let dir = temp("noterm");
    let group = dir.join("group");
    let g = group.to_str().unwrap();
    group_with_tablet(&group);
    let (ok, _, err) = run(&["group", "remove", "tablet", "--group-dir", g, "--yes"], "abandon abandon");
    assert!(!ok);
    assert!(err.contains("typed on a terminal"), "{err}");
    let _ = std::fs::remove_dir_all(dir);
}
