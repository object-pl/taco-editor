//! The commands of the editor: one table that the palette, the menus and the keymap read.
//!
//! A command has an id (`file.save`), a title for the palette and, optionally, the key that is
//! bound to it. The key is bound in [`keymap`] to the action `command::<id>`; the root element
//! of the view handles every such action by sending the command to the mediator, so a command
//! has one entry point whether it comes from a key, a menu or the palette.

use taco_ui::Keymap;
use taco_ui::widgets::default_keymap;

use crate::search::rank;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    pub id: &'static str,
    pub title: &'static str,
    /// Key spec as `Keystroke::parse` reads it.
    pub keys: Option<&'static str>,
    /// The action name in the keymap and on the root element: `command::` and the id.
    pub action: &'static str,
}

macro_rules! c {
    ($id:literal, $title:literal, $keys:expr) => {
        Command { id: $id, title: $title, keys: $keys, action: concat!("command::", $id) }
    };
}

/// Every command, in the order the palette lists them for an empty query.
pub const COMMANDS: &[Command] = &[
    c!("file.new", "File: New file...", Some("ctrl-n")),
    c!("folder.new", "File: New folder...", None),
    c!("file.rename", "File: Rename...", Some("f2")),
    c!("file.delete", "File: Delete...", None),
    c!("file.save", "File: Save", Some("ctrl-s")),
    c!("file.save_all", "File: Save all", Some("ctrl-shift-s")),
    c!("file.close", "File: Close tab", Some("ctrl-w")),
    c!("file.copy_path", "File: Copy path", None),
    c!("file.copy_relative_path", "File: Copy relative path", None),
    c!("file.reveal_in_explorer", "File: Reveal in Explorer", None),
    c!("file.reload", "File: Reload from disk", None),
    c!("file.open", "Go to file...", Some("ctrl-p")),
    c!("folder.open", "File: Open folder... (Ctrl+K Ctrl+O)", None),
    c!("folder.recent", "File: Open recent", None),
    c!("folder.add", "File: Add folder to workspace...", None),
    c!("folder.remove", "File: Remove folder from workspace", None),
    c!("palette.open", "Show all commands", Some("ctrl-shift-p")),
    c!("search.open", "Search: Find in files", Some("ctrl-shift-f")),
    c!("view.explorer", "View: Show explorer", Some("ctrl-shift-e")),
    c!("view.sidebar", "View: Toggle side bar", Some("ctrl-b")),
    c!("view.reset_layout", "View: Reset layout", None),
    c!("view.split_right", "View: Split editor right", Some("ctrl-\\")),
    c!("view.split_down", "View: Split editor down", None),
    c!("view.next_editor", "View: Focus next editor", None),
    c!("view.previous_editor", "View: Focus previous editor", None),
    c!("view.editor_1", "View: Focus editor 1", Some("ctrl-1")),
    c!("view.editor_2", "View: Focus editor 2", Some("ctrl-2")),
    c!("view.editor_3", "View: Focus editor 3", Some("ctrl-3")),
    c!("view.move_editor", "View: Move editor to next panel", None),
    c!("view.close_editor", "View: Close editor panel", None),
    c!("view.close_others", "View: Close others", None),
    c!("view.close_right", "View: Close to the right", None),
    c!("view.close_saved", "View: Close saved", None),
    c!("view.close_all", "View: Close all", None),
    c!("view.pin_tab", "View: Pin tab", None),
    c!("view.unpin_tab", "View: Unpin tab", None),
    c!("view.next_region", "View: Focus the next region", Some("f6")),
    c!("view.previous_region", "View: Focus the previous region", Some("shift-f6")),
    c!("view.terminal", "View: Toggle terminal", Some("ctrl-j")),
    c!("view.problems", "View: Show problems", Some("ctrl-shift-m")),
    c!("view.tasks", "View: Show tasks", Some("ctrl-shift-b")),
    c!("view.tests", "View: Show test explorer", Some("ctrl-alt-t")),
    c!("task.build", "Tasks: Run cargo build", None),
    c!("task.stop", "Tasks: Stop the running task", None),
    c!("tests.run_all", "Tests: Run all", None),
    c!("tests.run_failed", "Tests: Rerun failed", None),
    c!("tests.run_caret", "Tests: Run the test at the caret", None),
    c!("tests.refresh", "Tests: Refresh the list from the files", None),
    c!("view.agent_sessions", "View: Show agent sessions", None),
    c!("view.agents", "View: Show agents", Some("ctrl-shift-a")),
    c!("view.web", "View: Show web", None),
    c!("agents.review", "Agents: Review the selected agent's branch", None),
    c!("view.group", "View: Show group", Some("ctrl-alt-g")),
    c!("terminal.new", "Terminal: Restart terminal", None),
    c!("terminal.remote", "Terminal: New terminal on...", None),
    c!("tab.next", "Tab: Next tab", Some("ctrl-pagedown")),
    c!("tab.previous", "Tab: Previous tab", Some("ctrl-pageup")),
    c!("editor.fold", "Editor: Fold at caret", Some("ctrl-shift-[")),
    c!("editor.unfold", "Editor: Unfold at caret", Some("ctrl-shift-]")),
    c!("editor.fold_all", "Editor: Fold all", None),
    c!("editor.unfold_all", "Editor: Unfold all", None),
    c!("diff.saved", "File: Compare with saved", None),
    c!("git.changes", "Source control: Changes (git)", Some("ctrl-shift-g")),
    c!("editor.complete", "Editor: Show completions", Some("ctrl-space")),
    c!("editor.hover", "Editor: Show hover (Ctrl+K Ctrl+I)", None),
    c!("editor.definition", "Editor: Go to definition", Some("f12")),
    c!("editor.references", "Editor: Find references", Some("shift-f12")),
    c!("editor.back", "Editor: Go back", Some("alt-left")),
    c!("problem.next", "Problems: Next problem", Some("f8")),
    c!("problem.previous", "Problems: Previous problem", Some("shift-f8")),
    c!("workspace.switch", "Workspace: Switch workspace", None),
    c!("settings.open_project", "Settings: Open project settings", None),
    c!("settings.open_machine", "Settings: Open machine settings", None),
    c!("settings.open_group", "Settings: Open group settings", None),
    c!("settings.reload", "Settings: Reload settings files", None),
    c!("updates.check", "Settings: Check for updates", None),
    c!("updates.install_now", "Settings: Install the available update", None),
    c!("updates.toggle_check", "Settings: Check for updates automatically", None),
    c!("updates.toggle_install", "Settings: Install updates without asking", None),
    c!("agents.open_pages_ask", "Settings: Agent pages — ask before opening", None),
    c!("agents.open_pages_auto", "Settings: Agent pages — open automatically", None),
    c!("agents.open_pages_never", "Settings: Agent pages — never embed (external browser)", None),
    c!("session.open", "Session: Open (wait for the other device)", None),
    c!("session.take", "Session: Take session", None),
    c!("session.release", "Session: Release session", None),
    c!("session.fork", "Session: Open fork", None),
    c!("session.snapshot", "Session: Snapshot now", None),
    c!("session.info", "Session: Show state", None),
    c!("device.pair", "Device: Pair a device (QR code)", None),
    c!("device.join", "Device: Join a group (scan or type the pairing code)", None),
    c!("group.leave", "Group: Leave this group", None),
    c!("device.rename", "Device: Rename this device", None),
    c!("theme.choose", "Theme: Choose theme", None),
    c!("theme.toggle_contrast", "Theme: Toggle high contrast", Some("ctrl-alt-h")),
    c!("theme.toggle_motion", "Theme: Toggle reduced motion", Some("ctrl-alt-m")),
];

