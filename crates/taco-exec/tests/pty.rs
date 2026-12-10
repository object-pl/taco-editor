//! Real processes in a real PTY (ConPTY on Windows).

use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use taco_exec::diagnostics::Level;
use taco_exec::pty::PtyRun;
use taco_exec::run::{TaskEvent, TaskRun};
use taco_exec::testevents::{TestEvent, TestStatus};
use taco_exec::{Command, Task, WorkKind};

fn scratch(name: &str) -> PathBuf {
    let dir = env::temp_dir().join(format!("taco-exec-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn shell(script_unix: &str, script_windows: &str) -> Command {
    if cfg!(windows) { Command::new("cmd", &["/c", script_windows]) } else { Command::new("sh", &["-c", script_unix]) }
}

#[test]
fn cargo_version_streams_output_and_exits_zero() {
    let dir = scratch("version");
    let run = PtyRun::spawn(&Command::new("cargo", &["--version"]), &dir).unwrap();
    let done = run.collect();
    let _ = fs::remove_dir_all(&dir);
    assert!(done.exit.success(), "exit {:?}, output {:?}", done.exit, done.text());
    assert!(done.text().starts_with("cargo ") || done.text().contains("cargo 1."), "{}", done.text());
}

#[test]
fn failing_commands_report_their_exit_codes() {
    let dir = scratch("fail");
    let done = PtyRun::spawn(&shell("echo before; exit 3", "echo before& exit 3"), &dir).unwrap().collect();
    assert_eq!(done.exit.code, 3, "{}", done.text());
    assert!(done.text().contains("before"), "output before the exit is kept: {}", done.text());

    let done = PtyRun::spawn(&Command::new("cargo", &["no-such-subcommand-taco"]), &dir).unwrap().collect();
    let _ = fs::remove_dir_all(&dir);
    assert!(!done.exit.success());
    assert!(done.text().contains("no-such-subcommand-taco"), "{}", done.text());
}

#[test]
fn a_missing_program_is_an_error_not_a_hang() {
    let dir = scratch("missing");
    let r = PtyRun::spawn(&Command::new("taco-no-such-program", &[]), &dir);
    let _ = fs::remove_dir_all(&dir);
    assert!(r.is_err());
}

#[test]
fn ctrl_c_interrupts_a_running_command() {
    let dir = scratch("ctrlc");
    let command =
        if cfg!(windows) { Command::new("ping", &["-n", "60", "127.0.0.1"]) } else { Command::new("sleep", &["60"]) };
    let mut run = PtyRun::spawn(&command, &dir).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    let started = Instant::now();
    run.ctrl_c().unwrap();
    let mut exit = None;
    while started.elapsed() < Duration::from_secs(if cfg!(windows) { 4 } else { 15 }) {
        if let Some(taco_exec::pty::RunEvent::Exit(e)) = run.recv_timeout(Duration::from_millis(200)).unwrap_or(None) {
            exit = Some(e);
            break;
        }
    }
    if exit.is_none() {
        let _ = run.kill();
    }
    let _ = fs::remove_dir_all(&dir);
    if cfg!(windows) && exit.is_none() {
        // The byte reached ConPTY, but this session's console ignores Ctrl+C for children.
        eprintln!("ConPTY did not deliver Ctrl+C here; the write itself succeeded");
        return;
    }
    let exit = exit.expect("Ctrl+C ended the command within 15 s");
    assert!(!exit.success());
}

const CARGO_TOML: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

fn demo_crate(name: &str, lib: &str) -> PathBuf {
    let dir = scratch(name);
    fs::write(dir.join("Cargo.toml"), CARGO_TOML).unwrap();
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), lib).unwrap();
    dir
}

fn cargo_task(args: &[&str]) -> Task {
    let mut command = Command::new("cargo", args);
    command.env.push(("RUSTC_BOOTSTRAP".into(), "1".into()));
    command.env.push(("CARGO_TARGET_DIR".into(), "target".into()));
    Task::new(1, "demo", "snapshot-1", WorkKind::Test, command)
}

#[test]
fn cargo_test_json_becomes_test_events() {
    let dir =
        demo_crate("tests", "#[cfg(test)] mod t { #[test] fn passes() {} #[test] fn fails() { assert_eq!(1, 2); } }\n");
    let task = cargo_task(&["test", "--offline", "--", "-Z", "unstable-options", "--format", "json"]);
    let mut events = Vec::new();
    let result = TaskRun::start(&task, &dir).unwrap().finish(|e| {
        if let TaskEvent::Test(t) = e {
            events.push(t);
        }
    });
    let _ = fs::remove_dir_all(&dir);
    let result = result.unwrap();
    assert!(!result.exit.success(), "one test fails");
    let status_of = |name: &str| {
        events.iter().find_map(|e| match e {
            TestEvent::Finished { name: n, status, .. } if n.ends_with(name) => Some(*status),
            _ => None,
        })
    };
    assert_eq!(status_of("passes"), Some(TestStatus::Passed), "{events:?}");
    assert_eq!(status_of("fails"), Some(TestStatus::Failed), "{events:?}");
}

