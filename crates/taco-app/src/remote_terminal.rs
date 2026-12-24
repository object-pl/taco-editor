//! A terminal on another device of the group: "Terminal: New terminal on..." lists the devices that
//! are online, not paused and do not exclude shells, the choice opens a shell there through a
//! [`ShellConnector`], and the terminal panel shows it like a local one, with the machine's name
//! in its title. A device with no PTY (a tablet, the browser) offers this where the local
//! terminal would be.
//!
//! Opening blocks on the network, so it runs on a thread of its own and the result is read once a
//! frame (`pump_remote_terminal`).

use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use taco_node::shell::{RemoteTerminal, ShellConnector};
use taco_ui::tokens::layout;
use taco_ui::widgets::{ButtonKind, button};
use taco_ui::{Access, Cx, Element, Id, Role, div, text};

use crate::app::{App, Msg, PaletteItem, PaletteMode, send};
use crate::panels::Panel;
use crate::search::rank;
use crate::terminal::{RemotePty, TerminalSession};

/// The size a remote terminal starts with; the panel resizes it to its view at once.
const START_COLS: u16 = 100;
const START_ROWS: u16 = 24;

type Opened = Result<Box<dyn RemoteTerminal>, String>;

#[derive(Default)]
pub(crate) struct RemoteTerminals {
    connector: Option<Arc<dyn ShellConnector>>,
    /// The node a shell is being opened on, and where the answer comes.
    pending: Option<(String, Receiver<Opened>)>,
    /// Why this device has no local terminal, once starting one has failed.
    pub(crate) no_pty: Option<String>,
}

impl App {
    /// Gives the application the way to shells on other nodes of the group.
    pub fn set_shell_connector(&mut self, connector: Arc<dyn ShellConnector>) {
        self.remote.connector = Some(connector);
    }

    pub(crate) fn has_shell_connector(&self) -> bool {
        self.remote.connector.is_some()
    }

    /// The devices a shell can be opened on, and for the others why not.
    fn shell_candidates(&self) -> (Vec<(String, String)>, Vec<String>) {
        let mut ok = Vec::new();
        let mut not = Vec::new();
        let Some(view) = &self.group.view else { return (ok, not) };
        for d in view.devices.iter().filter(|d| !d.this) {
            let why = if !d.online {
                Some("is offline")
            } else if d.paused {
                Some("is paused")
            } else if !d.accepts_kind("shell") {
                Some("refuses shells")
            } else {
                None
            };
            match why {
                None => ok.push((d.name.clone(), d.form_factor.clone().unwrap_or_default())),
                Some(why) => not.push(format!("{} {why}", d.name)),
            }
        }
        (ok, not)
    }

    /// "Terminal: New terminal on...": the palette of the devices, or the reason there is none.
    pub(crate) fn remote_terminal_command(&mut self, cx: &mut Cx) {
        if self.remote.connector.is_none() {
            self.say("This device has no group node, so it cannot open a shell on another device");
            return;
        }
        if self.live().is_none() {
            self.say("Open a folder first: a terminal belongs to a workspace");
            return;
        }
        let (ok, not) = self.shell_candidates();
        if ok.is_empty() {
            let why = if not.is_empty() { "no other device is in the group".to_owned() } else { not.join(", ") };
            self.say(format!("No device takes a shell now: {why}"));
            return;
        }
        self.open_palette(cx, PaletteMode::Machines);
    }

    /// The items of the palette of devices for `query`.
    pub(crate) fn machine_items(&self, query: &str) -> Vec<PaletteItem> {
        let (ok, _) = self.shell_candidates();
        rank(query, ok.iter().map(|(n, _)| n.as_str()))
            .into_iter()
            .filter_map(|(_, name)| {
                let (name, form) = ok.iter().find(|(n, _)| n == name)?;
                Some(PaletteItem {
                    label: name.clone(),
                    detail: Some(form.clone()).filter(|f| !f.is_empty()),
                    run: Msg::RemoteTerminal(name.clone()),
                })
            })
            .collect()
    }

