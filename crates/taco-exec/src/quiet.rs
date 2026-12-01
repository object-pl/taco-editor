//! Programs a node starts for its own purposes (git, version probes) must not open a console
//! window when the node runs inside the tray process, which belongs to the windows subsystem and
//! has no console of its own: Windows would give each console program a new window.
//! (A hidden console of the parent does not help: with Windows Terminal as the default terminal
//! the console of a GUI process opens a terminal window.)

use std::process::Command;

/// `CREATE_NO_WINDOW`.
#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000;

/// Marks `command` so that it opens no window on Windows; does nothing elsewhere.
pub fn quiet(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(NO_WINDOW);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quiet_command_still_runs_and_returns_its_output() {
        let mut command = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/c", "echo", "hi"]);
            c
        } else {
            let mut c = Command::new("echo");
            c.arg("hi");
            c
        };
        let out = quiet(&mut command).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("hi"));
    }
}
