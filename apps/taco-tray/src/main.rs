//! `taco-tray`: the node as a tray process (decision D3 of the roadmap).
//!
//! The program hosts the node of `taco-node-runner` without a console window and shows it in the
//! notification area: the tooltip and the top of the menu say which group the node is in, which
//! peers answer, which tasks run here and why, and which projects are warm; the menu pauses the
//! intake of tasks, opens `machine.toml` (exclusions) and the log, switches the start at login on
//! or off, pairs devices, and quits. What the menu says and does is shared (`view`, `menu`,
//! `controller`); the system underneath is `win.rs` (Win32 and `tray-icon`) on Windows and
//! `linux.rs` (a StatusNotifierItem over D-Bus) on Linux. Where there is no notification area, and
//! on other systems, the same program runs the node headless, like `taco-node run`, which is what a
//! systemd user unit starts (see the README).
//!
//! The arguments are those of `taco-node run`; `--group-dir` defaults to the `node` folder of the
//! Taco configuration folder.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// The tray code is used by the Windows and Linux builds; other systems compile and test the shared
// parts without using them.
#![cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]

mod autostart;
mod codekit;
mod controller;
mod editor;
mod icon;
#[cfg(target_os = "linux")]
mod linux;
mod menu;
mod pairing;
mod pairkit;
#[cfg(windows)]
mod pairwin;
mod paths;
mod view;
#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    if let Some(code) = pair_window() {
        return code;
    }
    win::main()
}

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    if let Some(code) = pair_window() {
        return code;
    }
    linux::main()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn main() -> std::process::ExitCode {
    if let Some(code) = pair_window() {
        return code;
    }
    headless()
}

/// `taco-tray pair-window --group-dir DIR` and `taco-tray code-window --group-dir DIR`: the pairing
/// window and the window of the recovery code of a new group, processes of their own (see `pairkit`
/// and `codekit`). `taco-tray --version` prints the version.
fn pair_window() -> Option<std::process::ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some(pairkit::ARGUMENT) => Some(pairkit::main(&args[1..])),
        Some(codekit::ARGUMENT) => Some(codekit::main(&args[1..])),
        Some("--version") => {
            println!("taco-tray {}", taco_node_runner::ipc::build_version());
            Some(std::process::ExitCode::SUCCESS)
        }
        _ => None,
    }
}

/// The node without a tray, started like `taco-node run`.
#[cfg(not(windows))]
fn headless() -> std::process::ExitCode {
    use taco_node_runner::cli::{parse, run_headless};

    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("run") {
        args.remove(0);
    }
    if !args.iter().any(|a| a == "--group-dir")
        && let Some(dir) = paths::default_group_dir()
    {
        args.extend(["--group-dir".to_owned(), dir.to_string_lossy().into_owned()]);
    }
    args.insert(0, "run".to_owned());
    let result = parse(args).and_then(|a| run_headless(&a));
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("taco-tray: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
