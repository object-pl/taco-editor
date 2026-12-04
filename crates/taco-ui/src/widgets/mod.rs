//! The widgets. Each is a function that builds an [`Element`](crate::Element) from entity state;
//! none keeps state of its own. Every one of them sets an accessibility node.

mod button;
mod diff;
mod dock;
mod editor_slot;
mod icon_button;
mod input;
mod list;
mod menu;
mod panel;
mod scroll;
mod split;
mod status;
mod tabs;
mod toggle;
mod tree;

pub use button::{ButtonKind, button};
pub use diff::{
    DiffHandles, DiffMode, DiffModel, DiffState, HunkAction, HunkInfo, HunkKind, Row, RowKind, Spans, diff_view,
};
pub use dock::{DockEvent, DockPanel, DockState, dock, dock_rounded, panel_id as dock_panel_id};
pub use editor_slot::{EditorHooks, ViewSlot, editor_slot, editor_slot_with};
pub use icon_button::{icon_button, segment};
pub use input::{InputHooks, InputLook, InputState, input, input_with};
pub use list::{ListState, RowContent, list};
pub use menu::{MenuEdges, MenuItem, MenuState, SUBMENU_DELAY, menu, menu_with, popup};
pub use panel::{Grip, PanelHeader, panel, panel_with};
pub use scroll::{HasScroll, Scroll};
pub use split::{Direction, Fixed, GAP, SplitState, split};
pub use status::{status_bar, status_region};
pub use tabs::{Tab, TabsLook, TabsState, tabs, tabs_in, tabs_with};
pub use toggle::toggle;
pub use tree::{TreeCallbacks, TreeNode, TreeState, tree};

use crate::keymap::Keymap;

/// The bindings the widgets expect. An application adds its own on top.
pub fn default_keymap() -> Keymap {
    let mut k = Keymap::new();
    diff::bind_keys(&mut k);
    k.bind("enter", "button::press", Some("Button")).bind("space", "button::press", Some("Button"));
    k.bind("space", "switch::toggle", Some("Switch")).bind("enter", "switch::toggle", Some("Switch"));

    k.bind("left", "tabs::prev", Some("TabList")).bind("right", "tabs::next", Some("TabList"));
    k.bind("home", "tabs::first", Some("TabList")).bind("end", "tabs::last", Some("TabList"));

    k.bind("left", "split::shrink", Some("SplitterColumns")).bind("right", "split::grow", Some("SplitterColumns"));
    k.bind("up", "split::shrink", Some("SplitterRows")).bind("down", "split::grow", Some("SplitterRows"));
    k.bind("shift-left", "split::shrink_big", Some("SplitterColumns")).bind(
        "shift-right",
        "split::grow_big",
        Some("SplitterColumns"),
    );
    k.bind("shift-up", "split::shrink_big", Some("SplitterRows")).bind(
        "shift-down",
        "split::grow_big",
        Some("SplitterRows"),
    );
    for context in ["SplitterColumns", "SplitterRows"] {
        k.bind("home", "split::smallest", Some(context)).bind("end", "split::largest", Some(context));
    }

    for context in ["List", "Tree", "Menu"] {
        k.bind("up", "list::prev", Some(context)).bind("down", "list::next", Some(context));
        k.bind("home", "list::first", Some(context)).bind("end", "list::last", Some(context));
        k.bind("pageup", "list::page_up", Some(context)).bind("pagedown", "list::page_down", Some(context));
        k.bind("enter", "list::activate", Some(context));
    }
    k.bind("space", "list::activate", Some("Menu"));
    // Left and Right move between the menus of the menu bar while one is open; Right opens a submenu, Left closes it.
    k.bind("left", "menu::left", Some("Menu")).bind("right", "menu::right", Some("Menu"));
    k.bind("right", "tree::expand", Some("Tree")).bind("left", "tree::collapse", Some("Tree"));
    k.bind("shift-f10", "tree::menu", Some("Tree")).bind("alt-enter", "tree::menu", Some("Tree"));

    for (keys, action) in [
        ("left", "input::left"),
        ("right", "input::right"),
        ("shift-left", "input::select_left"),
        ("shift-right", "input::select_right"),
        ("ctrl-left", "input::word_left"),
        ("ctrl-right", "input::word_right"),
        ("ctrl-shift-left", "input::select_word_left"),
        ("ctrl-shift-right", "input::select_word_right"),
        ("home", "input::home"),
        ("end", "input::end"),
        ("shift-home", "input::select_home"),
        ("shift-end", "input::select_end"),
        ("backspace", "input::backspace"),
        ("delete", "input::delete"),
        ("ctrl-backspace", "input::delete_word_left"),
        ("ctrl-delete", "input::delete_word_right"),
        ("mod-a", "input::select_all"),
        ("mod-c", "input::copy"),
        ("mod-x", "input::cut"),
        ("mod-v", "input::paste"),
        // The older clipboard keys of Windows and Linux.
        ("ctrl-insert", "input::copy"),
        ("shift-delete", "input::cut"),
        ("shift-insert", "input::paste"),
        ("enter", "input::submit"),
        ("up", "input::up"),
        ("down", "input::down"),
        ("escape", "input::escape"),
    ] {
        k.bind(keys, action, Some("Input"));
    }
    k
}
