//! The panels of the window and their layout: which panels exist, where they start, how the
//! layout is kept per device and put back.
//!
//! Every panel is a card the person can show, hide, move by its header, resize and maximize
//! (`taco_ui::widgets::dock`). The panels are separate cards, not views of one bottom panel:
//! Volumetric has one view to a panel, and with separate panels two of them can be open side by
//! side (the terminal next to the problems) at the cost of one more button each in the rail.

use std::path::{Path, PathBuf};

use taco_ui::dock::{Dir, Layout, Node};
use taco_ui::widgets::{DockState, dock_panel_id};
use taco_ui::{Cx, Id};

use crate::app::{App, HostPaths};
use crate::icons::{ExtraIcon, Icon, extra_icon_sized, icon_sized};

/// A panel of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Explorer,
    Editor,
    Terminal,
    Problems,
    /// References or definitions found by the language server.
    References,
    /// The files git reports as changed.
    Changes,
    /// The tasks of the project and their output.
    Tasks,
    /// The test explorer.
    Tests,
    /// The list of agent sessions across the group's nodes.
    AgentSessions,
    /// The active agent session chat, approval requests, and session switcher.
    Agents,
    /// Embedded web page / video proposed by an agent (`docs/agent-present.md` §2).
    Web,
    /// The devices of the group and what they take and run.
    Group,
}

impl Panel {
    /// In the order of the rail: workspace, development tools, AI/web, and Group apart at the bottom.
    pub const ALL: [Panel; 12] = [
        Panel::Explorer,
        Panel::Editor,
        Panel::Changes,
        Panel::Terminal,
        Panel::Problems,
        Panel::Tasks,
        Panel::Tests,
        Panel::References,
        Panel::AgentSessions,
        Panel::Agents,
        Panel::Web,
        Panel::Group,
    ];

    /// The id in the layout and in the layout file.
    pub fn id(self) -> &'static str {
        match self {
            Panel::Explorer => "explorer",
            Panel::Editor => "editor",
            Panel::Terminal => "terminal",
            Panel::Problems => "problems",
            Panel::References => "references",
            Panel::Changes => "changes",
            Panel::Tasks => "tasks",
            Panel::Tests => "tests",
            Panel::AgentSessions => "agent-sessions",
            Panel::Agents => "agents",
            Panel::Web => "web",
            Panel::Group => "group",
        }
    }

    pub fn from_id(id: &str) -> Option<Panel> {
        Panel::ALL.into_iter().find(|p| p.id() == id)
    }

    /// The title of the header, the label of the rail button and of the View menu item.
    pub fn title(self) -> &'static str {
        match self {
            Panel::Explorer => "Explorer",
            Panel::Editor => "Editor",
            Panel::Terminal => "Terminal",
            Panel::Problems => "Problems",
            Panel::References => "References",
            Panel::Changes => "Source control",
            Panel::Tasks => "Tasks",
            Panel::Tests => "Test explorer",
            Panel::AgentSessions => "Agent sessions",
            Panel::Agents => "Agents",
            Panel::Web => "Web",
            Panel::Group => "Group",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Panel::Explorer => Icon::Files,
            Panel::Editor => Icon::Code,
            Panel::Terminal => Icon::Terminal,
            Panel::Problems => Icon::Problems,
            Panel::References => Icon::References,
            Panel::Changes => Icon::Changes,
            Panel::Tasks => Icon::Tasks,
            Panel::Tests => Icon::Tests,
            Panel::AgentSessions => Icon::Agents,
            Panel::Agents => Icon::Agents,
            Panel::Web => Icon::References,
            Panel::Group => Icon::Group,
        }
    }

    /// Renders the panel's icon at `size` px, using `ExtraIcon` for panels outside the kit's icon set.
    pub fn icon_element(self, color: taco_render::Color, size: f32) -> taco_ui::Element {
        match self {
            Panel::AgentSessions => extra_icon_sized(ExtraIcon::ListBullets, color, size),
            Panel::Web => extra_icon_sized(ExtraIcon::Globe, color, size),
            _ => icon_sized(self.icon(), color, size),
        }
    }

    /// The element of the card, for focus and for the tests.
    pub fn element(self) -> Id {
        dock_panel_id(App::dock_id(), self.id())
    }
}

/// The most editor panels a window has: the first and the ones made by splitting.
pub const MOST_EDITORS: usize = 6;

