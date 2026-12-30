//! The terminal panel's session: a program on the platform's PTY whose output feeds the
//! terminal model (`taco-term`), and the translation of keys into the bytes a terminal sends.

use std::time::{Duration, Instant};

use taco_platform::{Platform, PlatformError, Pty, PtyEvent, PtySpec};
use taco_term::Terminal;
use taco_ui::Keystroke;

pub struct TerminalSession {
    pub term: Terminal,
    pty: Box<dyn Pty>,
    /// Set when the program ended.
    pub exit: Option<i32>,
    /// The device the shell runs on when it is not this one.
    pub machine: Option<String>,
    /// The last output or input: while it is recent the terminal is looked at often.
    active_at: Instant,
}

impl TerminalSession {
    /// Starts `spec` on the platform in a terminal of `cols` by `rows` cells.
    pub fn spawn(
        platform: &mut dyn Platform,
        mut spec: PtySpec,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalSession, PlatformError> {
        spec.rows = rows;
        spec.cols = cols;
        let pty = platform.spawn_pty(&spec)?;
        Ok(TerminalSession::on(pty, cols, rows))
    }

    /// A session on a PTY that is already running with `cols` by `rows` cells.
    pub fn on(pty: Box<dyn Pty>, cols: u16, rows: u16) -> TerminalSession {
        TerminalSession {
            term: Terminal::new(cols as usize, rows as usize),
            pty,
            exit: None,
            machine: None,
            active_at: Instant::now(),
        }
    }

    /// Takes the output that has arrived and feeds it to the model. True when anything changed.
    pub fn pump(&mut self) -> bool {
        let mut changed = false;
        while self.exit.is_none() {
            match self.pty.poll(Duration::ZERO) {
                Some(PtyEvent::Output(bytes)) => {
                    self.term.feed(&bytes);
                    self.active_at = Instant::now();
                    let reply = self.term.take_replies();
                    if !reply.is_empty() {
                        let _ = self.pty.write(&reply);
                    }
                    changed = true;
                }
                Some(PtyEvent::Exit(code)) => {
                    self.exit = Some(code);
                    changed = true;
                }
                None => break,
            }
        }
        changed
    }

    pub fn write(&mut self, bytes: &[u8]) {
        if self.exit.is_none() {
            self.active_at = Instant::now();
            let _ = self.pty.write(bytes);
        }
    }

    /// How soon to look for output again: often while the terminal is busy or was just typed
    /// in, rarely when it has been quiet, never after the program ended. Every look is a whole
    /// frame of the window.
    pub fn next_look(&self) -> Option<f64> {
        if self.exit.is_some() {
            return None;
        }
        let quiet = self.active_at.elapsed();
        Some(if quiet < Duration::from_secs(1) {
            0.03
        } else if quiet < Duration::from_secs(10) {
            0.25
        } else {
            0.5
        })
    }

    /// Fits the model and the PTY to a new size in cells.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        if (cols as usize, rows as usize) != (self.term.cols(), self.term.rows()) {
            self.term.resize(cols as usize, rows as usize);
            let _ = self.pty.resize(rows, cols);
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        if self.exit.is_none() {
            let _ = self.pty.kill();
        }
    }
}

/// A shell on another node of the group as a PTY of this device: what is typed goes to the node and
/// what the shell writes comes back, so the terminal panel needs no other code for it.
pub struct RemotePty(pub Box<dyn taco_node::shell::RemoteTerminal>);

impl Pty for RemotePty {
    fn write(&mut self, bytes: &[u8]) -> Result<(), PlatformError> {
        self.0.write(bytes).map_err(PlatformError::from)
    }

    fn poll(&mut self, timeout: Duration) -> Option<PtyEvent> {
        Some(match self.0.poll(timeout)? {
            taco_node::shell::TerminalEvent::Output(bytes) => PtyEvent::Output(bytes),
            taco_node::shell::TerminalEvent::Exit(code) => PtyEvent::Exit(code),
        })
    }

    fn resize(&mut self, rows: u16, cols: u16) -> Result<(), PlatformError> {
        self.0.resize(rows, cols).map_err(PlatformError::from)
    }

    fn kill(&mut self) -> Result<(), PlatformError> {
        self.0.kill().map_err(PlatformError::from)
    }
}

/// The shell to start: the setting, else the platform's.
pub fn shell_spec(setting: Option<&str>) -> PtySpec {
    let program = match setting {
        Some(p) => p.to_owned(),
        None if cfg!(windows) => "powershell.exe".to_owned(),
        None if cfg!(target_os = "android") => "/system/bin/sh".to_owned(),
        None => std::env::var("SHELL").unwrap_or_else(|_| "sh".to_owned()),
    };
    PtySpec { program, env: vec![("TERM".to_owned(), "xterm-256color".to_owned())], ..PtySpec::default() }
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
    fn output_of_the_pty_reaches_the_grid_and_the_size_follows_the_panel() {
        let mut platform = taco_platform::headless::HeadlessPlatform::default();
        let spec = PtySpec { program: "sh".into(), ..PtySpec::default() };
        let mut session = TerminalSession::spawn(&mut platform, spec, 100, 24).expect("spawn");
        assert_eq!(platform.pty_size(), (24, 100));
        session.write(b"taco-terminal-ok\r\n");
        assert!(session.pump());
        assert!(session.term.text().contains("taco-terminal-ok"), "{:?}", session.term.text());
        session.resize(60, 10);
        assert_eq!(platform.pty_size(), (10, 60));
        assert_eq!((session.term.cols(), session.term.rows()), (60, 10));
    }
}