/// The category of a title: "View" in "View: Toggle side bar". A title without a "Category: " prefix
/// ("Go to file...") has none.
pub fn category(title: &str) -> Option<&str> {
    title.split_once(": ").map(|(category, _)| category)
}

/// A title without its category: "Toggle side bar". The menus show this; the palette shows the whole title.
pub fn action_name(title: &str) -> &str {
    title.split_once(": ").map_or(title, |(_, name)| name)
}

pub fn find(id: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.id == id)
}

/// The widget bindings plus the application's: every command with a key, in the root context.
pub fn keymap() -> Keymap {
    let mut k = default_keymap();
    for command in COMMANDS {
        if let Some(keys) = command.keys {
            k.bind(keys, command.action, Some("App"));
        }
    }
    // Second keys for the tabs, as in other editors: Ctrl+Tab and Ctrl+Shift+Tab step through them.
    k.bind("ctrl-tab", "command::tab.next", Some("App"));
    k.bind("ctrl-shift-tab", "command::tab.previous", Some("App"));
    // Context menu for the focused tab strip, mirroring `tree::menu` in the Explorer tree.
    k.bind("shift-f10", "tabs::menu", Some("TabList"));
    k.bind("alt-enter", "tabs::menu", Some("TabList"));
    k
}

/// Commands whose title matches `query`, best first.
pub fn matching(query: &str) -> Vec<&'static Command> {
    let titles: Vec<&str> = COMMANDS.iter().map(|c| c.title).collect();
    rank(query, titles).into_iter().filter_map(|(_, title)| COMMANDS.iter().find(|c| c.title == title)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_tab_and_ctrl_shift_tab_step_through_the_tabs() {
        let k = keymap();
        let resolve = |keys: &str| k.resolve(&taco_ui::Keystroke::parse(keys).unwrap(), &["App"]);
        assert!(resolve("ctrl-tab").contains(&"command::tab.next"));
        assert!(resolve("ctrl-shift-tab").contains(&"command::tab.previous"));
    }

    #[test]
    fn every_command_has_an_action_and_every_key_parses() {
        for command in COMMANDS {
            assert!(command.action.ends_with(command.id));
            if let Some(keys) = command.keys {
                taco_ui::Keystroke::parse(keys).unwrap_or_else(|e| panic!("{}: {e}", command.id));
            }
        }
        let mut ids: Vec<&str> = COMMANDS.iter().map(|c| c.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), COMMANDS.len(), "ids are unique");
        let _ = keymap();
    }

    #[test]
    fn a_title_splits_into_category_and_action() {
        assert_eq!(category("View: Toggle side bar"), Some("View"));
        assert_eq!(action_name("View: Toggle side bar"), "Toggle side bar");
        assert_eq!(category("Go to file..."), None);
        assert_eq!(action_name("Go to file..."), "Go to file...");
        assert_eq!(action_name("Editor: Show hover (Ctrl+K Ctrl+I)"), "Show hover (Ctrl+K Ctrl+I)");
    }

    #[test]
    fn no_two_commands_share_a_key() {
        let mut keys: Vec<&str> = COMMANDS.iter().filter_map(|c| c.keys).collect();
        keys.sort_unstable();
        let n = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), n);
    }

    #[test]
    fn the_palette_finds_a_command_by_a_few_letters() {
        let found = matching("savall");
        assert_eq!(found.first().map(|c| c.id), Some("file.save_all"));
        assert_eq!(matching("").len(), COMMANDS.len());
        assert!(matching("zzzz").is_empty());
    }
}