    /// Opens a shell on `node` on a thread of its own.
    pub(crate) fn open_remote_terminal(&mut self, cx: &mut Cx, node: String) {
        let Some(connector) = self.remote.connector.clone() else { return };
        if let Some((busy, _)) = &self.remote.pending {
            let busy = busy.clone();
            self.say(format!("Still opening a shell on {busy}"));
            return;
        }
        let project = self
            .slots
            .get(self.active)
            .and_then(|s| s.root.as_ref())
            .and_then(|r| r.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (tx, rx) = channel();
        let target = node.clone();
        std::thread::spawn(move || {
            let result = connector.open(&target, &project, START_ROWS, START_COLS).map_err(|e| e.to_string());
            let _ = tx.send(result);
        });
        self.say(format!("Opening a shell on {node}..."));
        self.remote.pending = Some((node, rx));
        cx.request_frame_at(cx.now() + 0.1);
    }

    /// Takes the answer of the thread that opened a shell. Called with the platform's services.
    pub(crate) fn pump_remote_terminal(&mut self, cx: &mut Cx) {
        let Some((node, rx)) = &self.remote.pending else { return };
        let node = node.clone();
        let answer = match rx.try_recv() {
            Ok(a) => a,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                // The device slept or does not answer: the dial is on, and the status bar says so once.
                self.say_connecting_once(&format!("shell:{node}"));
                cx.request_frame_at(cx.now() + 0.1);
                return;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err("the thread ended without an answer".to_owned()),
        };
        self.remote.pending = None;
        self.connecting_over(&format!("shell:{node}"));
        match answer {
            Ok(terminal) => {
                let started = terminal.started();
                let mut session = TerminalSession::on(Box::new(RemotePty(terminal)), START_COLS, START_ROWS);
                session.machine = Some(node.clone());
                let Some(live) = self.live_mut() else { return };
                live.terminal = Some(std::rc::Rc::new(std::cell::RefCell::new(session)));
                self.say(format!("Terminal on {node} started ({started})"));
                self.show_panel(cx, Panel::Terminal);
                self.focus_panel(cx, Panel::Terminal);
            }
            Err(why) => self.say(format!("Could not open a shell on {node}: {why}")),
        }
        cx.notify();
    }

    /// The body of the terminal panel while there is no terminal.
    pub(crate) fn terminal_missing(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        // A shell that is being opened: the panel says what is going on, and "connecting" while the
        // device is being dialed (see `connecting_devices`).
        let opening = self.remote.pending.as_ref().map(|(node, _)| {
            if self.connecting_devices().contains(node) {
                format!("Connecting to {node}...")
            } else {
                format!("Opening a shell on {node}...")
            }
        });
        let (words, offer) = match (&self.remote.no_pty, &self.remote.connector) {
            (Some(why), Some(_)) => (
                format!(
                    "This device has no local terminal ({why}). Terminal: New terminal on... opens a shell on another device of the group."
                ),
                true,
            ),
            (Some(why), None) => (
                format!(
                    "This device has no local terminal ({why}) and no group node to open a shell on another device. \
                     Create or join a group, then use Terminal: New terminal on..."
                ),
                false,
            ),
            (None, _) => {
                ("No terminal is running. Use Terminal: Restart terminal from the command palette.".to_owned(), false)
            }
        };
        let (words, offer) = match opening {
            Some(line) => (line, false),
            None => (words, offer),
        };
        let note = text(&words, t.ui_text(), t.text_muted).wrapped().access(Access::new(Role::Label).label(&words));
        let mut col = div().col().gap(8.0).p(layout::TEXT_INSET).child(note);
        if offer {
            col = col.child(div().row().child(button(
                cx,
                Id::new("terminal-remote"),
                "New terminal on...",
                ButtonKind::Secondary,
                move |cx| send(cx, q, Msg::Command("terminal.remote")),
            )));
        }
        col
    }
}
