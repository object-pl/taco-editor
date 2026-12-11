//! File and folder operations inside a workspace: New file, New folder, Rename, Delete (using the
//! system trash where available, with a clear permanent-delete warning otherwise), Explorer
//! context menus, the Explorer header `"…"` menu, and touch long-press on Explorer rows.

use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use taco_platform::Platform;
use taco_render::Rect;
use taco_ui::widgets::{
    ButtonKind, InputHooks, InputState, MenuItem, MenuState, TreeNode, button, dialog, input, menu,
};
use taco_ui::{Access, Cx, Element, Entity, Id, Role, Side, Touch, TouchPhase, div, text};

use crate::app::{App, BufferKind, Msg, ids, send};
use crate::fs::{local_path_in_folders, resolve_in_folders};
use crate::syntax::{FileSyntax, language_id};
use crate::view::modal_width;

/// How long a finger stays still on an Explorer row before opening its context menu, in seconds.
const LONG_PRESS_SECS: f64 = 0.5;
/// How far a finger may move and still count as a tap or long press, in logical pixels.
const HOLD_SLOP: f32 = 10.0;
const DIALOG_WIDTH: f32 = 440.0;

/// Quick starter templates offered by the New file dialog (`Empty` is the default).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileTemplate {
    #[default]
    Empty,
    Markdown,
    Json,
    Rust,
    Html,
    Css,
}

impl FileTemplate {
    pub const ALL: [FileTemplate; 6] = [
        FileTemplate::Empty,
        FileTemplate::Markdown,
        FileTemplate::Json,
        FileTemplate::Rust,
        FileTemplate::Html,
        FileTemplate::Css,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Empty => "Empty",
            Self::Markdown => "Markdown",
            Self::Json => "JSON",
            Self::Rust => "Rust",
            Self::Html => "HTML",
            Self::Css => "CSS",
        }
    }

    pub fn suggested_name(self) -> &'static str {
        match self {
            Self::Empty => "",
            Self::Markdown => "notes.md",
            Self::Json => "data.json",
            Self::Rust => "main.rs",
            Self::Html => "index.html",
            Self::Css => "style.css",
        }
    }

    pub fn content(self) -> &'static str {
        match self {
            Self::Empty => "",
            Self::Markdown => "# Title\n\n",
            Self::Json => "{\n  \n}\n",
            Self::Rust => "fn main() {\n    \n}\n",
            Self::Html => {
                "<!doctype html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"utf-8\">\n  <title></title>\n</head>\n<body>\n\n</body>\n</html>\n"
            }
            Self::Css => "/* Styles */\n",
        }
    }

    fn is_suggested_name(name: &str) -> bool {
        let trimmed = name.trim();
        trimmed.is_empty() || Self::ALL.iter().any(|t| !t.suggested_name().is_empty() && t.suggested_name() == trimmed)
    }
}

/// Messages for workspace file operations, Explorer context menus, and dialogs.
#[derive(Clone, Debug)]
pub enum FileMsg {
    OpenNewFile(Option<String>),
    OpenNewFolder(Option<String>),
    OpenRename(String),
    OpenDelete(String),
    SelectTemplate(FileTemplate),
    Submit,
    Cancel,
    ShowNodeMenu(String, Rect),
    ShowHeaderMenu(Rect),
    CloseMenu,
    ExplorerTap(f32, f32),
    OpenSystemApp(String),
}

/// What the open Explorer popup menu is anchored to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExplorerMenuTarget {
    Header,
    Node(String),
}

/// Modal dialog for workspace file/folder creation, rename, or delete confirmation.
pub enum FileDialog {
    NewFile {
        /// Target parent folder id inside the workspace (`""` for single-root top level).
        dir: String,
        input: Entity<InputState>,
        template: FileTemplate,
        error: Option<String>,
    },
    NewFolder {
        dir: String,
        input: Entity<InputState>,
        error: Option<String>,
    },
    Rename {
        target: String,
        is_dir: bool,
        input: Entity<InputState>,
        error: Option<String>,
    },
    Delete {
        target: String,
        name: String,
        is_dir: bool,
    },
}

struct PendingDelete {
    id: String,
    name: String,
    full_path: PathBuf,
    is_dir: bool,
    /// When initiated by `taco_delete_path`, `(node, agent, action_id)` to reply to when finished.
    agent_reply: Option<(String, String, String)>,
}

/// Tracks a touch gesture on the Explorer tree for tap, scroll drag, and long-press context menu.
#[derive(Default)]
pub(crate) struct ExplorerTouch {
    finger: Option<u64>,
    start: (f32, f32),
    last: (f32, f32),
    at: f64,
    moved: bool,
    fired: bool,
}

pub(crate) struct WorkspaceFilesState {
    pub(crate) dialog: Option<FileDialog>,
    pub(crate) menu: Option<(ExplorerMenuTarget, Rect)>,
    pub(crate) menu_state: Entity<MenuState>,
    pub(crate) can_trash: bool,
    pending_delete: Option<PendingDelete>,
    pending_open_system: Option<PathBuf>,
    pub(crate) touch: Entity<ExplorerTouch>,
}

impl WorkspaceFilesState {
    pub(crate) fn new(cx: &mut Cx) -> WorkspaceFilesState {
        WorkspaceFilesState {
            dialog: None,
            menu: None,
            menu_state: cx.new_entity(MenuState::default()),
            can_trash: false,
            pending_delete: None,
            pending_open_system: None,
            touch: cx.new_entity(ExplorerTouch::default()),
        }
    }
}

