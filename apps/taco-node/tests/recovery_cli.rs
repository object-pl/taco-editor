//! The recovery code on the command line: `init` shows it only on a terminal or writes it to a new
//! private file, and `group remove` takes it on standard input with `--recovery-code-stdin`. The
//! binary runs with its output in a pipe, as in a script or a log. No network; names are invented.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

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
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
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

#[test]
fn the_code_from_the_file_removes_a_device_and_a_wrong_code_does_not() {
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // An existing file is not written over.
    let again = dir.join("again");
    let (ok, _, err) =
        run(&["init", "--group-dir", again.to_str().unwrap(), "--recovery-code-file", file.to_str().unwrap()], "");
    assert!(!ok && err.contains("exists"), "{err}");

    let tablet = taco_identity::DeviceKey::generate().id();
    let (ok, _, err) = run(&["enroll", "--group-dir", g, "--device", &tablet.to_hex(), "--name", "tablet"], "");
    assert!(ok, "{err}");

    // A code of another group is refused and nothing changes.
    let other = taco_identity::RecoveryCode::generate().to_text();
    let (ok, _, err) = run(&["group", "remove", "tablet", "--group-dir", g, "--yes", "--recovery-code-stdin"], &other);
    assert!(!ok, "a stranger's code removed a device");
    assert!(!err.is_empty());
    let (_, list, _) = run(&["group", "list", "--group-dir", g], "");
    assert!(list.contains("tablet") && !list.contains("Removed"), "{list}");

    // The right code removes it; the list shows it as removed.
    let (ok, out, err) =
        run(&["group", "remove", "tablet", "--group-dir", g, "--yes", "--recovery-code-stdin"], &words.join(" "));
    assert!(ok, "{err}");
    assert!(out.contains("tablet") && out.contains("is removed from the group"), "{out}");
    assert!(!out.contains(&words.join(" ")), "the code is not echoed");
    let (_, list, _) = run(&["group", "list", "--group-dir", g], "");
    assert!(list.contains("Removed with the recovery code:"), "{list}");
    assert!(list.lines().any(|l| l.contains(&tablet.to_hex()) && l.contains("removed")), "{list}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Point 10: the file `init` wrote, numbers and three lines as they are, given whole on standard
/// input, removes a device. Input over 4 KiB is refused.
#[test]
fn the_file_of_init_on_standard_input_removes_a_device() {
    let dir = temp("whole");
    let group = dir.join("group");
    let g = group.to_str().unwrap();
    let file = dir.join("code.txt");
    assert!(run(&["init", "--group-dir", g, "--name", "desk", "--recovery-code-file", file.to_str().unwrap()], "").0);
    let tablet = taco_identity::DeviceKey::generate().id();
    assert!(run(&["enroll", "--group-dir", g, "--device", &tablet.to_hex(), "--name", "tablet"], "").0);
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(text.lines().count(), 3, "{text}");

    let too_long = format!("{text}{}", " ".repeat(4096));
    let (ok, _, err) =
        run(&["group", "remove", "tablet", "--group-dir", g, "--yes", "--recovery-code-stdin"], &too_long);
    assert!(!ok && err.contains("4 KiB"), "{err}");

    let (ok, out, err) = run(&["group", "remove", "tablet", "--group-dir", g, "--yes", "--recovery-code-stdin"], &text);
    assert!(ok, "{err}");
    assert!(out.contains("is removed from the group"), "{out}");
    let (_, list, _) = run(&["group", "list", "--group-dir", g], "");
    assert!(list.lines().any(|l| l.contains(&tablet.to_hex()) && l.contains("removed")), "{list}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Review 3, point 16: without `--yes` the question "Type yes" and
/// `--recovery-code-stdin` would read the same input, and the answer would be the first line of the
/// code. The two together are refused before anything is read, and nothing is removed.
#[test]
fn the_code_on_standard_input_needs_yes() {
    let dir = temp("needs-yes");
    let group = dir.join("group");
    let g = group.to_str().unwrap();
    let file = dir.join("code.txt");
    assert!(run(&["init", "--group-dir", g, "--name", "desk", "--recovery-code-file", file.to_str().unwrap()], "").0);
    let tablet = taco_identity::DeviceKey::generate().id();
    assert!(run(&["enroll", "--group-dir", g, "--device", &tablet.to_hex(), "--name", "tablet"], "").0);
    let text = std::fs::read_to_string(&file).unwrap();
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
    let file = dir.join("code.txt");
    assert!(run(&["init", "--group-dir", g, "--recovery-code-file", file.to_str().unwrap()], "").0);
    let tablet = taco_identity::DeviceKey::generate().id();
    assert!(run(&["enroll", "--group-dir", g, "--device", &tablet.to_hex(), "--name", "tablet"], "").0);
    let (ok, _, err) = run(&["group", "remove", "tablet", "--group-dir", g, "--yes"], "abandon abandon");
    assert!(!ok);
    assert!(err.contains("typed on a terminal"), "{err}");
    let _ = std::fs::remove_dir_all(dir);
}