/// The id of the panel of the n-th editor (1 is the first): `editor`, `editor-2`, `editor-3`...
/// The first is the `Panel::Editor` of the rail; the others are made by "Split editor right" and
/// "Split editor down", live in the layout like any panel and go when the person closes them.
pub fn editor_panel_id(n: usize) -> String {
    if n <= 1 { Panel::Editor.id().to_owned() } else { format!("editor-{n}") }
}

/// The number of the editor with this panel id, 1 for the first; none for any other panel.
pub fn editor_number(id: &str) -> Option<usize> {
    if id == Panel::Editor.id() {
        return Some(1);
    }
    let n: usize = id.strip_prefix("editor-")?.parse().ok()?;
    (2..=MOST_EDITORS).contains(&n).then_some(n)
}

/// Named layout presets available from the command palette and `view.layout_preset`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutPreset {
    Default,
    Focus,
    Coding,
    Agents,
    Review,
}

impl LayoutPreset {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "default" => Some(Self::Default),
            "focus" => Some(Self::Focus),
            "coding" => Some(Self::Coding),
            "agents" => Some(Self::Agents),
            "review" => Some(Self::Review),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Focus => "Focus",
            Self::Coding => "Coding",
            Self::Agents => "Agents",
            Self::Review => "Review",
        }
    }
}

/// Builds one of Taco's named layout presets, keeping every panel in the tree.
pub fn preset_layout(preset: LayoutPreset) -> Layout {
    let mut layout = default_layout();
    match preset {
        LayoutPreset::Default => {}
        LayoutPreset::Focus => {
            layout.open = vec![Panel::Editor.id().to_owned()];
        }
        LayoutPreset::Coding => {
            layout.open =
                vec![Panel::Explorer.id().to_owned(), Panel::Editor.id().to_owned(), Panel::Terminal.id().to_owned()];
        }
        LayoutPreset::Agents => {
            layout.dock_panel(Panel::Agents.id(), taco_ui::dock::DockSide::Right);
            layout.open =
                vec![Panel::Explorer.id().to_owned(), Panel::Editor.id().to_owned(), Panel::Agents.id().to_owned()];
        }
        LayoutPreset::Review => {
            layout.dock_panel(Panel::Changes.id(), taco_ui::dock::DockSide::Left);
            layout.dock_panel(Panel::Agents.id(), taco_ui::dock::DockSide::Right);
            layout.open =
                vec![Panel::Changes.id().to_owned(), Panel::Editor.id().to_owned(), Panel::Agents.id().to_owned()];
        }
    }
    layout
}

/// Symbolic dock region of `panel_id` in `layout` (`left`, `right`, `top`, `bottom`, or `center`).
pub fn panel_docked_side(layout: &Layout, panel_id: &str) -> String {
    fn find(node: &Node, panel_id: &str, depth: usize) -> Option<&'static str> {
        match node {
            Node::Panel { id, .. } => (id == panel_id).then_some("center"),
            Node::Split { dir, children, .. } => {
                let len = children.len();
                for (i, child) in children.iter().enumerate() {
                    if let Some(inner) = find(child, panel_id, depth + 1) {
                        if inner != "center" && depth > 0 {
                            return Some(inner);
                        }
                        if len >= 2 {
                            return Some(match (*dir, i, i + 1 == len) {
                                (Dir::Row, 0, _) => "left",
                                (Dir::Row, _, true) => "right",
                                (Dir::Col, 0, _) => "top",
                                (Dir::Col, _, true) => "bottom",
                                _ => "center",
                            });
                        }
                        return Some(inner);
                    }
                }
                None
            }
        }
    }
    layout.root.as_ref().and_then(|r| find(r, panel_id, 0)).unwrap_or("center").to_owned()
}

/// Compact symbolic summary of the visible dock tree (no pixel coordinates), e.g. `row(explorer, col(editor, terminal))`.
pub fn layout_tree_summary(layout: &Layout) -> String {
    fn fmt(node: &Node) -> String {
        match node {
            Node::Panel { id, .. } => id.clone(),
            Node::Split { dir, children, .. } => {
                let tag = if *dir == Dir::Row { "row" } else { "col" };
                let parts: Vec<String> = children.iter().map(fmt).collect();
                format!("{tag}({})", parts.join(", "))
            }
        }
    }
    layout.visible_tree().as_ref().map_or_else(|| "empty".to_owned(), fmt)
}

