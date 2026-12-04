//! `taco-tray`: the node as a tray process (decision D3 of the roadmap).
//!
//! On Windows the program hosts the node of `taco-node-runner` without a console window and
//! shows it in the notification area: the tooltip and the top of the menu say which group the
//! node is in, which peers answer, which tasks run here and why, and which projects are warm;
//! the menu pauses the intake of tasks, opens `machine.toml` (exclusions) and the log, switches
//! the start at login on or off, and quits. On other systems the same program runs the node
//! headless, like `taco-node run`, which is what a systemd user unit starts (see the README).
//!
//! The arguments are those of `taco-node run`; `--group-dir` defaults to the `node` folder of
//! the Taco configuration folder.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// The icon, the view and the autostart logic are used by the Windows build; the other systems
// compile and test them without using them.
#![cfg_attr(not(windows), allow(dead_code))]

mod autostart;
mod icon;
mod pairing;
#[cfg(windows)]
mod pairwin;
mod paths;
mod view;
#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    win::main()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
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