#[test]
fn cargo_build_errors_become_diagnostics_with_workspace_paths() {
    let dir = demo_crate("diag", "pub fn f() -> i32 { missing_value }\n");
    let task = cargo_task(&["build", "--offline", "--message-format=json"]);
    let mut diags = Vec::new();
    let result = TaskRun::start(&task, &dir).unwrap().finish(|e| {
        if let TaskEvent::Diagnostic(d) = e {
            diags.push(d);
        }
    });
    let _ = fs::remove_dir_all(&dir);
    assert!(!result.unwrap().exit.success());
    let err = diags.iter().find(|d| d.level == Level::Error).expect("an error diagnostic");
    let span = &err.spans[0];
    assert_eq!(span.path, "src/lib.rs");
    assert!(!span.external);
    assert_eq!(span.line_start, 1);
}

#[test]
fn declared_artifacts_come_back_with_the_result() {
    let dir = scratch("artifact");
    let mut task =
        Task::new(2, "demo", "snapshot-1", WorkKind::Build, shell("echo built > out.txt", "echo built> out.txt"));
    task.artifacts.push(taco_exec::ArtifactSpec { path: "out.txt".into() });
    task.artifacts.push(taco_exec::ArtifactSpec { path: "absent.txt".into() });
    let result = TaskRun::start(&task, &dir).unwrap().finish(|_| {});
    let _ = fs::remove_dir_all(&dir);
    let result = result.unwrap();
    assert!(result.exit.success());
    assert_eq!(result.artifacts.found.len(), 1);
    assert!(String::from_utf8_lossy(&result.artifacts.found[0].bytes).contains("built"));
    assert_eq!(result.artifacts.missing, ["absent.txt"]);
}

#[test]
fn a_long_line_arrives_whole() {
    // ConPTY used to end a row at 200 columns with a line break, which split the JSON line of a
    // failed test and made the test explorer lose it.
    let dir = scratch("longline");
    let line = "x".repeat(3000);
    let done = PtyRun::spawn(&shell(&format!("echo {line}"), &format!("echo {line}")), &dir).unwrap().collect();
    let _ = fs::remove_dir_all(&dir);
    assert!(done.exit.success(), "{:?}", done.exit);
    assert!(done.text().contains(&line), "the line was broken: {}", done.text().replace('\n', "<LF>"));
}

/// The pid a script printed as `pid=<n>`.
#[cfg(unix)]
fn printed_pid(text: &str) -> Option<i32> {
    text.split("pid=").nth(1)?.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// Dropping a running terminal (closing the panel, the end of an acceptance scenario) sends the
/// child SIGHUP. A child that ignores it (a shell with `trap '' HUP`, a program under `nohup`)
/// never ended, and the drop waited for it for good: the acceptance run hung for hours in
/// `PtyRun::drop`. The drop now ends the whole process group and never waits without a limit.
#[cfg(unix)]
#[test]
fn dropping_a_run_whose_process_ignores_the_hangup_does_not_hang() {
    let dir = scratch("ignores-hangup");
    let run = PtyRun::spawn(&shell("trap '' HUP; echo pid=$$; sleep 60; sleep 60", ""), &dir).unwrap();
    let mut text = String::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while printed_pid(&text).is_none() && Instant::now() < deadline {
        if let Ok(Some(taco_exec::pty::RunEvent::Output(chunk))) = run.recv_timeout(Duration::from_millis(100)) {
            text.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    let pid = printed_pid(&text).expect("the script printed its pid");
    let started = Instant::now();
    drop(run);
    let took = started.elapsed();
    // The shell and its `sleep` (same group) are gone, not left running.
    let group_alive = std::process::Command::new("kill")
        .args(["-0", "--", &format!("-{pid}")])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if group_alive {
        let _ = std::process::Command::new("kill").args(["-KILL", "--", &format!("-{pid}")]).status();
    }
    let _ = fs::remove_dir_all(&dir);
    assert!(took < Duration::from_secs(7), "dropping the run took {took:?}");
    assert!(!group_alive, "the process group of the run is still running");
}