/// Validates a relative path entered in New file / New folder: rejects empty names, `..`,
/// root/prefix components, backslashes (normalized to `/`), and NUL bytes.
pub(crate) fn clean_relative_name(raw: &str) -> Result<String, &'static str> {
    let normalized = raw.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Err("Enter a name");
    }
    if normalized.contains('\0') {
        return Err("The name cannot contain NUL bytes");
    }
    if normalized.starts_with('/') {
        return Err("Enter a relative name inside the folder");
    }
    let mut parts: Vec<&str> = Vec::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or("The name contains invalid characters")?;
                if s.is_empty() {
                    continue;
                }
                parts.push(s);
            }
            Component::CurDir => {}
            _ => return Err("The name cannot leave the workspace folder"),
        }
    }
    if parts.is_empty() {
        return Err("Enter a name");
    }
    Ok(parts.join("/"))
}

/// Validates a single segment name for Rename (no path separators, not `.` or `..`).
pub(crate) fn clean_single_name(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a new name");
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains('\0') {
        return Err("The name cannot contain path separators");
    }
    if trimmed == "." || trimmed == ".." {
        return Err("Enter a valid file or folder name");
    }
    Ok(trimmed.to_owned())
}

fn join_workspace_id(dir: &str, rel: &str) -> String {
    if dir.is_empty() { rel.to_owned() } else { format!("{dir}/{rel}") }
}

fn parent_workspace_id(id: &str) -> &str {
    id.rsplit_once('/').map_or("", |(p, _)| p)
}