/// The layout a window starts with, and the one "View: Reset layout" brings back: the explorer in
/// a column at the left, the editor above a row of the other panels, which are hidden. The
/// weights are px of a window of about 1280 x 720; only their proportions count.
pub fn default_layout() -> Layout {
    let bottom = Node::split(
        "bottom",
        Dir::Row,
        320.0,
        [
            Panel::Terminal,
            Panel::Problems,
            Panel::Tasks,
            Panel::Tests,
            Panel::Agents,
            Panel::Web,
            Panel::Group,
            Panel::Changes,
            Panel::References,
        ]
        .into_iter()
        .map(|p| Node::panel(p.id(), 1.0))
        .collect(),
    );
    let left = Node::split(
        "left",
        Dir::Col,
        260.0,
        vec![Node::panel(Panel::Explorer.id(), 1.0), Node::panel(Panel::AgentSessions.id(), 1.0)],
    );
    let middle = Node::split("middle", Dir::Col, 1000.0, vec![Node::panel(Panel::Editor.id(), 400.0), bottom]);
    Layout {
        root: Some(Node::split("root", Dir::Row, 1.0, vec![left, middle])),
        open: vec![Panel::Explorer.id().to_owned(), Panel::Editor.id().to_owned()],
    }
}

// ---- the layout file ----

/// The file the layout of this device is kept in: `layout.json` next to `machine.toml`. The
/// layout is state, not a setting: it changes at every drag, it is a tree of weights nobody
/// edits by hand, and `machine.toml` is read and rewritten by the person and the settings
/// reload. A host without a machine settings file (the browser, a phone) keeps nothing.
pub fn layout_path(host: &HostPaths) -> Option<PathBuf> {
    host.machine.as_deref().and_then(Path::parent).map(|d| d.join("layout.json"))
}

fn node_to_json(n: &Node) -> serde_json::Value {
    match n {
        Node::Panel { id, weight } => serde_json::json!({"type": "panel", "id": id, "weight": weight}),
        Node::Split { id, dir, weight, children } => serde_json::json!({
            "type": "split",
            "id": id,
            "dir": if *dir == Dir::Row { "row" } else { "col" },
            "weight": weight,
            "children": children.iter().map(node_to_json).collect::<Vec<_>>(),
        }),
    }
}

fn node_from_json(v: &serde_json::Value, depth: usize) -> Option<Node> {
    if depth > 16 {
        return None;
    }
    let id = v.get("id")?.as_str()?;
    let weight = v.get("weight")?.as_f64()? as f32;
    match v.get("type")?.as_str()? {
        "panel" => Some(Node::panel(id, weight)),
        "split" => {
            let dir = match v.get("dir")?.as_str()? {
                "row" => Dir::Row,
                "col" => Dir::Col,
                _ => return None,
            };
            let children: Option<Vec<Node>> =
                v.get("children")?.as_array()?.iter().map(|c| node_from_json(c, depth + 1)).collect();
            Some(Node::split(id, dir, weight, children?))
        }
        _ => None,
    }
}

/// The text of the layout file.
pub fn layout_to_json(layout: &Layout) -> String {
    let value = serde_json::json!({
        "version": 1,
        "root": layout.root.as_ref().map(node_to_json),
        "open": layout.open,
    });
    serde_json::to_string_pretty(&value).unwrap_or_default() + "\n"
}

/// The layout in `text`, fitted to the panels of this version of the program (see
/// [`Layout::reconciled`]). Text that is not a layout gives the defaults.
pub fn layout_from_json(text: &str) -> Layout {
    let defaults = default_layout();
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return defaults };
    if v.get("version").and_then(|x| x.as_u64()) != Some(1) {
        return defaults;
    }
    let root = v.get("root").and_then(|r| node_from_json(r, 0));
    let open: Vec<String> = v
        .get("open")
        .and_then(|o| o.as_array())
        .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    match root {
        Some(root) => Layout::reconciled_keeping(Layout { root: Some(root), open }, &defaults, |id| {
            editor_number(id).is_some_and(|n| n >= 2)
        }),
        None => defaults,
    }
}

impl App {
    /// The element of the dock, the work area the panels are in.
    pub fn dock_id() -> Id {
        Id::new("dock")
    }

