//! The terminal panel's session: a program on the local PTY (`taco-exec`) whose output feeds the
//! terminal model (`taco-term`), and the translation of keys into the bytes a terminal sends.

use std::io;
use std::path::Path;
use std::time::Duration;

use taco_exec::Command;
use taco_exec::pty::{PtyRun, RunEvent};
use taco_term::Terminal;
use taco_ui::Keystroke;

pub struct TerminalSession {
    pub term: Terminal,
    run: PtyRun,
    /// Set when the program ended.
    pub exit: Option<i32>,
}

impl TerminalSession {
    /// Starts `command` with `cwd` (the workspace root on this device) in a terminal of
    /// `cols` by `rows` cells.
    pub fn spawn(command: &Command, cwd: &Path, cols: u16, rows: u16) -> io::Result<TerminalSession> {
        let run = PtyRun::spawn_sized(command, cwd, rows, cols)?;
        Ok(TerminalSession { term: Terminal::new(cols as usize, rows as usize), run, exit: None })
    }

    /// Takes the output that has arrived and feeds it to the model. True when anything changed.
    pub fn pump(&mut self) -> bool {
        let mut changed = false;
        while self.exit.is_none() {
            match self.run.recv_timeout(Duration::ZERO) {
                Ok(Some(RunEvent::Output(bytes))) => {
                    self.term.feed(&bytes);
                    let reply = self.term.take_replies();
                    if !reply.is_empty() {
                        let _ = self.run.write_input(&reply);
                    }
                    changed = true;
                }
                Ok(Some(RunEvent::Exit(info))) => {
                    self.exit = Some(info.code);
                    changed = true;
                }
                Ok(None) => break,
                Err(_) => {
                    self.exit.get_or_insert(-1);
                    break;
                }
            }
        }
        changed
    }

    pub fn write(&self, bytes: &[u8]) {
        if self.exit.is_none() {
            let _ = self.run.write_input(bytes);
        }
    }

    /// Fits the model and the PTY to a new size in cells.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        if (cols as usize, rows as usize) != (self.term.cols(), self.term.rows()) {
            self.term.resize(cols as usize, rows as usize);
            let _ = self.run.resize(rows, cols);
        }
    }
}

/// The shell to start: the setting, else the platform's.
pub fn shell_command(setting: Option<&str>) -> Command {
    let program = match setting {
        Some(p) => p.to_owned(),
        None if cfg!(windows) => "powershell.exe".to_owned(),
        None if cfg!(target_os = "android") => "/system/bin/sh".to_owned(),
        None => std::env::var("SHELL").unwrap_or_else(|_| "sh".to_owned()),
    };
    let mut command = Command::new(&program, &[]);
    command.env.push(("TERM".to_owned(), "xterm-256color".to_owned()));
    command
}

/// The bytes a terminal sends for a key that is not plain text; `None` for keys with no
/// meaning to a terminal (and for plain characters, which arrive as text).
pub fn key_bytes(key: &Keystroke) -> Option<Vec<u8>> {
    let m = key.mods;
    let named: Option<&[u8]> = match key.key.as_str() {
        "enter" => Some(b"\r"),
        "backspace" => Some(b"\x7f"),
        "tab" if m.shift => Some(b"\x1b[Z"),
        "tab" => Some(b"\t"),
        "escape" => Some(b"\x1b"),
        "arrowup" => Some(b"\x1b[A"),
        "arrowdown" => Some(b"\x1b[B"),
        "arrowright" => Some(b"\x1b[C"),
        "arrowleft" => Some(b"\x1b[D"),
        "home" => Some(b"\x1b[H"),
        "end" => Some(b"\x1b[F"),
        "insert" => Some(b"\x1b[2~"),
        "delete" => Some(b"\x1b[3~"),
        "pageup" => Some(b"\x1b[5~"),
        "pagedown" => Some(b"\x1b[6~"),
        _ => None,
    };
    if let Some(b) = named {
        return Some(b.to_vec());
    }
    let mut chars = key.key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return None };
    if m.ctrl && c.is_ascii_alphabetic() {
        return Some(vec![c.to_ascii_lowercase() as u8 & 0x1f]);
    }
    if m.alt && !m.ctrl {
        let mut out = vec![0x1b];
        out.extend_from_slice(c.to_string().as_bytes());
        return Some(out);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use taco_ui::Modifiers;

    fn ks(s: &str) -> Keystroke {
        Keystroke::parse(s).unwrap()
    }

    #[test]
    fn keys_become_terminal_bytes() {
        assert_eq!(key_bytes(&ks("enter")), Some(b"\r".to_vec()));
        assert_eq!(key_bytes(&ks("ctrl-c")), Some(vec![3]));
        assert_eq!(key_bytes(&ks("ctrl-d")), Some(vec![4]));
        assert_eq!(key_bytes(&ks("up")), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_bytes(&ks("alt-b")), Some(b"\x1bb".to_vec()));
        assert_eq!(key_bytes(&Keystroke::new("a", Modifiers::NONE)), None);
        assert_eq!(key_bytes(&ks("shift-tab")), Some(b"\x1b[Z".to_vec()));
    }

    #[test]
    fn a_program_runs_on_the_pty_and_its_output_reaches_the_grid() {
        let command = if cfg!(windows) {
            Command::new("cmd.exe", &["/c", "echo taco-terminal-ok"])
        } else {
            Command::new("sh", &["-c", "echo taco-terminal-ok"])
        };
        let dir = std::env::temp_dir();
        let mut session = TerminalSession::spawn(&command, &dir, 80, 24).expect("spawn");
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while session.exit.is_none() && std::time::Instant::now() < deadline {
            session.pump();
            std::thread::sleep(Duration::from_millis(20));
        }
        session.pump();
        assert_eq!(session.exit, Some(0));
        assert!(session.term.text().contains("taco-terminal-ok"), "{:?}", session.term.text());
    }
}
