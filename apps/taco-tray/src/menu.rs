//! The menu of the tray as data: which entries it has, in which order, and which of them are
//! enabled or checked. The operating system's tray backend (`win.rs`, `linux.rs`) turns the
//! entries into its own menu and reports a click as a [`Command`]; everything between, the
//! state of the node and what a command does, is shared (`controller.rs`).

/// What a click on a menu entry asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Command {
    /// "Create a group on this device" or "Start the node again", shown while the node is not running.
    Action,
    NewWindow,
    Pair,
    Join,
    Leave,
    Pause,
    Login,
    Exclusions,
    Dir,
    Log,
    Quit,
}

impl Command {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub const ALL: [Command; 11] = [
        Command::Action,
        Command::NewWindow,
        Command::Pair,
        Command::Join,
        Command::Leave,
        Command::Pause,
        Command::Login,
        Command::Exclusions,
        Command::Dir,
        Command::Log,
        Command::Quit,
    ];

    /// The identifier a backend gives its menu item, so that a click maps back to the command.
    pub fn id(self) -> &'static str {
        match self {
            Command::Action => "action",
            Command::NewWindow => "new-window",
            Command::Pair => "pair",
            Command::Join => "join",
            Command::Leave => "leave",
            Command::Pause => "pause",
            Command::Login => "login",
            Command::Exclusions => "exclusions",
            Command::Dir => "dir",
            Command::Log => "log",
            Command::Quit => "quit",
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn from_id(id: &str) -> Option<Command> {
        Command::ALL.into_iter().find(|c| c.id() == id)
    }

    fn label(self) -> &'static str {
        match self {
            Command::Action => "",
            Command::NewWindow => "New Taco window",
            Command::Pair => "Pair a device (shows a code)",
            Command::Join => "Join a group (code from the clipboard)",
            Command::Leave => "Leave this group",
            Command::Pause => "Pause accepting tasks",
            Command::Login => "Start at login",
            Command::Exclusions => "Exclusions (open machine.toml)",
            Command::Dir => "Open the group folder",
            Command::Log => "Open log",
            Command::Quit => "Quit",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A disabled line of text.
    Info(String),
    Separator,
    Item {
        command: Command,
        label: String,
        enabled: bool,
        /// `Some` for an entry with a check mark.
        checked: Option<bool>,
    },
    /// A submenu with its own entries.
    Submenu {
        label: String,
        entries: Vec<Entry>,
    },
}

/// What the entries depend on besides the information lines.
pub struct Flags<'a> {
    /// The command offered while the node is not running (its text), `None` while it runs.
    pub action: Option<&'a str>,
    pub running: bool,
    pub paused: bool,
    pub login: bool,
}

/// The entries of the menu: the information lines of the view, then the commands.
pub fn entries(info: &[String], flags: &Flags) -> Vec<Entry> {
    let item = |command: Command, enabled: bool, checked: Option<bool>| Entry::Item {
        command,
        label: command.label().to_owned(),
        enabled,
        checked,
    };
    let mut out: Vec<Entry> = info.iter().cloned().map(Entry::Info).collect();
    out.push(Entry::Separator);
    if let Some(text) = flags.action {
        out.push(Entry::Item { command: Command::Action, label: text.to_owned(), enabled: true, checked: None });
    }
    out.push(item(Command::NewWindow, true, None));
    out.push(Entry::Separator);
    out.push(Entry::Submenu {
        label: "Group".to_owned(),
        entries: vec![
            item(Command::Pair, true, None),
            item(Command::Join, true, None),
            Entry::Separator,
            item(Command::Dir, true, None),
            Entry::Separator,
            item(Command::Leave, true, None),
        ],
    });
    out.push(Entry::Submenu {
        label: "This machine".to_owned(),
        entries: vec![
            item(Command::Pause, flags.running, Some(flags.paused)),
            item(Command::Login, true, Some(flags.login)),
            Entry::Separator,
            item(Command::Exclusions, true, None),
            item(Command::Log, true, None),
        ],
    });
    out.push(Entry::Separator);
    out.push(item(Command::Quit, true, None));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .flat_map(|e| match e {
                Entry::Submenu { label, entries } => std::iter::once(format!("{label} >"))
                    .chain(labels(entries).into_iter().map(|l| format!("  {l}")))
                    .collect::<Vec<_>>(),
                other => labels_one(other),
            })
            .collect()
    }

    fn labels_one(e: &Entry) -> Vec<String> {
        vec![match e {
            Entry::Submenu { .. } => unreachable!(),
            Entry::Info(t) => format!("info: {t}"),
            Entry::Separator => "-".to_owned(),
            Entry::Item { label, enabled, checked, .. } => {
                let mark = match checked {
                    Some(true) => "[x] ",
                    Some(false) => "[ ] ",
                    None => "",
                };
                format!("{mark}{label}{}", if *enabled { "" } else { " (disabled)" })
            }
        }]
    }

    #[test]
    fn a_running_node_has_information_then_the_commands_grouped_in_submenus() {
        let flags = Flags { action: None, running: true, paused: false, login: true };
        let got = labels(&entries(&["Taco node desk".to_owned()], &flags));
        assert_eq!(
            got,
            [
                "info: Taco node desk",
                "-",
                "New Taco window",
                "-",
                "Group >",
                "  Pair a device (shows a code)",
                "  Join a group (code from the clipboard)",
                "  -",
                "  Open the group folder",
                "  -",
                "  Leave this group",
                "This machine >",
                "  [ ] Pause accepting tasks",
                "  [x] Start at login",
                "  -",
                "  Exclusions (open machine.toml)",
                "  Open log",
                "-",
                "Quit",
            ]
        );
    }

    #[test]
    fn a_node_that_is_not_running_offers_its_action_and_cannot_be_paused() {
        let flags =
            Flags { action: Some("Create a group on this device"), running: false, paused: false, login: false };
        let got = labels(&entries(&[], &flags));
        assert_eq!(got[1], "Create a group on this device");
        assert_eq!(got[2], "New Taco window");
        assert!(got.contains(&"  [ ] Pause accepting tasks (disabled)".to_owned()), "{got:?}");
    }

    #[test]
    fn every_command_maps_back_from_its_id() {
        for c in Command::ALL {
            assert_eq!(Command::from_id(c.id()), Some(c));
        }
        assert_eq!(Command::from_id("nope"), None);
    }
}