    /// The layout of this device: the file when there is one, else the defaults.
    pub(crate) fn load_layout(host: &HostPaths) -> Layout {
        let Some(path) = layout_path(host) else { return default_layout() };
        match std::fs::read_to_string(&path) {
            Ok(text) => layout_from_json(&text),
            Err(_) => default_layout(),
        }
    }

    /// Writes the layout when it changed and nothing is being dragged. Called every frame; it
    /// writes at most about once in a second while the person works on the layout.
    pub(crate) fn save_layout_if_changed(&mut self, cx: &mut Cx) {
        let (revision, busy) = cx.read(&self.dock, |d| (d.revision, d.busy()));
        if busy || revision == self.layout_saved {
            return;
        }
        let now = cx.now();
        if now - self.layout_saved_at < 1.0 {
            cx.request_frame_at(self.layout_saved_at + 1.0);
            return;
        }
        self.layout_saved = revision;
        self.layout_saved_at = now;
        let Some(path) = layout_path(&self.host) else { return };
        let text = cx.read(&self.dock, |d| layout_to_json(&d.layout));
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // A failure to write loses the layout of the next start, nothing else.
        if let Err(e) = taco_fs::save(&path, text.as_bytes()) {
            self.say(format!("The layout could not be saved: {e}"));
        }
    }

    /// Whether the panel is shown. In the phone layout that is the one panel on the screen.
    pub fn panel_open(&self, cx: &Cx, p: Panel) -> bool {
        if self.phone.on {
            return self.phone.panel == p.id();
        }
        self.dock_open(cx, p)
    }

    /// Whether the layout of the dock has the panel shown, whatever the window shows now: what a
    /// session keeps, and what comes back when a narrow window grows again.
    pub(crate) fn dock_open(&self, cx: &Cx, p: Panel) -> bool {
        cx.read(&self.dock, |d| d.layout.is_open(p.id()))
    }

    /// Shows a panel (no focus change). In the phone layout it is the panel on the screen.
    pub(crate) fn show_panel(&mut self, cx: &mut Cx, p: Panel) {
        if self.phone.on {
            self.phone.panel = p.id().to_owned();
            cx.notify();
            return;
        }
        cx.update(&self.dock, |d, _| d.show(p.id()));
    }

    /// Hides a panel; if the focus was inside it, the open file gets it. The phone layout has one
    /// panel on the screen, so hiding it shows the editor (the explorer, when the editor was it).
    pub(crate) fn hide_panel(&mut self, cx: &mut Cx, p: Panel) {
        let inside = cx.focus_within(p.element());
        if self.phone.on {
            if self.phone.panel == p.id() {
                self.phone.panel = if p == Panel::Editor { Panel::Explorer } else { Panel::Editor }.id().to_owned();
                cx.notify();
            }
        } else {
            cx.update(&self.dock, |d, _| d.hide(p.id()));
        }
        if inside && let Some(element) = self.active_editor_element(cx) {
            cx.request_focus(element);
        }
    }

    /// Moves the focus into a panel: a screen reader user who opens a panel is in it.
    pub(crate) fn focus_panel(&mut self, cx: &mut Cx, p: Panel) {
        match p {
            Panel::Terminal => cx.request_focus(crate::app::ids::terminal()),
            Panel::Explorer => cx.request_focus(crate::app::ids::tree()),
            Panel::Editor => {
                if let Some(pane) = self.active_pane_id().map(str::to_owned) {
                    self.focus_pane(cx, &pane);
                }
            }
            Panel::Web => cx.request_focus(crate::app::ids::web_address_bar()),
            _ => cx.request_focus_in(p.element()),
        }
    }

    /// "View: Reset layout".
    pub(crate) fn reset_layout(&mut self, cx: &mut Cx) {
        cx.update(&self.dock, |d, _| d.reset(default_layout()));
        self.say("Layout reset");
    }

    /// Applies one of the named layout presets.
    pub(crate) fn apply_layout_preset(&mut self, cx: &mut Cx, preset: LayoutPreset) {
        cx.update(&self.dock, |d, _| d.reset(preset_layout(preset)));
        if preset == LayoutPreset::Coding {
            self.ensure_terminal(cx);
        }
        self.say(format!("Layout preset: {}", preset.label()));
    }

