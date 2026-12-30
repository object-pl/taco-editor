//! Updating a desktop install: the editor does not replace itself. The installer (`taco-installer`, the program that
//! installed the editor) does, and it refuses to replace an editor that is running. So the editor starts a small
//! detached shell that waits until the editor's process has ended and then runs
//! `taco-installer --channel <channel> update`, and the editor closes after it has saved its files.
//!
//! The shell is PowerShell on Windows (always there) and `sh` on Linux. The paths reach it through the environment
//! (Windows) or as separate arguments (Linux), never inside the text of a script, so no name needs quoting. What the
//! installer prints goes to a log file.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::version::Channel;

#[cfg(windows)]
const INSTALLER: &str = "taco-installer.exe";
#[cfg(not(windows))]
const INSTALLER: &str = "taco-installer";

/// Where the installer is: its own folder first (`%LOCALAPPDATA%\Programs\Taco\bin`, `~/.local/bin`), then next to the
/// running editor, then the `PATH`. `None` for a build that was not installed by it (a developer's `cargo run`).
pub fn find_installer() -> Option<PathBuf> {
    find_installer_in(&|name| std::env::var_os(name), std::env::current_exe().ok().as_deref())
}

/// [`find_installer`] with the environment and the path of the editor given.
pub fn find_installer_in(env: &dyn Fn(&str) -> Option<OsString>, exe: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        if let Some(local) = env("LOCALAPPDATA") {
            candidates.push(PathBuf::from(local).join("Programs").join("Taco").join("bin").join(INSTALLER));
        }
    } else if let Some(home) = env("HOME") {
        candidates.push(PathBuf::from(home).join(".local").join("bin").join(INSTALLER));
    }
    if let Some(dir) = exe.and_then(Path::parent) {
        candidates.push(dir.join(INSTALLER));
    }
    if let Some(path) = env("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|dir| dir.join(INSTALLER)));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// The command that waits for process `pid` to end and then updates through `installer`. Not started yet.
pub fn update_command(installer: &Path, channel: Channel, pid: u32, log: &Path) -> Command {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        // A pause after the editor is gone, so that its files are released; then the installer; its output to the log.
        let script = "Wait-Process -Id ([int]$env:TACO_UPDATE_PID) -ErrorAction SilentlyContinue; \
                      Start-Sleep -Seconds 1; \
                      & $env:TACO_UPDATE_INSTALLER --channel $env:TACO_UPDATE_CHANNEL update *>&1 | Out-File -Append -Encoding utf8 -LiteralPath $env:TACO_UPDATE_LOG";
        let mut c = Command::new("powershell.exe");
        c.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .env("TACO_UPDATE_PID", pid.to_string())
        .env("TACO_UPDATE_INSTALLER", installer)
        .env("TACO_UPDATE_CHANNEL", channel.name())
        .env("TACO_UPDATE_LOG", log);
        // CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW: the shell outlives the editor and shows no window.
        c.creation_flags(0x0000_0200 | 0x0800_0000);
        c
    };
    #[cfg(not(windows))]
    let mut command = {
        use std::os::unix::process::CommandExt;
        let script = "while kill -0 \"$1\" 2>/dev/null; do sleep 1; done; sleep 1; exec \"$2\" --channel \"$3\" update >>\"$4\" 2>&1";
        let mut c = Command::new("sh");
        c.args(["-c", script, "taco-update"]).arg(pid.to_string()).arg(installer).arg(channel.name()).arg(log);
        // Its own process group: a hang-up of the editor's terminal does not reach it.
        c.process_group(0);
        c
    };
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command
}

/// Starts the update as [`update_command`] describes it, for this process. The editor has to close after this call.
pub fn start_update(installer: &Path, channel: Channel, log: &Path) -> io::Result<()> {
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir)?;
    }
    update_command(installer, channel, std::process::id(), log).spawn().map(|_| ())
}