fn basename_of(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

fn collect_visible_nodes(
    nodes: &[TreeNode],
    expanded: &std::collections::HashSet<String>,
    out: &mut Vec<(String, bool)>,
) {
    for n in nodes {
        out.push((n.id.clone(), n.folder));
        if n.folder && expanded.contains(&n.id) {
            collect_visible_nodes(&n.children, expanded, out);
        }
    }
}

impl App {
    /// Whether a file dialog (New file, New folder, Rename, Delete) is open.
    pub fn file_dialog_open(&self) -> bool {
        self.files.dialog.is_some()
    }

    /// Per-frame platform work for file operations: updates `can_trash`, executes confirmed deletes
    /// (trash or permanent), and opens files with the system app.
    pub(crate) fn files_service(&mut self, cx: &mut Cx, platform: &mut dyn Platform) {
        self.files.can_trash = platform.has_trash();
        if let Some(pending) = self.files.pending_delete.take() {
            let used_trash = platform.has_trash();
            let result = if used_trash {
                platform.trash(&pending.full_path).map_err(|e| e.to_string())
            } else if pending.is_dir {
                std::fs::remove_dir_all(&pending.full_path).map_err(|e| e.to_string())
            } else {
                std::fs::remove_file(&pending.full_path).map_err(|e| e.to_string())
            };
            match &result {
                Ok(()) => {
                    self.mark_deleted_tabs(cx, &pending.id, pending.is_dir);
                    self.rescan(cx);
                    if used_trash {
                        self.say(format!("Moved {} to trash", pending.name));
                    } else {
                        self.say(format!("Deleted {}", pending.name));
                    }
                }
                Err(e) => self.say(format!("Cannot delete {}: {e}", pending.name)),
            }
            if let Some((node, agent, action_id)) = pending.agent_reply {
                self.finish_agent_delete(node, agent, action_id, &pending.id, used_trash, result);
            }
            cx.notify();
        }
        if let Some(path) = self.files.pending_open_system.take() {
            match platform.open_with_system_app(&path) {
                Ok(()) => self.say(format!("Opened {} with system app", basename_of(&path.display().to_string()))),
                Err(e) => self.say(format!("Cannot open with system app: {e}")),
            }
            cx.notify();
        }
    }

    /// Checks whether a touch hold on an Explorer tree row has crossed the long-press threshold.
    pub(crate) fn files_upkeep(&mut self, cx: &mut Cx) {
        let now = cx.now();
        let touch_entity = self.files.touch;
        let hold = cx.read(&touch_entity, |t| t.finger.filter(|_| !t.moved && !t.fired).map(|_| (t.start, t.at)));
        let Some(((rx, ry), started)) = hold else { return };
        if now - started < LONG_PRESS_SECS {
            cx.request_frame_at(started + LONG_PRESS_SECS);
            return;
        }
        cx.update(&touch_entity, |t, _| t.fired = true);
        let Some(wrap_rect) = cx.rect_of(ids::explorer_touch()) else { return };
        let (vx, vy) = (wrap_rect.x + rx, wrap_rect.y + ry);
        if let Some((node_id, _)) = self.hit_explorer_row(cx, vx, vy) {
            if let Some(live) = self.live() {
                let tree = live.tree;
                cx.update(&tree, |t, _| t.selected = Some(node_id.clone()));
            }
            self.open_explorer_menu(cx, ExplorerMenuTarget::Node(node_id), Rect::new(vx, vy, 1.0, 1.0));
        }
    }

    /// Returns a `'static` touch handler for the Explorer tree wrapper: handles tap, vertical drag
    /// scrolling, and records a hold so [`Self::files_upkeep`] can open the context menu on long-press.
    pub(crate) fn explorer_touch_handler(&self, content_height: f32) -> impl Fn(&mut Cx, &Touch) + 'static {
        let touch_entity = self.files.touch;
        let tree_entity = self.live().map(|l| l.tree);
        let q = self.queue;
        move |cx, t| match t.phase {
            TouchPhase::Start => {
                let now = cx.now();
                cx.update(&touch_entity, |st, _| {
                    if st.finger.is_none() {
                        st.finger = Some(t.id);
                        st.start = (t.x, t.y);
                        st.last = (t.x, t.y);
                        st.at = now;
                        st.moved = false;
                        st.fired = false;
                    }
                });
                cx.request_frame_at(now + LONG_PRESS_SECS);
            }
            TouchPhase::Move => {
                let delta_y = cx.update(&touch_entity, |st, _| {
                    if st.finger != Some(t.id) || st.fired {
                        return None;
                    }
                    if (t.x - st.start.0).hypot(t.y - st.start.1) > HOLD_SLOP {
                        st.moved = true;
                    }
                    let dy = st.last.1 - t.y;
                    st.last = (t.x, t.y);
                    st.moved.then_some(dy)
                });
                if let (Some(dy), Some(tree)) = (delta_y, tree_entity) {
                    cx.update(&tree, |s, _| s.scroll.scroll_by(dy, content_height));
                }
            }
            TouchPhase::End => {
                let tap = cx.update(&touch_entity, |st, _| {
                    if st.finger != Some(t.id) {
                        return None;
                    }
                    st.finger = None;
                    (!st.moved && !st.fired).then_some(st.start)
                });
                if let Some((rx, ry)) = tap {
                    send(cx, q, Msg::Files(FileMsg::ExplorerTap(rx, ry)));
                }
            }
            TouchPhase::Cancel => {
                cx.update(&touch_entity, |st, _| {
                    if st.finger == Some(t.id) {
                        st.finger = None;
                    }
                });
            }
        }
    }

    fn handle_explorer_tap(&mut self, cx: &mut Cx, rx: f32, ry: f32) {
        let Some(wrap_rect) = cx.rect_of(ids::explorer_touch()) else { return };
        let (vx, vy) = (wrap_rect.x + rx, wrap_rect.y + ry);
        let Some((node_id, is_folder)) = self.hit_explorer_row(cx, vx, vy) else { return };
        if let Some(live) = self.live() {
            let tree = live.tree;
            cx.update(&tree, |s, _| {
                s.selected = Some(node_id.clone());
                if is_folder && !s.expanded.remove(&node_id) {
                    s.expanded.insert(node_id.clone());
                }
            });
        }
        if !is_folder {
            self.open_file(cx, &node_id);
        }
    }

    fn hit_explorer_row(&self, cx: &Cx, vx: f32, vy: f32) -> Option<(String, bool)> {
        let live = self.live()?;
        let expanded = cx.read(&live.tree, |t| t.expanded.clone());
        let mut visible = Vec::new();
        collect_visible_nodes(&live.scan.nodes, &expanded, &mut visible);
        let tree_id = ids::tree();
        for (id, is_folder) in visible {
            if let Some(r) = cx.rect_of(tree_id.with(&id))
                && vx >= r.x
                && vx <= r.right()
                && vy >= r.y
                && vy <= r.bottom()
            {
                return Some((id, is_folder));
            }
        }
        None
    }

    // ---- command entry points ----

    /// Determines the default target directory for New file / New folder when invoked from a menu
    /// or the command palette (uses selected tree item, else active file's folder, else primary root).
    fn default_target_dir(&self, cx: &Cx) -> Option<String> {
        let slot = self.active_slot()?;
        let live = self.live()?;
        if let Some(selected) = cx.read(&live.tree, |t| t.selected.clone()) {
            if slot.ws.is_dir(Path::new(&selected)) {
                return Some(selected);
            }
            return Some(parent_workspace_id(&selected).to_owned());
        }
        if let Some(active) = live.pane_active_tab(cx, &live.active().id)
            && (live.buffer(&active).is_some_and(|b| b.kind == BufferKind::File) || live.media(&active).is_some())
        {
            return Some(parent_workspace_id(&active).to_owned());
        }
        if slot.is_multi_root() { slot.folders.first().map(|f| f.key.clone()) } else { Some(String::new()) }
    }

    /// Determines the default target node for Rename / Delete from menu or palette.
    fn default_action_target(&self, cx: &Cx) -> Option<String> {
        let slot = self.active_slot()?;
        let live = self.live()?;
        if let Some(selected) = cx.read(&live.tree, |t| t.selected.clone()) {
            let is_root = slot.is_multi_root() && slot.folders.iter().any(|f| f.key == selected);
            if !is_root {
                return Some(selected);
            }
        }
        if let Some(active) = live.pane_active_tab(cx, &live.active().id)
            && (live.buffer(&active).is_some_and(|b| b.kind == BufferKind::File) || live.media(&active).is_some())
        {
            return Some(active);
        }
        None
    }

    pub(crate) fn file_command(&mut self, cx: &mut Cx, id: &str) -> bool {
        match id {
            "file.new" => {
                let dir = self.default_target_dir(cx);
                match dir {
                    Some(dir) => self.open_new_file_dialog(cx, dir),
                    None => self.say("Open a folder before creating a file"),
                }
                true
            }
            "folder.new" => {
                let dir = self.default_target_dir(cx);
                match dir {
                    Some(dir) => self.open_new_folder_dialog(cx, dir),
                    None => self.say("Open a folder before creating a subfolder"),
                }
                true
            }
            "file.rename" => {
                match self.default_action_target(cx) {
                    Some(target) => self.open_rename_file_dialog(cx, target),
                    None => self.say("Select a file or folder in the Explorer to rename"),
                }
                true
            }
            "file.delete" => {
                match self.default_action_target(cx) {
                    Some(target) => self.open_delete_dialog(cx, target),
                    None => self.say("Select a file or folder in the Explorer to delete"),
                }
                true
            }
            _ => false,
        }
    }

    pub(crate) fn handle_file_msg(&mut self, cx: &mut Cx, msg: FileMsg) {
        match msg {
            FileMsg::OpenNewFile(dir) => {
                let dir = dir.or_else(|| self.default_target_dir(cx));
                match dir {
                    Some(dir) => self.open_new_file_dialog(cx, dir),
                    None => self.say("Open a folder before creating a file"),
                }
            }
            FileMsg::OpenNewFolder(dir) => {
                let dir = dir.or_else(|| self.default_target_dir(cx));
                match dir {
                    Some(dir) => self.open_new_folder_dialog(cx, dir),
                    None => self.say("Open a folder before creating a subfolder"),
                }
            }
            FileMsg::OpenRename(target) => self.open_rename_file_dialog(cx, target),
            FileMsg::OpenDelete(target) => self.open_delete_dialog(cx, target),
            FileMsg::SelectTemplate(template) => self.select_file_template(cx, template),
            FileMsg::Submit => self.submit_file_dialog(cx),
            FileMsg::Cancel => self.close_file_dialog(cx),
            FileMsg::ShowNodeMenu(id, anchor) => {
                self.open_explorer_menu(cx, ExplorerMenuTarget::Node(id), anchor);
            }
            FileMsg::ShowHeaderMenu(anchor) => {
                self.open_explorer_menu(cx, ExplorerMenuTarget::Header, anchor);
            }
            FileMsg::CloseMenu => self.close_explorer_menu(cx),
            FileMsg::ExplorerTap(rx, ry) => self.handle_explorer_tap(cx, rx, ry),
            FileMsg::OpenSystemApp(id) => {
                let Some(path) = self.active_slot().and_then(|s| s.local_path(&id)) else {
                    self.say("This file is not on this device");
                    return;
                };
                self.files.pending_open_system = Some(path);
                cx.notify();
            }
        }
    }

    // ---- context menus ----

    fn open_explorer_menu(&mut self, cx: &mut Cx, target: ExplorerMenuTarget, anchor: Rect) {
        self.close_bar_menu(cx);
        self.menu = None;
        self.tab_menu.menu = None;
        self.agents.close_picker();
        if self.files.menu.is_none() {
            self.restore_focus = cx.focused_id();
        }
        self.files.menu = Some((target, anchor));
        let now = cx.now();
        let state = self.files.menu_state;
        cx.update(&state, |m, _| *m = MenuState::opened(now));
        cx.request_focus(ids::explorer_menu());
    }

    pub(crate) fn close_explorer_menu(&mut self, cx: &mut Cx) {
        if self.files.menu.take().is_some()
            && let Some(id) = self.restore_focus.take()
        {
            cx.request_focus(id);
        }
    }

    pub(crate) fn explorer_menu_popup(&self, cx: &mut Cx) -> Option<Element> {
        let (target, anchor) = self.files.menu.clone()?;
        let q = self.queue;
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::Files(FileMsg::CloseMenu)));
        let (label, items) = match target {
            ExplorerMenuTarget::Header => {
                let mut items = vec![
                    MenuItem::new("New file...", Some("Ctrl+N"), move |cx| send(cx, q, Msg::Command("file.new"))),
                    MenuItem::new("New folder...", None, move |cx| send(cx, q, Msg::Command("folder.new"))),
                    MenuItem::new("Rename...", Some("F2"), move |cx| send(cx, q, Msg::Command("file.rename"))),
                    MenuItem::new("Delete...", None, move |cx| send(cx, q, Msg::Command("file.delete"))),
                ];
                if self.folders.offered() || self.active_slot().is_some() {
                    items.push(MenuItem::separator());
                }
                if self.folders.offered() {
                    items.push(MenuItem::new("Add folder to workspace...", None, move |cx| {
                        send(cx, q, Msg::Command("folder.add"))
                    }));
                }
                if self.active_slot().is_some() {
                    items.push(MenuItem::new("Remove folder from workspace", None, move |cx| {
                        send(cx, q, Msg::Command("folder.remove"))
                    }));
                }
                ("Explorer actions", items)
            }
            ExplorerMenuTarget::Node(node_id) => {
                let slot = self.active_slot()?;
                let root_index =
                    slot.is_multi_root().then(|| slot.folders.iter().position(|f| f.key == node_id)).flatten();
                let is_dir = root_index.is_some() || slot.ws.is_dir(Path::new(&node_id));
                let target_dir = if is_dir { node_id.clone() } else { parent_workspace_id(&node_id).to_owned() };
                let dir_file = target_dir.clone();
                let dir_folder = target_dir;
                let mut items = vec![
                    MenuItem::new("New file...", None, move |cx| {
                        send(cx, q, Msg::Files(FileMsg::OpenNewFile(Some(dir_file.clone()))))
                    }),
                    MenuItem::new("New folder...", None, move |cx| {
                        send(cx, q, Msg::Files(FileMsg::OpenNewFolder(Some(dir_folder.clone()))))
                    }),
                    MenuItem::separator(),
                ];
                if let Some(idx) = root_index {
                    items.push(MenuItem::new("Remove folder from workspace", None, move |cx| {
                        send(cx, q, Msg::RemoveWorkspaceFolder(idx))
                    }));
                } else {
                    let ren_id = node_id.clone();
                    let del_id = node_id;
                    items.push(MenuItem::new("Rename...", Some("F2"), move |cx| {
                        send(cx, q, Msg::Files(FileMsg::OpenRename(ren_id.clone())))
                    }));
                    items.push(MenuItem::new("Delete...", None, move |cx| {
                        send(cx, q, Msg::Files(FileMsg::OpenDelete(del_id.clone())))
                    }));
                }
                ("Explorer item", items)
            }
        };
        Some(menu(cx, ids::explorer_menu(), label, &self.files.menu_state, anchor, Side::Below, items, dismiss))
    }

    // ---- dialogs ----

    fn close_file_dialog(&mut self, cx: &mut Cx) {
        if let Some(dlg) = self.files.dialog.take() {
            match dlg {
                FileDialog::NewFile { input, .. }
                | FileDialog::NewFolder { input, .. }
                | FileDialog::Rename { input, .. } => cx.remove(input),
                FileDialog::Delete { .. } => {}
            }
        }
    }

    fn open_new_file_dialog(&mut self, cx: &mut Cx, dir: String) {
        self.close_file_dialog(cx);
        self.files.menu = None;
        self.tab_menu.menu = None;
        self.close_bar_menu(cx);
        self.menu = None;
        let input_entity = cx.new_entity(InputState::new(""));
        self.files.dialog =
            Some(FileDialog::NewFile { dir, input: input_entity, template: FileTemplate::Empty, error: None });
        cx.request_focus(ids::file_dialog_input());
    }

    fn open_new_folder_dialog(&mut self, cx: &mut Cx, dir: String) {
        self.close_file_dialog(cx);
        self.files.menu = None;
        self.tab_menu.menu = None;
        self.close_bar_menu(cx);
        self.menu = None;
        let input_entity = cx.new_entity(InputState::new(""));
        self.files.dialog = Some(FileDialog::NewFolder { dir, input: input_entity, error: None });
        cx.request_focus(ids::file_dialog_input());
    }

    fn open_rename_file_dialog(&mut self, cx: &mut Cx, target: String) {
        let Some(slot) = self.active_slot() else { return };
        if slot.is_multi_root() && slot.folders.iter().any(|f| f.key == target) {
            self.say("Workspace root folders cannot be renamed here");
            return;
        }
        let is_dir = slot.ws.is_dir(Path::new(&target));
        let current_name = basename_of(&target).to_owned();
        self.close_file_dialog(cx);
        self.files.menu = None;
        self.tab_menu.menu = None;
        self.close_bar_menu(cx);
        self.menu = None;
        let mut state = InputState::new(&current_name);
        state.select_all(cx.now());
        let input_entity = cx.new_entity(state);
        self.files.dialog = Some(FileDialog::Rename { target, is_dir, input: input_entity, error: None });
        cx.request_focus(ids::file_dialog_input());
    }

    fn open_delete_dialog(&mut self, cx: &mut Cx, target: String) {
        let Some(slot) = self.active_slot() else { return };
        if slot.is_multi_root() && slot.folders.iter().any(|f| f.key == target) {
            self.say("Use Remove folder from workspace to remove a root folder");
            return;
        }
        let is_dir = slot.ws.is_dir(Path::new(&target));
        let name = basename_of(&target).to_owned();
        self.close_file_dialog(cx);
        self.files.menu = None;
        self.tab_menu.menu = None;
        self.close_bar_menu(cx);
        self.menu = None;
        self.files.dialog = Some(FileDialog::Delete { target, name, is_dir });
        cx.request_focus(ids::file_dialog_cancel());
    }

    fn select_file_template(&mut self, cx: &mut Cx, template: FileTemplate) {
        let Some(FileDialog::NewFile { input, template: current, error, .. }) = &mut self.files.dialog else {
            return;
        };
        *current = template;
        *error = None;
        let current_text = cx.read(input, |i| i.text.clone());
        if FileTemplate::is_suggested_name(&current_text) {
            let suggested = template.suggested_name();
            let input_entity = *input;
            cx.update(&input_entity, |i, _| {
                *i = InputState::new(suggested);
            });
        }
        cx.request_focus(ids::file_dialog_input());
    }

    fn submit_file_dialog(&mut self, cx: &mut Cx) {
        enum Action {
            NewFile { dir: String, raw: String, template: FileTemplate },
            NewFolder { dir: String, raw: String },
            Rename { target: String, is_dir: bool, raw: String },
            Delete { target: String, name: String, is_dir: bool },
        }
        let action = match &self.files.dialog {
            Some(FileDialog::NewFile { dir, input, template, .. }) => {
                Action::NewFile { dir: dir.clone(), raw: cx.read(input, |i| i.text.clone()), template: *template }
            }
            Some(FileDialog::NewFolder { dir, input, .. }) => {
                Action::NewFolder { dir: dir.clone(), raw: cx.read(input, |i| i.text.clone()) }
            }
            Some(FileDialog::Rename { target, is_dir, input, .. }) => {
                Action::Rename { target: target.clone(), is_dir: *is_dir, raw: cx.read(input, |i| i.text.clone()) }
            }
            Some(FileDialog::Delete { target, name, is_dir }) => {
                Action::Delete { target: target.clone(), name: name.clone(), is_dir: *is_dir }
            }
            None => return,
        };
        match action {
            Action::NewFile { dir, raw, template } => {
                let rel = match clean_relative_name(&raw) {
                    Ok(r) => r,
                    Err(e) => return self.set_file_dialog_error(e.into()),
                };
                let new_id = join_workspace_id(&dir, &rel);
                let Some(slot) = self.slots.get(self.active) else {
                    return self.set_file_dialog_error("No workspace is open".into());
                };
                if slot.local_path(&new_id).is_some_and(|p| p.exists()) {
                    return self.set_file_dialog_error(format!("{rel} already exists"));
                }
                if let Err(e) = slot.ws.write(Path::new(&new_id), template.content().as_bytes()) {
                    return self.set_file_dialog_error(format!("Could not create file: {e}"));
                }
                self.close_file_dialog(cx);
                self.rescan(cx);
                self.reveal_in_tree(cx, &new_id);
                self.open_file(cx, &new_id);
                self.say(format!("Created {new_id}"));
            }
            Action::NewFolder { dir, raw } => {
                let rel = match clean_relative_name(&raw) {
                    Ok(r) => r,
                    Err(e) => return self.set_file_dialog_error(e.into()),
                };
                let new_id = join_workspace_id(&dir, &rel);
                let Some(full_path) = self.active_slot().and_then(|s| s.local_path(&new_id)) else {
                    return self.set_file_dialog_error("Creating folders needs a local workspace".into());
                };
                if full_path.exists() {
                    return self.set_file_dialog_error(format!("{rel} already exists"));
                }
                if let Err(e) = std::fs::create_dir_all(&full_path) {
                    return self.set_file_dialog_error(format!("Could not create folder: {e}"));
                }
                self.close_file_dialog(cx);
                self.rescan(cx);
                self.reveal_in_tree(cx, &new_id);
                self.say(format!("Created folder {new_id}"));
            }
            Action::Rename { target, is_dir, raw } => {
                let new_name = match clean_single_name(&raw) {
                    Ok(n) => n,
                    Err(e) => return self.set_file_dialog_error(e.into()),
                };
                let old_name = basename_of(&target);
                if new_name == old_name {
                    self.close_file_dialog(cx);
                    return;
                }
                let parent = parent_workspace_id(&target);
                let new_id = join_workspace_id(parent, &new_name);
                let Some(slot) = self.active_slot() else { return };
                let (Some(old_disk), Some(new_disk)) = (slot.local_path(&target), slot.local_path(&new_id)) else {
                    return self.set_file_dialog_error("Renaming needs a local workspace".into());
                };
                if new_disk.exists() {
                    return self.set_file_dialog_error(format!("{new_name} already exists"));
                }
                if let Err(e) = std::fs::rename(&old_disk, &new_disk) {
                    return self.set_file_dialog_error(format!("Could not rename: {e}"));
                }
                self.close_file_dialog(cx);
                self.update_tabs_after_rename(cx, &target, &new_id, is_dir);
                self.rescan(cx);
                self.reveal_in_tree(cx, &new_id);
                self.say(format!("Renamed {old_name} to {new_name}"));
            }
            Action::Delete { target, name, is_dir } => {
                let Some(full_path) = self.active_slot().and_then(|s| s.local_path(&target)) else {
                    self.close_file_dialog(cx);
                    self.say("Deleting needs a local workspace");
                    return;
                };
                self.close_file_dialog(cx);
                self.files.pending_delete =
                    Some(PendingDelete { id: target, name, full_path, is_dir, agent_reply: None });
                cx.notify();
            }
        }
    }

    fn set_file_dialog_error(&mut self, msg: String) {
        match &mut self.files.dialog {
            Some(FileDialog::NewFile { error, .. })
            | Some(FileDialog::NewFolder { error, .. })
            | Some(FileDialog::Rename { error, .. }) => *error = Some(msg),
            _ => {}
        }
    }

    /// Queues a delete requested by an approved `taco_delete_path` action through the exact same
    /// trash/remove service path as Explorer Delete.
    pub(crate) fn queue_agent_delete(
        &mut self,
        _cx: &mut Cx,
        target: &str,
        node: String,
        agent: String,
        action_id: String,
    ) -> Result<(), String> {
        let slot = self.active_slot().ok_or_else(|| "no workspace is open".to_owned())?;
        if slot.is_multi_root() && slot.folders.iter().any(|f| f.key == target) {
            return Err("cannot delete a workspace root folder".to_owned());
        }
        let full_path = slot.local_path(target).ok_or_else(|| "deleting requires a local workspace".to_owned())?;
        if !full_path.exists() {
            return Err(format!("`{target}` does not exist"));
        }
        let is_dir = full_path.is_dir();
        let name = basename_of(target).to_owned();
        self.files.pending_delete = Some(PendingDelete {
            id: target.to_owned(),
            name,
            full_path,
            is_dir,
            agent_reply: Some((node, agent, action_id)),
        });
        Ok(())
    }
    pub(crate) fn reveal_in_tree(&self, cx: &mut Cx, id: &str) {
        let Some(live) = self.live() else { return };
        let tree = live.tree;
        let row_h = cx.theme.row_height();
        let expanded = cx.update(&tree, |t, _| {
            let mut cur = parent_workspace_id(id);
            while !cur.is_empty() {
                t.expanded.insert(cur.to_owned());
                cur = parent_workspace_id(cur);
            }
            t.selected = Some(id.to_owned());
            t.expanded.clone()
        });
        let mut visible = Vec::new();
        collect_visible_nodes(&live.scan.nodes, &expanded, &mut visible);
        if let Some(row) = visible.iter().position(|(nid, _)| nid == id) {
            cx.update(&tree, |t, _| t.scroll.reveal(row, row_h));
        }
    }

    /// Updates open buffers, media tabs, panes, views, tree state and syntax language after a file
    /// or folder is renamed on disk.
    pub(crate) fn update_tabs_after_rename(&mut self, cx: &mut Cx, old_id: &str, new_id: &str, is_dir: bool) {
        let old_prefix = format!("{old_id}/");
        let new_prefix = format!("{new_id}/");
        let map_id = |id: &str| -> Option<String> {
            if id == old_id {
                Some(new_id.to_owned())
            } else if is_dir {
                id.strip_prefix(&old_prefix).map(|rest| format!("{new_prefix}{rest}"))
            } else {
                None
            }
        };
        let mut relang: Vec<(String, Option<&'static str>)> = Vec::new();
        let mut lsp_reopen: Vec<(String, String)> = Vec::new();
        if let Some(live) = self.live_mut() {
            for b in &mut live.buffers {
                if b.kind != BufferKind::File {
                    continue;
                }
                if let Some(updated) = map_id(&b.id) {
                    let prev_id = b.id.clone();
                    b.id = updated.clone();
                    b.label = basename_of(&updated).to_owned();
                    let first_line = cx.read(&b.editor, |e| e.doc.rope().line(0).to_string());
                    let next_lang = language_id(&updated, &first_line);
                    if next_lang != b.language {
                        b.language = next_lang;
                        b.syntax = next_lang.and_then(FileSyntax::new);
                        relang.push((updated.clone(), next_lang));
                    }
                    lsp_reopen.push((prev_id, updated));
                }
            }
            for m in &mut live.media {
                if let Some(updated) = map_id(&m.id) {
                    m.id = updated.clone();
                    m.label = basename_of(&updated).to_owned();
                }
            }
            for pane in &mut live.panes {
                for f in &mut pane.files {
                    if let Some(updated) = map_id(f) {
                        *f = updated;
                    }
                }
                pane.pinned = pane.pinned.iter().map(|id| map_id(id).unwrap_or_else(|| id.clone())).collect();
                for (b, _) in &mut pane.views {
                    if let Some(updated) = map_id(b) {
                        *b = updated;
                    }
                }
                let tabs = pane.tabs;
                cx.update(&tabs, |t, _| {
                    if let Some(updated) = map_id(&t.active) {
                        t.active = updated;
                    }
                });
            }
            let tree = live.tree;
            cx.update(&tree, |t, _| {
                t.expanded = t.expanded.iter().map(|id| map_id(id).unwrap_or_else(|| id.clone())).collect();
                if let Some(sel) = t.selected.as_deref().and_then(map_id) {
                    t.selected = Some(sel);
                }
            });
            for hit in &mut live.results.hits {
                if let Some(updated) = map_id(&hit.path) {
                    hit.path = updated;
                }
            }
        }
        // Apply updated language editing rules / clear stale syntax spans on renamed buffers.
        for (buf_id, lang) in relang {
            if let Some(editor) = self.live().and_then(|l| l.buffer(&buf_id)).map(|b| b.editor) {
                cx.update(&editor, |e, _| {
                    e.set_styler(None);
                    if let Some(l) = lang {
                        e.doc.set_language_editing(rustaco_syntax::language_editing(l));
                    }
                });
            }
        }
        for (prev, next) in lsp_reopen {
            self.lsp_did_close(&prev);
            self.lsp_did_open(cx, &next);
        }
        self.autosave.reset();
    }

    /// Marks any open tab whose file was deleted (directly or inside a deleted folder) as gone.
    pub(crate) fn mark_deleted_tabs(&mut self, cx: &mut Cx, deleted_id: &str, is_dir: bool) {
        let prefix = format!("{deleted_id}/");
        let matches = |id: &str| id == deleted_id || (is_dir && id.starts_with(&prefix));
        if let Some(live) = self.live_mut() {
            for b in &mut live.buffers {
                if b.kind == BufferKind::File && matches(&b.id) {
                    b.deleted = true;
                }
            }
            for m in &mut live.media {
                if matches(&m.id) {
                    m.deleted = true;
                }
            }
        }
        cx.notify();
    }

    /// Builds the modal dialog for New file, New folder, Rename, or Delete confirmation.
    pub(crate) fn file_dialog_popup(&self, cx: &mut Cx) -> Option<Element> {
        let dlg = self.files.dialog.as_ref()?;
        let t = cx.theme.clone();
        let q = self.queue;
        let width = modal_width(cx, DIALOG_WIDTH);
        let muted = |s: String| text(s, t.ui_text(), t.text_muted).wrapped();
        let mut body = div().col().gap(10.0).p(16.0);
        let mut buttons: Vec<Element> = Vec::new();
        let title: &'static str;

        let submit = move |cx: &mut Cx| send(cx, q, Msg::Files(FileMsg::Submit));
        let cancel = move |cx: &mut Cx| send(cx, q, Msg::Files(FileMsg::Cancel));

        match dlg {
            FileDialog::NewFile { dir, input: input_entity, template, error } => {
                title = "New file";
                let where_text =
                    if dir.is_empty() { "Create in workspace root".to_owned() } else { format!("Create in {dir}/") };
                body = body.child(text(where_text, t.small_mono(), t.text_muted).wrapped());
                let hooks = InputHooks {
                    on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::Files(FileMsg::Submit)))),
                    on_escape: Some(Rc::new(move |cx| send(cx, q, Msg::Files(FileMsg::Cancel)))),
                    ..InputHooks::default()
                };
                body = body.child(input(
                    cx,
                    ids::file_dialog_input(),
                    "File name",
                    "e.g. notes.md, data.json, style.css, main.rs",
                    input_entity,
                    hooks,
                ));
                // Two compact rows of 3 template buttons so narrow phone screens never overflow.
                body = body.child(text("Template", t.small_mono(), t.text_muted));
                for chunk in FileTemplate::ALL.chunks(3) {
                    let mut row = div().row().items_center().gap(6.0);
                    for &tpl in chunk {
                        let selected = *template == tpl;
                        let kind = if selected { ButtonKind::Secondary } else { ButtonKind::Ghost };
                        let mut btn =
                            button(cx, Id::new("file-template").with(tpl.label()), tpl.label(), kind, move |cx| {
                                send(cx, q, Msg::Files(FileMsg::SelectTemplate(tpl)))
                            })
                            .access(Access::new(Role::Button).label(tpl.label()).toggled(selected));
                        if selected {
                            btn = btn.bg(t.selection);
                        }
                        row = row.child(btn);
                    }
                    body = body.child(row);
                }
                if let Some(err) = error {
                    body = body.child(text(err, t.ui_text(), t.note).wrapped());
                }
                buttons.push(button(cx, ids::file_dialog_confirm(), "Create", ButtonKind::Primary, submit));
                buttons.push(button(cx, ids::file_dialog_cancel(), "Cancel", ButtonKind::Ghost, cancel));
            }
            FileDialog::NewFolder { dir, input: input_entity, error } => {
                title = "New folder";
                let where_text = if dir.is_empty() {
                    "Create folder in workspace root".to_owned()
                } else {
                    format!("Create folder in {dir}/")
                };
                body = body.child(text(where_text, t.small_mono(), t.text_muted).wrapped());
                let hooks = InputHooks {
                    on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::Files(FileMsg::Submit)))),
                    on_escape: Some(Rc::new(move |cx| send(cx, q, Msg::Files(FileMsg::Cancel)))),
                    ..InputHooks::default()
                };
                body = body.child(input(
                    cx,
                    ids::file_dialog_input(),
                    "Folder name",
                    "e.g. docs or src/models",
                    input_entity,
                    hooks,
                ));
                if let Some(err) = error {
                    body = body.child(text(err, t.ui_text(), t.note).wrapped());
                }
                buttons.push(button(cx, ids::file_dialog_confirm(), "Create", ButtonKind::Primary, submit));
                buttons.push(button(cx, ids::file_dialog_cancel(), "Cancel", ButtonKind::Ghost, cancel));
            }
            FileDialog::Rename { target, is_dir, input: input_entity, error } => {
                title = if *is_dir { "Rename folder" } else { "Rename file" };
                body = body.child(text(target.clone(), t.small_mono(), t.text_muted).wrapped());
                let hooks = InputHooks {
                    on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::Files(FileMsg::Submit)))),
                    on_escape: Some(Rc::new(move |cx| send(cx, q, Msg::Files(FileMsg::Cancel)))),
                    ..InputHooks::default()
                };
                body = body.child(input(cx, ids::file_dialog_input(), "New name", "New name", input_entity, hooks));
                if let Some(err) = error {
                    body = body.child(text(err, t.ui_text(), t.note).wrapped());
                }
                buttons.push(button(cx, ids::file_dialog_confirm(), "Rename", ButtonKind::Primary, submit));
                buttons.push(button(cx, ids::file_dialog_cancel(), "Cancel", ButtonKind::Ghost, cancel));
            }
            FileDialog::Delete { target, name, is_dir } => {
                title = if *is_dir { "Delete folder" } else { "Delete file" };
                body = body.child(text(target.clone(), t.small_mono(), t.text_muted).wrapped());
                if self.files.can_trash {
                    let prompt = if *is_dir {
                        format!("Move folder \"{name}\" and its contents to the trash?")
                    } else {
                        format!("Move \"{name}\" to the trash?")
                    };
                    body = body.child(muted(prompt));
                    buttons.push(button(cx, ids::file_dialog_confirm(), "Move to trash", ButtonKind::Primary, submit));
                } else {
                    let prompt = if *is_dir {
                        format!(
                            "Permanently delete folder \"{name}\" and all of its contents? This cannot be undone — this platform has no trash."
                        )
                    } else {
                        format!("Permanently delete \"{name}\"? This cannot be undone — this platform has no trash.")
                    };
                    body = body.child(text(prompt, t.ui_text(), t.note).wrapped());
                    buttons.push(button(
                        cx,
                        ids::file_dialog_confirm(),
                        "Delete permanently",
                        ButtonKind::Primary,
                        submit,
                    ));
                }
                buttons.push(button(cx, ids::file_dialog_cancel(), "Cancel", ButtonKind::Ghost, cancel));
            }
        }

        let content =
            div().col().w(width).child(body).child(div().h(1.0).bg(t.line).no_shrink()).child(
                div().row().items_center().justify_end().gap(8.0).px(16.0).py(10.0).bg(t.raised).children(buttons),
            );
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::Files(FileMsg::Cancel)));
        Some(dialog(cx, ids::file_dialog(), title, dismiss, content))
    }

    /// Visible tree height in logical pixels, used by touch-drag scrolling.
    pub(crate) fn explorer_content_height(&self, cx: &Cx, row_h: f32) -> f32 {
        let Some(live) = self.live() else { return 0.0 };
        let expanded = cx.read(&live.tree, |t| t.expanded.clone());
        let mut visible = Vec::new();
        collect_visible_nodes(&live.scan.nodes, &expanded, &mut visible);
        visible.len() as f32 * row_h
    }

    /// Resolves `id` to `(folder_index, relative_path)` for internal helpers.
    #[allow(dead_code)]
    pub(crate) fn resolve_workspace_id(&self, id: &str) -> Option<(usize, String)> {
        let slot = self.active_slot()?;
        resolve_in_folders(&slot.folders, id)
    }

    /// Resolves `id` to a local disk path.
    #[allow(dead_code)]
    pub(crate) fn resolve_local_disk_path(&self, id: &str) -> Option<PathBuf> {
        let slot = self.active_slot()?;
        local_path_in_folders(&slot.folders, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_relative_name_accepts_nested_names_and_refuses_escapes() {
        assert_eq!(clean_relative_name("notes.md"), Ok("notes.md".into()));
        assert_eq!(clean_relative_name("src/models/user.rs"), Ok("src/models/user.rs".into()));
        assert_eq!(clean_relative_name("sub\\style.css"), Ok("sub/style.css".into()));
        assert!(clean_relative_name("").is_err());
        assert!(clean_relative_name("   ").is_err());
        assert!(clean_relative_name("../outside.txt").is_err());
        assert!(clean_relative_name("/etc/passwd").is_err());
        assert!(clean_relative_name("a\0b").is_err());
    }

    #[test]
    fn clean_single_name_rejects_separators_and_dots() {
        assert_eq!(clean_single_name("renamed.json"), Ok("renamed.json".into()));
        assert!(clean_single_name("sub/name.rs").is_err());
        assert!(clean_single_name("..").is_err());
        assert!(clean_single_name(".").is_err());
        assert!(clean_single_name("").is_err());
    }
}