    /// Moves a panel to an edge of the work area or beside `target`, showing it.
    pub(crate) fn move_panel_dock(
        &mut self,
        cx: &mut Cx,
        panel_id: &str,
        side: taco_ui::dock::DockSide,
        target: Option<&str>,
    ) -> Result<(), String> {
        let has_panel = cx.read(&self.dock, |d| d.layout.panel_ids().iter().any(|p| p == panel_id));
        if !has_panel {
            return Err(format!("unknown panel `{panel_id}`"));
        }
        if let Some(target_id) = target {
            let has_target = cx.read(&self.dock, |d| d.layout.panel_ids().iter().any(|p| p == target_id));
            if !has_target {
                return Err(format!("unknown target panel `{target_id}`"));
            }
            if target_id == panel_id {
                return Err("target panel must be different from the moved panel".into());
            }
            cx.update(&self.dock, |d, _| {
                d.layout.move_panel(panel_id, target_id, side);
                d.revision += 1;
            });
        } else {
            cx.update(&self.dock, |d, _| d.dock(panel_id, side));
        }
        if let Some(p) = Panel::from_id(panel_id) {
            self.prepare_panel(cx, p);
        }
        self.say(format!("Moved panel {panel_id}"));
        Ok(())
    }

    /// Maximizes or restores a panel by id.
    pub(crate) fn toggle_maximize_panel(&mut self, cx: &mut Cx, panel_id: &str) -> Result<bool, String> {
        let exists = cx.read(&self.dock, |d| d.layout.panel_ids().iter().any(|p| p == panel_id));
        if !exists {
            return Err(format!("unknown panel `{panel_id}`"));
        }
        let was_open = cx.read(&self.dock, |d| d.layout.is_open(panel_id));
        cx.update(&self.dock, |d, _| {
            if !d.layout.is_open(panel_id) {
                d.show(panel_id);
            }
            d.toggle_maximize(panel_id);
        });
        if !was_open && let Some(p @ (Panel::Tasks | Panel::Tests)) = Panel::from_id(panel_id) {
            self.prepare_panel(cx, p);
        }
        Ok(cx.read(&self.dock, |d| d.maximized() == Some(panel_id)))
    }

    /// The dock state of a new window.
    pub(crate) fn new_dock(cx: &mut Cx, host: &HostPaths) -> taco_ui::Entity<DockState> {
        DockState::new(cx, Self::load_layout(host))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_hold_every_panel_once_and_show_the_explorer_and_the_editor() {
        let l = default_layout();
        let ids: Vec<&str> = Panel::ALL.iter().map(|p| p.id()).collect();
        assert!(l.is_valid_for(&ids));
        assert_eq!(l.open, ["explorer", "editor"]);
        for p in Panel::ALL {
            assert_eq!(Panel::from_id(p.id()), Some(p));
        }
    }

    #[test]
    fn a_layout_survives_the_file() {
        let mut l = default_layout();
        l.toggle("terminal");
        l.dock_panel("terminal", taco_ui::dock::DockSide::Left);
        let text = layout_to_json(&l);
        assert_eq!(layout_from_json(&text), l);
    }

    #[test]
    fn a_file_that_is_not_a_layout_gives_the_defaults() {
        let d = default_layout();
        assert_eq!(layout_from_json(""), d);
        assert_eq!(layout_from_json("not json"), d);
        assert_eq!(layout_from_json("{\"version\": 7}"), d);
        assert_eq!(layout_from_json("{\"version\": 1, \"root\": {\"type\": \"panel\"}}"), d);
    }

    #[test]
    fn a_file_from_a_version_with_other_panels_is_fitted_panel_by_panel() {
        // An older file without "references" and with a panel the program no longer has.
        let mut l = default_layout();
        l.dock_panel("explorer", taco_ui::dock::DockSide::Right);
        let text = layout_to_json(&l)
            .replace("\"id\": \"references\"", "\"id\": \"gone\"")
            .replace("\"open\": [", "\"open\": [\n    \"gone\",");
        let got = layout_from_json(&text);
        let ids: Vec<&str> = Panel::ALL.iter().map(|p| p.id()).collect();
        assert!(got.is_valid_for(&ids), "{:?}", got.panel_ids());
        // The person's move of the explorer to the right edge stays.
        let Some(Node::Split { children, .. }) = &got.root else { panic!() };
        assert_eq!(children.last().map(Node::id), Some("explorer"));
        assert!(!got.is_open("gone") && !got.is_open("references"));
    }
}