/// The sentence that says how to update a build that no installer manages (a build from source).
pub fn manual_update_hint(channel: Channel) -> String {
    format!(
        "This copy of Taco was not installed by the Taco installer. Install it from https://github.com/object-pl/taco-installer/releases \
         (TacoSetup.exe on Windows, taco-setup on Linux; the {} channel), or build the newer source with cargo.",
        channel.name()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("taco-desktop-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(dir: &Path) -> PathBuf {
        let path = dir.join(INSTALLER);
        std::fs::write(&path, b"").unwrap();
        path
    }

    #[test]
    fn the_installers_own_folder_comes_first() {
        let home = temp("home");
        let bin = if cfg!(windows) {
            home.join("Programs").join("Taco").join("bin")
        } else {
            home.join(".local").join("bin")
        };
        std::fs::create_dir_all(&bin).unwrap();
        let installed = touch(&bin);
        let beside = temp("beside");
        touch(&beside);
        let env = |name: &str| match name {
            "LOCALAPPDATA" | "HOME" => Some(home.clone().into_os_string()),
            _ => None,
        };
        let exe = beside.join("taco");
        assert_eq!(find_installer_in(&env, Some(&exe)), Some(installed));
        std::fs::remove_dir_all(home).unwrap();
        std::fs::remove_dir_all(beside).unwrap();
    }

    #[test]
    fn the_folder_of_the_editor_and_the_path_are_tried_next() {
        let nothing = temp("none");
        let beside = temp("exe");
        let on_path = temp("path");
        let installer = touch(&on_path);
        let path = std::env::join_paths([nothing.clone(), on_path.clone()]).unwrap();
        let env = |name: &str| (name == "PATH").then(|| path.clone());
        assert_eq!(find_installer_in(&env, Some(&beside.join("taco"))), Some(installer));
        let beside_installer = touch(&beside);
        assert_eq!(find_installer_in(&env, Some(&beside.join("taco"))), Some(beside_installer));
        for d in [nothing, beside, on_path] {
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    #[test]
    fn a_build_that_was_not_installed_has_no_installer() {
        let empty = temp("empty");
        let path = std::env::join_paths([empty.clone()]).unwrap();
        let env = |name: &str| (name == "PATH").then(|| path.clone());
        assert_eq!(find_installer_in(&env, Some(&empty.join("taco"))), None);
        assert_eq!(find_installer_in(&|_| None, None), None);
        std::fs::remove_dir_all(empty).unwrap();
    }

    #[test]
    fn the_command_names_the_channel_the_installer_and_the_pid() {
        let c = update_command(Path::new("installer"), Channel::Preview, 4242, Path::new("log.txt"));
        let args: Vec<String> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let envs: Vec<(String, String)> = c
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        if cfg!(windows) {
            assert_eq!(c.get_program(), "powershell.exe");
            assert!(envs.contains(&("TACO_UPDATE_CHANNEL".into(), "preview".into())));
            assert!(envs.contains(&("TACO_UPDATE_PID".into(), "4242".into())));
            assert!(args.last().unwrap().contains("--channel $env:TACO_UPDATE_CHANNEL update"));
        } else {
            assert_eq!(c.get_program(), "sh");
            assert_eq!(&args[args.len() - 4..], ["4242", "installer", "preview", "log.txt"]);
            assert!(args[1].contains("--channel \"$3\" update"));
        }
    }

    #[test]
    fn a_path_with_quotes_and_spaces_is_not_part_of_any_script() {
        let odd = Path::new("C:\\Users\\O'Brien \"x\"\\bin\\taco-installer.exe");
        let c = update_command(odd, Channel::Stable, 1, Path::new("a b.log"));
        let script_has_path =
            c.get_args().any(|a| a.to_string_lossy().contains("O'Brien") && a.to_string_lossy().contains("--channel"));
        assert!(!script_has_path);
    }

    /// The whole path with a stand-in installer: it runs after the process that was waited for has ended, with the
    /// arguments the installer's command line takes, and its output reaches the log.
    #[test]
    fn the_installer_runs_after_the_editor_has_ended() {
        let dir = temp("run");
        let log = dir.join("log.txt");
        let out = dir.join("args.txt");
        #[cfg(windows)]
        let installer = {
            let p = dir.join("fake-installer.cmd");
            std::fs::write(&p, format!("@echo off\r\necho %* > \"{}\"\r\necho from the installer\r\n", out.display()))
                .unwrap();
            p
        };
        #[cfg(not(windows))]
        let installer = {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join("fake-installer");
            std::fs::write(&p, format!("#!/bin/sh\necho \"$@\" > '{}'\necho from the installer\n", out.display()))
                .unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        // A process that is already over: the wait returns at once.
        #[cfg(windows)]
        let mut ended = Command::new("cmd").args(["/c", "exit"]).spawn().unwrap();
        #[cfg(not(windows))]
        let mut ended = Command::new("true").spawn().unwrap();
        let pid = ended.id();
        ended.wait().unwrap();
        let mut shell = update_command(&installer, Channel::Preview, pid, &log).spawn().unwrap();
        let started = std::time::Instant::now();
        while !(out.exists()
            && log.exists()
            && std::fs::read_to_string(&log).is_ok_and(|t| t.contains("from the installer")))
        {
            assert!(started.elapsed().as_secs() < 30, "the installer did not run");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        shell.wait().unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap().trim(), "--channel preview update");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_hint_names_the_installer_and_the_channel() {
        let hint = manual_update_hint(Channel::Preview);
        assert!(hint.contains("https://github.com/object-pl/taco-installer/releases"));
        assert!(hint.contains("preview"));
    }
}
