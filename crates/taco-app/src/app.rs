//! The mediator: the application's state and what happens when something is asked of it.
//!
//! Widgets and keys never change the application directly. They put a [`Msg`] on the queue (an
//! entity, so a view function can hand its handle to any closure), and [`App::view`] applies the
//! queued messages at the start of the next frame. That keeps every change in one place, with
//! `&mut App` and the context in hand, and makes the whole application testable with synthetic
//! events.
//!
//! Workspaces: each is a [`Slot`]. Only the active one has a [`Live`], which owns what costs
//! memory (the file tree, open buffers, parse state, the terminal, search results and the widget
//! entities for them). Switching drops the old `Live` and keeps the slot's status stream, which
//! is all an inactive workspace holds (spec 5, memory budget).

use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use taco_node::Workspace;
use taco_render::Rect;
use taco_ui::widgets::{DockState, InputState, ListState, MenuBar, MenuState, TreeState};
use taco_ui::{Cx, Entity, Id, RustacoEditor, Theme, ThemeExt};
use toml::Value;

use crate::commands::{self, Command};
use crate::editors::Pane;
use crate::features::{EditorExt, ExtMsg};
use crate::fs::{
    LocalWorkspace, Scan, WorkspaceFolder, assign_unique_keys, local_path_in_folders, resolve_in_folders, scan_folders,
    workspace_for_folders, workspace_title,
};
use crate::identity::Identity;
use crate::lsp::LspHandle;
use crate::panels::Panel;
use crate::search::{SearchOptions, SearchResults, find_in_files, rank};
use crate::session_app::{Dialog, SessionAction, SessionSlot};
use crate::settings::{Layer, Settings, SettingsLayers};
use crate::status::StatusStream;
use crate::syntax::{FileSyntax, language_id, style_table};
use crate::terminal::TerminalSession;

/// Where a project's own settings live inside its workspace.
pub const PROJECT_SETTINGS: &str = ".taco/settings.toml";

/// Entries the file tree walk visits before it stops.
pub(crate) const SCAN_LIMIT: usize = 20_000;

pub mod ids {
    use taco_ui::Id;

    pub fn editor(path: &str) -> Id {
        Id::new("editor").with(path)
    }
    /// The text area of file `path` in the editor panel `pane`. The first editor keeps the id it
    /// always had; another has its own, since two panels can show the same file.
    pub fn editor_in(pane: &str, path: &str) -> Id {
        if pane == "editor" { editor(path) } else { editor(path).with(pane) }
    }
    /// The media (image or binary placeholder) view for `path` in editor panel `pane`.
    pub fn media_in(pane: &str, path: &str) -> Id {
        Id::new("media").with(pane).with(path)
    }
    pub fn tabs() -> Id {
        Id::new("editor-tabs")
    }
    /// The tab strip of the editor panel `pane`.
    pub fn tabs_in(pane: &str) -> Id {
        if pane == "editor" { tabs() } else { tabs().with(pane) }
    }
    pub fn tree() -> Id {
        Id::new("explorer-tree")
    }
    pub fn search_input() -> Id {
        Id::new("search-input")
    }
    pub fn search_list() -> Id {
        Id::new("search-results")
    }
    pub fn palette_input() -> Id {
        Id::new("palette-input")
    }
    pub fn palette_list() -> Id {
        Id::new("palette-list")
    }
    pub fn palette() -> Id {
        Id::new("palette")
    }
    pub fn terminal() -> Id {
        Id::new("terminal")
    }
    pub fn problems() -> Id {
        Id::new("problems")
    }
    pub fn menu() -> Id {
        Id::new("app-menu")
    }
    /// The menu bar of the desktop layout (`widgets::menu_bar` of the kit).
    pub fn menu_bar() -> Id {
        Id::new("menu-bar")
    }
    /// The open menu of the menu bar, whichever it is.
    pub fn bar_menu() -> Id {
        taco_ui::widgets::menu_bar::menu_id(menu_bar())
    }
    /// The title `name` (File, View, Go, Settings) in the menu bar.
    pub fn menu_button(name: &str) -> Id {
        match crate::view::MENUS.iter().position(|k| k.name() == name) {
            Some(i) => taco_ui::widgets::menu_bar::title_id(menu_bar(), i),
            None => Id::new("menu-button").with(name),
        }
    }
    /// The burger button of the phone layout.
    pub fn phone_menu_button() -> Id {
        Id::new("phone-menu-button")
    }
    /// The button of the phone layout that names the panel and opens the list of panels.
    pub fn phone_panel_button() -> Id {
        Id::new("phone-panel-button")
    }
    /// The strip along the left (`false`) or right (`true`) edge of the panel in the phone layout,
    /// where a swipe starts.
    pub fn phone_swipe_edge(right: bool) -> Id {
        Id::new(if right { "phone-swipe-right" } else { "phone-swipe-left" })
    }
    /// Inner body rectangle of `Panel::Web` synced to the platform webview.
    pub fn web_body() -> Id {
        Id::new("web-panel-body")
    }
    /// Editable address bar in `Panel::Web`'s Taco chrome header.
    pub fn web_address_bar() -> Id {
        Id::new("web-address-bar")
    }
    /// The "..." actions button in the Explorer header (touch/phone & desktop access to file/folder actions).
    pub fn explorer_actions() -> Id {
        Id::new("explorer-actions")
    }
    /// Context menu popup for Explorer rows and header actions.
    pub fn explorer_menu() -> Id {
        Id::new("explorer-menu")
    }
    /// Touch wrapper around the Explorer tree for tap, scroll, and long-press.
    pub fn explorer_touch() -> Id {
        Id::new("explorer-touch")
    }
    /// Modal dialog for New file, New folder, Rename, and Delete confirmation.
    pub fn file_dialog() -> Id {
        Id::new("file-dialog")
    }
    pub fn file_dialog_input() -> Id {
        Id::new("file-dialog-input")
    }
    pub fn file_dialog_confirm() -> Id {
        Id::new("file-dialog-confirm")
    }
    pub fn file_dialog_cancel() -> Id {
        Id::new("file-dialog-cancel")
    }
    /// Context menu popup for editor tabs.
    pub fn tab_menu() -> Id {
        Id::new("tab-menu")
    }
    /// Confirmation dialog when bulk-closing tabs with unsaved changes.
    pub fn close_dialog() -> Id {
        Id::new("close-confirm-dialog")
    }
    pub fn close_dialog_save() -> Id {
        Id::new("close-confirm-save")
    }
    pub fn close_dialog_discard() -> Id {
        Id::new("close-confirm-discard")
    }
    pub fn close_dialog_cancel() -> Id {
        Id::new("close-confirm-cancel")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteMode {
    Commands,
    Files,
    Workspaces,
    /// The eight themes: "Theme: Choose theme".
    Themes,
    /// The folders opened last (File: Open recent).
    Recent,
    /// The devices of the group that take a shell (Terminal: New terminal on...).
    Machines,
    /// The folders of the device, for File: Open folder / Add folder where the platform has no dialog.
    Browse,
    /// Choosing which root folder of a multi-folder workspace to remove.
    RemoveFolder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuKind {
    File,
    View,
    Go,
    Settings,
    /// The burger button of the phone layout: a list of the four menus above.
    Menu,
    /// The panel button of the phone layout: a list of the panels.
    Panels,
}

impl MenuKind {
    pub fn name(self) -> &'static str {
        match self {
            MenuKind::File => "File",
            MenuKind::View => "View",
            MenuKind::Go => "Go",
            MenuKind::Settings => "Settings",
            MenuKind::Menu => "Menu",
            MenuKind::Panels => "Panels",
        }
    }
}

/// What a widget or a key asks of the application.
#[derive(Clone, Debug)]
pub enum Msg {
    Open(String),
    /// Close this tab of the active editor.
    Close(String),
    /// Close this tab of this editor panel (its close button).
    CloseIn(String, String),
    Command(&'static str),
    /// Choose the theme with this id (the machine setting `theme`).
    SetTheme(&'static str),
    PaletteOpen(PaletteMode),
    PaletteClose,
    /// Run the palette's selected item (the one at this index when given).
    PaletteRun(Option<usize>),
    /// Enter in the find-in-files field of the explorer.
    Search,
    /// The text of the find-in-files field changed: an empty field brings the tree back.
    SearchChanged,
    /// Escape in the explorer: ends the search, and leaves the explorer when none is active.
    SearchEscape,
    SearchToggleCase,
    SearchClear,
    ExplorerCollapseAll,
    ExplorerRefresh,
    /// Run a command with `pane` active first.
    PaneCommand(String, &'static str),
    OpenHit(usize),
    OpenProblem(usize),
    /// Toggle showing errors (`true`) or warnings (`false`) in the Problems panel.
    ToggleProblemFilter(bool),
    SwitchWorkspace(usize),
    /// Open this folder as a workspace, or switch to it when it is open already.
    OpenFolder(PathBuf),
    /// Add this folder as another root of the active workspace (or open it if no workspace is open).
    AddFolder(PathBuf),
    /// Remove root folder `index` from the active workspace (never deletes on disk).
    RemoveWorkspaceFolder(usize),
    /// Show this folder in the folder browser.
    BrowseTo(PathBuf),
    ShowMenu(MenuKind, Rect),
    CloseMenu,
    /// Escape in a panel: the focus goes back to the open file.
    FocusEditor,
    /// Show or hide a panel (a button of the rail, an item of the View menu).
    TogglePanel(Panel),
    /// Ensure a panel is shown and move focus into it (a status pill in the top bar).
    ShowPanel(Panel),
    /// Phone layout: show the panel with this id (the panel list).
    PhonePanel(String),
    /// Phone layout: the next (1) or previous (-1) panel (a swipe).
    PhoneStep(isize),
    /// Mark focus to return to when a popup closes.
    RestoreFocus,
    /// Completion, hover, definitions and the like (see `features`).
    Ext(ExtMsg),
    /// A button of a session or pairing dialog.
    Session(SessionAction),
    /// Tasks and the test explorer (see `tasks`).
    Tasks(crate::tasks::TaskMsg),
    /// A button of the agents panel or of the review of an agent's branch.
    Agents(crate::agents_panel::AgentsMsg),
    /// Agent presentation controls (follow toggle, dismiss marks, close diff, reveal off-screen).
    Present(crate::present::PresentMsg),
    /// Agent UI-control approval card buttons (Allow once / Allow for this session / Reject).
    UiControl(crate::ui_control::UiControlMsg),
    /// Embedded Web panel and agent URL proposal card actions.
    Web(crate::web_panel::WebMsg),
    /// Open a shell on this node of the group (an item of the palette of devices).
    RemoteTerminal(String),
    /// A button of the update notice or of an update dialog.
    Update(crate::updates::UpdateMsg),
    /// Workspace file operations, Explorer menus and dialogs (see `workspace_files`).
    Files(crate::workspace_files::FileMsg),
    /// Editor tab context menu, pinning, and bulk close actions (see `tab_menu`).
    Tabs(crate::tab_menu::TabMsg),
}

/// The message queue, an entity so closures can carry its handle.
#[derive(Default)]
pub struct Queue(pub(crate) Vec<Msg>);

pub fn send(cx: &mut Cx, queue: Entity<Queue>, msg: Msg) {
    cx.update(&queue, |q, _| q.0.push(msg));
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BufferKind {
    /// A file of the workspace; the buffer's id is its path.
    File,
    /// A settings file of this device or group, outside the workspace.
    Host(Layer),
    /// A read-only copy of a file as it is on this device, next to the session's version of it.
    Compare,
    /// A read-only copy of a file of an agent session's worktree, sent by `taco_open_file`; the
    /// id comes from [`crate::present::session_tab_id`].
    AgentSession,
}

pub struct Buffer {
    pub id: String,
    pub label: String,
    pub kind: BufferKind,
    pub editor: Entity<RustacoEditor>,
    /// The document version that is on disk.
    pub saved: u64,
    /// The file changed on disk while the buffer had unsaved changes. The buffer keeps its text;
    /// saving asks twice, and "File: Reload from disk" takes the disk's version.
    pub conflict: bool,
    /// The file was deleted on disk (via Taco or externally); the tab stays open showing it is gone.
    pub deleted: bool,
    /// Name of the agent that edited this buffer via `taco_edit_file` (when still unsaved).
    /// Auto save leaves agent-modified buffers untouched until the user saves or `taco_save_file` runs.
    pub changed_by_agent: Option<String>,
    /// A hash of the text the disk held when the app last read or wrote it. The file watcher's
    /// echo of our own write carries this text, and is not an outside change.
    pub(crate) disk: u64,
    /// Last document version compared against `disk` in `sync_clean_buffers` (avoids re-hashing
    /// unchanged frames while still clearing dirty immediately when undo/editing restores saved text).
    pub(crate) checked_version: u64,
    pub(crate) syntax: Option<FileSyntax>,
    pub language: Option<&'static str>,
}

impl Buffer {
    /// True when the buffer differs from its saved text on disk (accounting for undo/edits that
    /// restore the exact saved content even though `doc.model().version()` is monotonic).
    pub(crate) fn is_dirty(&self, cx: &Cx) -> bool {
        cx.read(&self.editor, |e| {
            let version = e.doc.model().version();
            if version == self.saved {
                return false;
            }
            if self.saved == u64::MAX || self.conflict || self.deleted {
                return true;
            }
            if version == self.checked_version {
                return true;
            }
            crate::autosave::text_hash(&e.doc.text()) != self.disk
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub error: bool,
    pub message: String,
}

/// Everything an active workspace costs in memory.
pub struct Live {
    pub scan: Scan,
    pub buffers: Vec<Buffer>,
    /// Open non-text tabs (images and binary placeholders).
    pub media: Vec<crate::media::MediaTab>,
    pub tree: Entity<TreeState>,
    /// The editor panels with their tabs, the first one first (see `editors`).
    pub panes: Vec<Pane>,
    /// The id of the pane the keys act on.
    pub active_pane: String,
    /// A pane that was asked to take the focus, and how many frames to wait for it.
    pub(crate) pending_focus: Option<(String, u8)>,
    pub search_input: Entity<InputState>,
    pub search_list: Entity<ListState>,
    pub search_case_sensitive: bool,
    pub problems_list: Entity<ListState>,
    pub problems_errors: bool,
    pub problems_warnings: bool,
    pub results: SearchResults,
    pub problems: Vec<Problem>,
    pub terminal: Option<Rc<RefCell<TerminalSession>>>,
    pub lsp: Option<LspHandle>,
    /// State of completion, hover, references and diagnostics marks.
    pub(crate) ext: Entity<EditorExt>,
}

impl Live {
    fn open(cx: &mut Cx, scan: Scan) -> Live {
        Live {
            scan,
            buffers: Vec::new(),
            media: Vec::new(),
            tree: cx.new_entity(TreeState::default()),
            panes: vec![Pane::new(cx, "editor")],
            active_pane: "editor".to_owned(),
            pending_focus: None,
            search_input: cx.new_entity(InputState::new("")),
            search_list: cx.new_entity(ListState::default()),
            search_case_sensitive: false,
            problems_list: cx.new_entity(ListState::default()),
            problems_errors: true,
            problems_warnings: true,
            results: SearchResults::default(),
            problems: Vec::new(),
            terminal: None,
            lsp: None,
            ext: cx.new_entity(EditorExt::default()),
        }
    }

    /// Gives the entities back to the context; the rest drops with `self`.
    fn release(self, cx: &mut Cx) {
        for b in &self.buffers {
            cx.remove(b.editor);
        }
        cx.remove(self.tree);
        for pane in &self.panes {
            for (_, view) in &pane.views {
                cx.remove(*view);
            }
            cx.remove(pane.tabs);
            cx.remove(pane.hover);
        }
        cx.remove(self.search_input);
        cx.remove(self.search_list);
        cx.remove(self.problems_list);
        crate::features::release(cx, self.ext);
    }

    pub fn buffer(&self, id: &str) -> Option<&Buffer> {
        self.buffers.iter().find(|b| b.id == id)
    }

    pub fn media(&self, id: &str) -> Option<&crate::media::MediaTab> {
        self.media.iter().find(|m| m.id == id)
    }

    pub fn media_mut(&mut self, id: &str) -> Option<&mut crate::media::MediaTab> {
        self.media.iter_mut().find(|m| m.id == id)
    }
}

/// A workspace the application knows about.
pub struct Slot {
    pub name: String,
    pub ws: Rc<dyn Workspace>,
    /// The primary folder on this device, when the workspace is local (kept in sync with `folders[0]`).
    pub root: Option<PathBuf>,
    /// The root folders of this workspace (1 for single-folder, 2+ for multi-folder).
    pub folders: Vec<WorkspaceFolder>,
    pub status: StatusStream,
    pub live: Option<Live>,
    /// The session of this workspace, once the settings name a remote and the device is in a group.
    pub session: Option<SessionSlot>,
}

impl Slot {
    /// Whether this workspace has more than one root folder.
    pub fn is_multi_root(&self) -> bool {
        self.folders.len() > 1
    }

    /// What the ids of the first folder's files start with when there are several folders.
    pub(crate) fn primary_prefix(&self) -> Option<String> {
        self.folders.first().filter(|_| self.is_multi_root()).map(|f| format!("{}/", f.key))
    }

    /// The primary (first) folder's [`Workspace`] adapter.
    pub fn primary_ws(&self) -> &dyn Workspace {
        self.folders.first().map_or(&*self.ws, |f| &*f.ws)
    }

    /// Resolves a workspace node/buffer id to a local disk path.
    pub fn local_path(&self, id: &str) -> Option<PathBuf> {
        local_path_in_folders(&self.folders, id)
    }

    /// Whether something is at `id`, asked before a new file is written there. A remote workspace has no
    /// local path to look at, so the file itself is asked for, and only a clear "not there" counts as
    /// free: a write would replace what is in the file.
    pub(crate) fn is_taken(&self, id: &str) -> io::Result<bool> {
        if let Some(path) = self.local_path(id) {
            return Ok(path.exists());
        }
        match self.ws.read(Path::new(id)) {
            Ok(_) => Ok(true),
            // The browser's copy of a remote tree says "not found" for a folder as well.
            Err(_) if self.ws.is_dir(Path::new(id)) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Resolves a workspace node/buffer id to `(folder_root, relative_path_inside_that_folder)`.
    pub fn resolve_local_root_and_rel(&self, id: &str) -> Option<(&Path, String)> {
        let (idx, rel) = resolve_in_folders(&self.folders, id)?;
        let root = self.folders.get(idx)?.root.as_deref()?;
        Some((root, rel))
    }

    /// Returns the local root folder containing `id`, or falls back to the primary root.
    pub fn root_for_path(&self, id: Option<&str>) -> Option<PathBuf> {
        if let Some(id) = id
            && let Some((idx, _)) = resolve_in_folders(&self.folders, id)
            && let Some(root) = self.folders.get(idx).and_then(|f| f.root.as_ref())
        {
            return Some(root.clone());
        }
        self.root.clone()
    }

    /// Returns the [`Workspace`] adapter for the folder containing `id`, or the primary folder's.
    pub fn ws_for_path(&self, id: Option<&str>) -> &dyn Workspace {
        if let Some(id) = id
            && let Some((idx, _)) = resolve_in_folders(&self.folders, id)
            && let Some(folder) = self.folders.get(idx)
        {
            return &*folder.ws;
        }
        self.primary_ws()
    }

    /// Every local root in this workspace as `(prefix_key_if_multi, root_path)`.
    pub fn local_roots(&self) -> Vec<(Option<String>, PathBuf)> {
        let multi = self.is_multi_root();
        self.folders.iter().filter_map(|f| f.root.as_ref().map(|r| (multi.then(|| f.key.clone()), r.clone()))).collect()
    }

    /// Recomputes unique root keys, the composite [`Workspace`], primary `root` and display `name`.
    pub(crate) fn rebuild_workspace(&mut self) {
        assign_unique_keys(&mut self.folders);
        self.ws = workspace_for_folders(&self.folders);
        self.root = self.folders.first().and_then(|f| f.root.clone());
        self.name = workspace_title(&self.folders);
    }
}

/// A workspace to open.
pub struct WorkspaceSpec {
    pub name: String,
    pub ws: Rc<dyn Workspace>,
    pub root: Option<PathBuf>,
    pub folders: Vec<WorkspaceFolder>,
}

impl WorkspaceSpec {
    pub fn local(folder: impl Into<PathBuf>) -> io::Result<WorkspaceSpec> {
        let ws = LocalWorkspace::open(folder.into())?;
        let name = ws.name();
        let root = ws.root().to_owned();
        let ws_rc: Rc<dyn Workspace> = Rc::new(ws);
        let entry = WorkspaceFolder::from_parts(name.clone(), ws_rc.clone(), Some(root.clone()));
        Ok(WorkspaceSpec { name, root: Some(root), ws: ws_rc, folders: vec![entry] })
    }

    /// Opens one or more local folders as a single workspace (multi-root when `folders.len() > 1`).
    pub fn local_folders(paths: Vec<PathBuf>) -> io::Result<WorkspaceSpec> {
        if paths.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "no workspace folders provided"));
        }
        let mut folders = Vec::with_capacity(paths.len());
        for path in paths {
            let folder = WorkspaceFolder::local(path)?;
            if !folders.iter().any(|existing: &WorkspaceFolder| {
                existing
                    .root
                    .as_deref()
                    .zip(folder.root.as_deref())
                    .is_some_and(|(a, b)| crate::recent::same_folder(a, b))
            }) {
                folders.push(folder);
            }
        }
        assign_unique_keys(&mut folders);
        let ws = workspace_for_folders(&folders);
        let root = folders.first().and_then(|f| f.root.clone());
        let name = workspace_title(&folders);
        Ok(WorkspaceSpec { name, ws, root, folders })
    }

    /// A remote workspace backed by a [`Workspace`] proxy without a local root.
    pub fn remote(name: String, ws: Rc<dyn Workspace>) -> WorkspaceSpec {
        let entry = WorkspaceFolder::from_parts(name.clone(), ws.clone(), None);
        WorkspaceSpec { name, ws, root: None, folders: vec![entry] }
    }

    /// Restores the last workspace remembered next to `machine` (`state.toml`), if its folders
    /// still exist on disk.
    pub fn from_state(machine: &Path) -> Option<WorkspaceSpec> {
        let paths = crate::recent::Recents::load(machine).last_workspace_existing();
        if paths.is_empty() {
            return None;
        }
        WorkspaceSpec::local_folders(paths).ok()
    }
}

/// The settings files outside the workspaces: this device's and the group's.
#[derive(Clone, Debug, Default)]
pub struct HostPaths {
    pub group: Option<PathBuf>,
    pub machine: Option<PathBuf>,
    /// The group directory of this device (`device.key`, `group.key`, `group.state`); sessions
    /// and pairing need it.
    pub identity: Option<PathBuf>,
}

impl HostPaths {
    pub fn path(&self, layer: Layer) -> Option<&Path> {
        match layer {
            Layer::Group => self.group.as_deref(),
            Layer::Machine => self.machine.as_deref(),
            Layer::Project => None,
        }
    }
}

/// One line of the palette.
#[derive(Clone, Debug)]
pub struct PaletteItem {
    pub label: String,
    pub detail: Option<String>,
    pub run: Msg,
}

/// The application.
pub struct App {
    pub(crate) queue: Entity<Queue>,
    /// The panels and their layout (taco-ui dock).
    pub(crate) dock: Entity<DockState>,
    /// The revision of the layout that is in the layout file, and when it was written.
    pub(crate) layout_saved: u64,
    pub(crate) layout_saved_at: f64,
    pub(crate) palette_input: Entity<InputState>,
    pub(crate) palette_list: Entity<ListState>,
    pub(crate) menu_state: Entity<MenuState>,
    /// The menu bar of the desktop layout: which of File, View, Go and Settings is open. The phone
    /// layout opens the same menus from the burger, in `menu`.
    pub(crate) menu_bar: MenuBar,
    /// The pointer is over the find-in-files field of the explorer.
    pub(crate) search_hover: Entity<bool>,
    pub slots: Vec<Slot>,
    pub active: usize,
    pub palette: Option<PaletteMode>,
    /// The open menu of the phone layout (the burger, the panel list, or a menu chosen under the burger).
    pub menu: Option<(MenuKind, Rect)>,
    pub(crate) restore_focus: Option<Id>,
    pub layers: SettingsLayers,
    pub settings: Settings,
    pub host: HostPaths,
    /// Problems found in the settings files, shown in the status bar.
    pub settings_problems: Vec<String>,
    /// The theme files of this device (`themes/*.json` next to `machine.toml`).
    pub(crate) user_themes: crate::user_themes::UserThemes,
    /// A theme file changed: the theme on screen is built again even when its id is the same.
    pub(crate) theme_dirty: bool,
    /// A tab whose close was refused because of unsaved changes, and the version of its text then:
    /// closing it again discards that text, and not what was typed since.
    pub(crate) close_armed: Option<(String, u64)>,
    /// The terminal's cell size in logical pixels.
    pub(crate) cell: (f32, f32),
    pub(crate) touch: bool,
    /// The phone layout: whether it is on, the panel it shows and the swipe in progress.
    pub(crate) phone: crate::phone::Phone,
    /// The theme a person left for a contrast theme with Ctrl+Alt+H, to go back to it.
    pub(crate) before_contrast: Option<String>,
    /// What the platform services keep for the app: the file watcher, a terminal that was asked
    /// for and the events not yet applied (see `services`).
    pub(crate) services: crate::services::Services,
    /// A buffer whose save was refused because the file changed on disk, and the hash of the text the
    /// file held then (none when it could not be read): saving again overwrites that text only.
    pub(crate) overwrite_armed: Option<(String, Option<u64>)>,
    /// The way to a language server on another node, when the host has a group connection.
    pub(crate) lsp_connector: Option<std::sync::Arc<dyn taco_node::lsp::LspConnector>>,
    /// When to ask again for a language server on the group: the device had no group at the last try.
    pub(crate) lsp_retry: Option<f64>,
    /// This device's identity, loaded when a session or a pairing needs it.
    pub(crate) identity: Option<Identity>,
    /// How "Pair a device" starts its host; `None` is `PairHost::start_with` (see `set_pair_starter`).
    pub(crate) pair_starter: Option<crate::session_app::PairStarter>,
    /// The session or pairing dialog on screen.
    pub dialog: Option<Dialog>,
    /// Tasks and the test explorer.
    pub(crate) tasks: crate::tasks::TasksState,
    /// The agents panel: the nodes' agents, the approval inbox, the review of a branch.
    pub(crate) agents: crate::agents_panel::AgentsPanel,
    /// Agent presentation overlays, anchored highlights, and follow state (`present`).
    pub(crate) present: crate::present::PresentState,
    /// Agent UI control approvals, action log, and user UI events (`ui_control`).
    pub(crate) ui_control: crate::ui_control::UiControlState,
    /// Embedded Web panel state and agent URL proposals (`web_panel`).
    pub(crate) web: crate::web_panel::WebPanelState,
    /// The group panel: the devices of the group.
    pub(crate) group: crate::group_panel::GroupPanel,
    /// Shells on other nodes of the group.
    pub(crate) remote: crate::remote_terminal::RemoteTerminals,
    /// Which buffers have edits waiting to be saved by themselves (see `autosave`).
    pub(crate) autosave: crate::autosave::AutoSave,
    /// The folders opened last, kept in `state.toml` next to the machine settings.
    pub(crate) recents: crate::recent::Recents,
    /// The folder dialog and the chord that opens it (see `folders`).
    pub(crate) folders: crate::folders::FolderState,
    /// Updates: the feed, the notice, the steps after "Update now" (see `updates`).
    pub(crate) updates: crate::updates::Updates,
    /// Explorer context menus, touch long-press, and New/Rename/Delete dialogs (`workspace_files`).
    pub(crate) files: crate::workspace_files::WorkspaceFilesState,
    /// Editor tab context menu, touch long-press, and bulk-close confirmation (`tab_menu`).
    pub(crate) tab_menu: crate::tab_menu::TabMenuState,
    /// A line shown before its tab had a size, placed again once it has one (`reveal`).
    pub(crate) pending_reveal: Option<crate::reveal::PendingReveal>,
}

/// Height of a terminal row and the font size behind it.
const TERMINAL_LINE: f32 = 18.0;

impl App {
    /// Opens the first workspace of `specs` and keeps the others as inactive slots.
    pub fn new(cx: &mut Cx, specs: Vec<WorkspaceSpec>, host: HostPaths) -> App {
        crate::icons::register(cx);
        let queue = cx.new_entity(Queue::default());
        let touch = cx.theme.touch;
        let style = taco_render::TextStyle::mono(12.5).line_height(TERMINAL_LINE);
        let cw = cx.text.shape("MMMMMMMMMMMMMMMMMMMM", &style, None).width / 20.0;
        let mut app = App {
            queue,
            dock: App::new_dock(cx, &host),
            layout_saved: 0,
            layout_saved_at: f64::NEG_INFINITY,
            palette_input: cx.new_entity(InputState::new("")),
            palette_list: cx.new_entity(ListState { selected: Some(0), ..ListState::default() }),
            menu_state: cx.new_entity(MenuState::default()),
            menu_bar: MenuBar::new(cx).title_height(crate::view::TOP_BAR_INNER),
            search_hover: cx.new_entity(false),
            slots: specs
                .into_iter()
                .map(|s| {
                    let folders = if s.folders.is_empty() {
                        vec![WorkspaceFolder::from_parts(s.name.clone(), s.ws.clone(), s.root.clone())]
                    } else {
                        s.folders
                    };
                    Slot {
                        name: s.name,
                        ws: s.ws,
                        root: s.root,
                        folders,
                        status: StatusStream::default(),
                        live: None,
                        session: None,
                    }
                })
                .collect(),
            active: 0,
            palette: None,
            menu: None,
            restore_focus: None,
            layers: SettingsLayers::new(),
            settings: Settings::default(),
            user_themes: crate::user_themes::UserThemes::new(host.machine.as_deref()),
            theme_dirty: false,
            host,
            settings_problems: Vec::new(),
            close_armed: None,
            cell: (cw, TERMINAL_LINE),
            touch,
            phone: Default::default(),
            before_contrast: None,
            services: Default::default(),
            lsp_connector: None,
            lsp_retry: None,
            overwrite_armed: None,
            identity: None,
            pair_starter: None,
            dialog: None,
            tasks: crate::tasks::TasksState::new(cx),
            agents: Default::default(),
            present: Default::default(),
            ui_control: Default::default(),
            web: crate::web_panel::WebPanelState::new(cx),
            group: Default::default(),
            remote: Default::default(),
            autosave: Default::default(),
            recents: Default::default(),
            folders: crate::folders::FolderState::new(cx),
            updates: Default::default(),
            files: crate::workspace_files::WorkspaceFilesState::new(cx),
            tab_menu: crate::tab_menu::TabMenuState::new(cx),
            pending_reveal: None,
        };
        app.load_host_settings();
        app.read_user_themes();
        app.load_recents();
        if app.slots.is_empty() {
            // No folder to open: the settings (theme, motion) still apply to the empty state.
            app.apply_settings(cx);
        } else {
            app.activate(cx, 0);
            // The folders the app was started with count as opened, the first one last so it is
            // the newest.
            let roots: Vec<PathBuf> = app.slots.iter().filter_map(|s| s.root.clone()).collect();
            for root in roots.into_iter().rev() {
                app.note_recent(root);
            }
            app.persist_workspace_folders();
        }
        app
    }

    // ---- workspaces ----

    pub fn active_slot(&self) -> Option<&Slot> {
        self.slots.get(self.active)
    }

    pub fn live(&self) -> Option<&Live> {
        self.slots.get(self.active).and_then(|s| s.live.as_ref())
    }

    pub(crate) fn live_mut(&mut self) -> Option<&mut Live> {
        self.slots.get_mut(self.active).and_then(|s| s.live.as_mut())
    }

    pub(crate) fn say(&mut self, text: impl Into<String>) {
        if let Some(slot) = self.slots.get_mut(self.active) {
            slot.status.push(text);
        }
    }

    /// Makes workspace `index` the active one and builds its `Live`.
    pub(crate) fn activate(&mut self, cx: &mut Cx, index: usize) {
        self.active = index;
        self.read_project_settings();
        self.apply_settings(cx);
        let slot = &self.slots[index];
        let scan = scan_folders(&slot.folders, &self.settings.exclude, SCAN_LIMIT);
        let (files, truncated) = (scan.files.len(), scan.truncated);
        let multi = slot.is_multi_root();
        let root_keys: Vec<String> = slot.folders.iter().map(|f| f.key.clone()).collect();
        let unreadable = self.slots[index].primary_ws().list(Path::new("")).err();
        let live = Live::open(cx, scan);
        if multi {
            let tree = live.tree;
            cx.update(&tree, |t, _| {
                for key in &root_keys {
                    t.expanded.insert(key.clone());
                }
            });
        }
        self.slots[index].live = Some(live);
        self.persist_workspace_folders();
        self.say(if truncated {
            format!("Opened workspace, {files} files (the tree is cut at {SCAN_LIMIT} entries)")
        } else {
            format!("Opened workspace, {files} files")
        });
        if let Some(e) = unreadable {
            let hint = if cfg!(target_os = "android") {
                " (a folder made by adb needs `adb shell chmod -R a+rwX <folder>`)"
            } else {
                ""
            };
            self.say(format!("Cannot read the workspace folder: {e}{hint}"));
        }
        self.start_language_server();
        self.ensure_session();
        self.tasks_on_workspace_activated(cx);
        self.refresh_problems(cx);
    }

    /// Drops the active workspace's `Live`. Unsaved buffers are the caller's to check.
    pub(crate) fn deactivate(&mut self, cx: &mut Cx) {
        let index = self.active;
        if let Some(live) = self.slots[index].live.take() {
            let buffers = live.buffers.len();
            self.autosave.reset();
            live.release(cx);
            self.slots[index].status.push(format!("Deactivated, {buffers} buffers closed"));
        }
    }

    pub fn dirty_count(&self, cx: &Cx) -> usize {
        self.live().map_or(0, |l| l.buffers.iter().filter(|b| b.is_dirty(cx)).count())
    }

    pub(crate) fn switch_workspace(&mut self, cx: &mut Cx, index: usize) {
        if index >= self.slots.len() || index == self.active && self.live().is_some() {
            return;
        }
        if !self.leave_workspace(cx) {
            return;
        }
        self.deactivate(cx);
        self.activate(cx, index);
    }

    /// Saves what auto save may, then reports whether the active workspace can be left: it
    /// cannot while a file has unsaved changes.
    pub(crate) fn leave_workspace(&mut self, cx: &mut Cx) -> bool {
        self.auto_save_flush(cx);
        let dirty = self.dirty_count(cx);
        if dirty > 0 {
            self.say(format!("{dirty} unsaved files: save them before switching workspace"));
            return false;
        }
        true
    }

    // ---- settings ----

    fn load_host_settings(&mut self) {
        for layer in [Layer::Group, Layer::Machine] {
            let Some(path) = self.host.path(layer) else { continue };
            match std::fs::read_to_string(path) {
                Ok(text) => {
                    if let Err(e) = self.layers.set_text(layer, &text) {
                        self.settings_problems.push(e);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => self.settings_problems.push(format!("{} settings: {e}", layer.name())),
            }
        }
    }

    pub(crate) fn read_project_settings(&mut self) {
        let text = self
            .slots
            .get(self.active)
            .and_then(|s| s.primary_ws().read(Path::new(PROJECT_SETTINGS)).ok())
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        if let Err(e) = self.layers.set_text(Layer::Project, &text) {
            self.settings_problems.push(e);
        }
    }

    /// Resolves the layers and applies what they say to the theme, the motion setting and the
    /// open editors.
    pub(crate) fn apply_settings(&mut self, cx: &mut Cx) {
        let (settings, problems) = self.layers.resolved();
        self.settings = settings;
        for p in problems {
            if !self.settings_problems.contains(&p) {
                self.settings_problems.push(p);
            }
        }
        let wanted = self.theme_by_id(&self.settings.theme).unwrap_or_else(|| {
            let line = format!(
                "theme `{}` is not a built-in theme and no file in the themes folder has this id; Dark is used",
                self.settings.theme
            );
            if !self.settings_problems.contains(&line) {
                self.settings_problems.push(line);
            }
            Theme::dark()
        });
        if cx.theme.id != wanted.id || std::mem::take(&mut self.theme_dirty) {
            let theme = wanted.with_touch(self.touch);
            cx.set_theme(theme.clone());
            self.restyle_editors(cx, &theme);
        }
        if cx.settings.reduced_motion != self.settings.reduced_motion {
            cx.set_reduced_motion(self.settings.reduced_motion);
        }
        let tab = self.settings.tab_size;
        if let Some(live) = self.live() {
            for b in &live.buffers {
                cx.update(&b.editor, |e, _| {
                    let mut o = e.doc.options();
                    if o.tab_size != tab {
                        o.tab_size = tab;
                        e.doc.set_options(o);
                    }
                });
            }
        }
    }

    /// A theme by id: the eight built-in ones, then the files of the themes folder.
    pub(crate) fn theme_by_id(&self, id: &str) -> Option<Theme> {
        Theme::by_id(id).or_else(|| self.user_themes.get(id).cloned())
    }

    /// Every theme the person can choose, in the order of the menu, theirs last.
    pub(crate) fn all_themes(&self) -> Vec<Theme> {
        let mut all = Theme::all();
        all.extend(self.user_themes.loaded.themes.iter().cloned());
        all
    }

    /// Reads the themes folder. Each problem that is new is a line in the status stream and counts with the
    /// settings problems.
    pub(crate) fn read_user_themes(&mut self) {
        for line in self.user_themes.reload() {
            self.settings_problems.push(line.clone());
            self.say(line);
        }
    }

    fn restyle_editors(&self, cx: &mut Cx, theme: &Theme) {
        let styles = style_table(theme);
        if let Some(live) = self.live() {
            for b in &live.buffers {
                let styles = styles.clone();
                cx.update(&b.editor, |e, _| {
                    e.set_theme(theme);
                    e.set_syntax_styles(styles);
                });
            }
        }
    }

    /// Writes a layer's file after a change.
    fn write_layer(&mut self, layer: Layer, text: &str) -> Result<(), String> {
        match layer {
            Layer::Project => {
                let slot = self.slots.get(self.active).ok_or("no workspace")?;
                slot.primary_ws().write(Path::new(PROJECT_SETTINGS), text.as_bytes()).map_err(|e| e.to_string())
            }
            _ => {
                let path =
                    self.host.path(layer).ok_or_else(|| format!("no {} settings file is configured", layer.name()))?;
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                }
                taco_fs::save(path, text.as_bytes()).map_err(|e| e.to_string())
            }
        }
    }

    /// Sets one value in a layer, writes the layer's file and applies the result.
    pub fn set_setting(&mut self, cx: &mut Cx, layer: Layer, path: &str, value: Value) {
        let text = self.layers.set_value(layer, path, value);
        match self.write_layer(layer, &text) {
            Ok(()) => self.say(format!("Set {path} in the {} settings", layer.name())),
            Err(e) => self.say(format!("Could not write the {} settings: {e}", layer.name())),
        }
        self.apply_settings(cx);
        self.record_ui_event("setting", format!("Set {path} ({})", layer.name()), None);
    }

    // ---- buffers ----

    /// The file the keys act on: the open file of the active editor panel.
    pub fn active_buffer_id(&self, cx: &Cx) -> Option<String> {
        let live = self.live()?;
        live.pane_buffer(cx, &live.active().id)
    }

    /// The editor of the active buffer when it has keyboard focus.
    pub fn focused_editor(&self, cx: &Cx) -> Option<Entity<RustacoEditor>> {
        let id = self.active_buffer_id(cx)?;
        if !cx.is_focused(self.active_editor_element(cx)?) {
            return None;
        }
        self.live()?.buffer(&id).map(|b| b.editor)
    }

    pub(crate) fn make_buffer(&self, cx: &mut Cx, id: &str, label: &str, kind: BufferKind, text: &str) -> Buffer {
        let editor = {
            let mut ed = RustacoEditor::new(text, id, &mut cx.text, &cx.theme);
            ed.set_syntax_styles(style_table(&cx.theme));
            let mut o = ed.doc.options();
            o.tab_size = self.settings.tab_size;
            ed.doc.set_options(o);
            let first_line = text.lines().next().unwrap_or("");
            let language = language_id(id, first_line);
            if let Some(l) = language {
                ed.doc.set_language_editing(rustaco_syntax::language_editing(l));
            }
            (ed, language)
        };
        let (ed, language) = editor;
        let saved = ed.doc.model().version();
        Buffer {
            id: id.to_owned(),
            label: label.to_owned(),
            kind,
            editor: cx.new_entity(ed),
            saved,
            conflict: false,
            deleted: false,
            changed_by_agent: None,
            disk: crate::autosave::text_hash(text),
            checked_version: saved,
            syntax: language.and_then(FileSyntax::new),
            language,
        }
    }

    pub(crate) fn is_project_settings_path(&self, path: &str) -> bool {
        if path == PROJECT_SETTINGS {
            return true;
        }
        self.active_slot()
            .filter(|s| s.is_multi_root())
            .and_then(|s| s.folders.first())
            .is_some_and(|f| path == format!("{}/{PROJECT_SETTINGS}", f.key))
    }

    pub(crate) fn open_file(&mut self, cx: &mut Cx, path: &str) {
        let Some(live) = self.live() else { return };
        if live.buffer(path).is_none() && live.media(path).is_none() {
            if crate::present::is_session_tab_id(path) {
                // The text came from the node; a closed tab has nothing to read here.
                self.say(format!("{} was closed; the agent can open it again", crate::present::tab_display(path)));
                return;
            }
            let bytes = match self.slots[self.active].ws.read(Path::new(path)) {
                Ok(b) => b,
                Err(e) if e.kind() == io::ErrorKind::NotFound && self.is_project_settings_path(path) => Vec::new(),
                Err(e) => {
                    self.say(format!("Cannot open {path}: {e}"));
                    return;
                }
            };
            let label = path.rsplit('/').next().unwrap_or(path).to_owned();
            match crate::media::classify_file(path, &bytes) {
                crate::media::FileContent::Text(text) => {
                    let buffer = self.make_buffer(cx, path, &label, BufferKind::File, &text);
                    self.live_mut().expect("live").buffers.push(buffer);
                    self.say(format!("Opened {path}"));
                    self.lsp_did_open(cx, path);
                }
                crate::media::FileContent::Image(decoded) => {
                    let tab = crate::media::MediaTab::image(path, &label, decoded);
                    self.live_mut().expect("live").media.push(tab);
                    self.say(format!("Opened {path}"));
                }
                crate::media::FileContent::Binary { bytes } => {
                    let tab = crate::media::MediaTab::binary(path, &label, bytes);
                    self.live_mut().expect("live").media.push(tab);
                    self.say(format!("Opened {path} (binary file, {bytes} bytes)"));
                }
            }
        }
        self.activate_tab(cx, path);
        self.record_ui_event("file.open", format!("Opened {path}"), Some(path.to_owned()));
    }

    fn open_host_settings(&mut self, cx: &mut Cx, layer: Layer) {
        let id = format!("settings:{}", layer.name());
        if self.live().is_some_and(|l| l.buffer(&id).is_none()) {
            let Some(path) = self.host.path(layer).map(Path::to_owned) else {
                self.say(format!("No {} settings file is configured", layer.name()));
                return;
            };
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|_| format!("# {} settings, {}\n# theme = \"dark\"\n", layer.name(), path.display()));
            let label = format!("{} settings", layer.name());
            let buffer = self.make_buffer(cx, &id, &label, BufferKind::Host(layer), &text);
            // The template is not on disk yet: the buffer starts out modified.
            let mut buffer = buffer;
            if !path.exists() {
                buffer.saved = u64::MAX;
            }
            self.live_mut().expect("live").buffers.push(buffer);
            self.say(format!("Opened the {} settings", layer.name()));
        }
        self.activate_tab(cx, &id);
    }

    /// Closes tab `id` of the active editor.
    fn close_buffer(&mut self, cx: &mut Cx, id: &str) {
        let Some(pane) = self.active_pane_id().map(str::to_owned) else { return };
        self.close_tab(cx, &pane, id);
    }

    /// Closes tab `id` of editor panel `pane`. A file that another editor panel shows stays open
    /// there and nothing is asked; the last tab of an extra editor closes the panel.
    pub(crate) fn close_tab(&mut self, cx: &mut Cx, pane: &str, id: &str) {
        if self.close_diff(cx, id) {
            return;
        }
        let Some(live) = self.live() else { return };
        if live.media(id).is_some() {
            let shown_elsewhere = live.panes.iter().any(|p| p.id != pane && p.has(id));
            let was_active = live.active().id == pane && live.pane_media(cx, pane).as_deref() == Some(id);
            if !shown_elsewhere
                && let Some(live) = self.live_mut()
                && let Some(at) = live.media.iter().position(|m| m.id == id)
            {
                live.media.remove(at);
            }
            self.remove_tab(cx, pane, id);
            if was_active {
                let pane = self.active_pane_id().map(str::to_owned);
                match pane {
                    Some(p) => self.focus_pane(cx, &p),
                    None => cx.request_focus(ids::tree()),
                }
            }
            self.say(format!("Closed {id}"));
            return;
        }
        let Some(buffer) = live.buffer(id) else { return };
        let shown_elsewhere = live.panes.iter().any(|p| p.id != pane && p.has(id));
        let was_active = live.active().id == pane && live.pane_buffer(cx, pane).as_deref() == Some(id);
        if shown_elsewhere {
            self.remove_tab(cx, pane, id);
        } else {
            let dirty = buffer.is_dirty(cx);
            let asked = Some((id.to_owned(), cx.read(&buffer.editor, |e| e.doc.model().version())));
            if dirty && self.close_armed != asked {
                self.close_armed = asked;
                self.say(format!("{id} has unsaved changes: save with Ctrl+S, or close it again to discard them"));
                return;
            }
            self.close_armed = None;
            let live = self.live_mut().expect("live");
            let at = live.buffers.iter().position(|b| b.id == id).expect("the buffer exists");
            let removed = live.buffers.remove(at);
            cx.remove(removed.editor);
            self.remove_tab(cx, pane, id);
            self.lsp_did_close(id);
            self.autosave.forget(id);
        }
        if was_active {
            // The keys need somewhere to go: the next tab, or the explorer when none is left.
            let pane = self.active_pane_id().map(str::to_owned);
            match pane.and_then(|p| self.buffer_in(cx, &p).map(|b| (p, b))) {
                Some((p, b)) => cx.request_focus(ids::editor_in(&p, &b)),
                None => cx.request_focus(ids::tree()),
            }
        }
        self.say(format!("Closed {id}"));
        self.record_ui_event("tab.close", format!("Closed {id}"), Some(id.to_owned()));
    }

    fn save_buffer(&mut self, cx: &mut Cx, id: &str) {
        let Some(live) = self.live() else { return };
        let Some(buffer) = live.buffer(id) else { return };
        // The answer is good for the text that is on disk now: another change there is asked about again.
        let asked = buffer.conflict.then(|| {
            let on_disk = self.slots[self.active].ws.read(Path::new(id)).ok();
            (id.to_owned(), on_disk.map(|bytes| crate::autosave::text_hash(&String::from_utf8_lossy(&bytes))))
        });
        if asked.is_some() && self.overwrite_armed != asked {
            self.overwrite_armed = asked;
            self.say(format!("{id} changed on disk: save again to overwrite it, or use File: Reload from disk"));
            return;
        }
        self.overwrite_armed = None;
        let _ = self.write_buffer(cx, id, false);
    }

    /// Writes a buffer to its file. `quiet` is auto save: no line in the status stream when it
    /// worked, and the session is not asked for a snapshot every time. The error is on the status
    /// line already; it is returned for a caller that has someone else to tell.
    pub(crate) fn write_buffer(&mut self, cx: &mut Cx, id: &str, quiet: bool) -> Result<(), String> {
        let Some(buffer) = self.live().and_then(|l| l.buffer(id)) else { return Err(format!("{id} is not open")) };
        let (kind, editor) = (buffer.kind.clone(), buffer.editor);
        let (text, version) = cx.read(&editor, |e| (e.doc.text(), e.doc.model().version()));
        let result = match &kind {
            BufferKind::File => {
                self.slots[self.active].ws.write(Path::new(id), text.as_bytes()).map_err(|e| e.to_string())
            }
            BufferKind::Compare => Err("this is a copy for comparing; it cannot be saved".to_owned()),
            BufferKind::AgentSession => Err(
                "this is an agent session's version of the file; it reaches the workspace when the review is accepted"
                    .to_owned(),
            ),
            BufferKind::Host(layer) => {
                // Check that it parses before it replaces the file.
                let mut probe = self.layers.clone();
                probe.set_text(*layer, &text).and_then(|()| self.write_layer(*layer, &text))
            }
        };
        match result {
            Ok(()) => {
                if let Some(b) = self.live_mut().and_then(|l| l.buffers.iter_mut().find(|b| b.id == id)) {
                    b.saved = version;
                    b.conflict = false;
                    b.deleted = false;
                    b.changed_by_agent = None;
                    b.disk = crate::autosave::text_hash(&text);
                    b.checked_version = version;
                }
                if !quiet {
                    self.say(format!("Saved {id}"));
                    self.record_ui_event("file.save", format!("Saved {id}"), Some(id.to_owned()));
                }
                match kind {
                    BufferKind::Host(layer) => {
                        let _ = self.layers.set_text(layer, &text);
                        self.apply_settings(cx);
                    }
                    BufferKind::File if self.is_project_settings_path(id) => {
                        self.read_project_settings();
                        self.apply_settings(cx);
                    }
                    BufferKind::File => {
                        self.lsp_did_save(id);
                        self.session_saved(id, !quiet, cx.now());
                    }
                    BufferKind::Compare | BufferKind::AgentSession => {}
                }
            }
            Err(e) => {
                self.say(format!("Could not {}save {id}: {e}", if quiet { "auto " } else { "" }));
                return Err(e);
            }
        }
        Ok(())
    }

    pub(crate) fn save_all(&mut self, cx: &mut Cx) {
        let ids: Vec<String> =
            self.live().map(|l| l.buffers.iter().map(|b| b.id.clone()).collect()).unwrap_or_default();
        let mut saved = 0;
        for id in ids {
            let dirty = self.live().and_then(|l| l.buffer(&id)).is_some_and(|b| b.is_dirty(cx));
            if dirty {
                self.save_buffer(cx, &id);
                saved += 1;
            }
        }
        self.say(format!("Saved {saved} files"));
    }

    // ---- palette ----

    pub fn palette_query(&self, cx: &Cx) -> String {
        cx.read(&self.palette_input, |i| i.text.clone())
    }

    /// The items of the open palette for its current query, best first.
    pub fn palette_items(&self, cx: &Cx) -> Vec<PaletteItem> {
        let Some(mode) = self.palette else { return Vec::new() };
        let query = self.palette_query(cx);
        match mode {
            PaletteMode::Commands => commands::matching(&query)
                .into_iter()
                .filter(|c| self.folders.offers(c.id))
                .take(50)
                .map(|c: &Command| PaletteItem {
                    label: c.title.to_owned(),
                    detail: c.keys.map(display_keys),
                    run: Msg::Command(c.id),
                })
                .collect(),
            PaletteMode::Recent => self.recent_items(&query),
            PaletteMode::Machines => self.machine_items(&query),
            PaletteMode::Browse => self.browse_items(&query),
            PaletteMode::RemoveFolder => self.remove_folder_items(&query),
            PaletteMode::Files => {
                let Some(live) = self.live() else { return Vec::new() };
                rank(&query, live.scan.files.iter().map(String::as_str))
                    .into_iter()
                    .take(50)
                    .map(|(_, path)| {
                        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
                        PaletteItem {
                            label: name.to_owned(),
                            detail: (!dir.is_empty()).then(|| dir.to_owned()),
                            run: Msg::Open(path.to_owned()),
                        }
                    })
                    .collect()
            }
            PaletteMode::Themes => {
                // A theme of the person's own that has the name of another theme is told apart by its file.
                let themes = self.all_themes();
                let all: Vec<(String, Theme)> = themes
                    .iter()
                    .map(|t| match self.user_themes.file_of(t.id) {
                        Some(file) if themes.iter().filter(|o| o.name == t.name).count() > 1 => {
                            (format!("{} ({file})", t.name), t.clone())
                        }
                        _ => (t.name.to_owned(), t.clone()),
                    })
                    .collect();
                rank(&query, all.iter().map(|(label, _)| label.as_str()))
                    .into_iter()
                    .filter_map(|(_, label)| {
                        let (_, t) = all.iter().find(|(l, _)| l == label)?;
                        let base = if t.dark { "dark" } else { "light" };
                        let own = self.user_themes.file_of(t.id).map(|f| format!(", themes/{f}")).unwrap_or_default();
                        let detail =
                            if t.id == cx.theme.id { format!("current, {base}{own}") } else { format!("{base}{own}") };
                        Some(PaletteItem { label: label.to_owned(), detail: Some(detail), run: Msg::SetTheme(t.id) })
                    })
                    .collect()
            }
            PaletteMode::Workspaces => {
                let names: Vec<&str> = self.slots.iter().map(|s| s.name.as_str()).collect();
                rank(&query, names)
                    .into_iter()
                    .filter_map(|(_, name)| {
                        let i = self.slots.iter().position(|s| s.name == name)?;
                        let slot = &self.slots[i];
                        Some(PaletteItem {
                            label: slot.name.clone(),
                            detail: Some(if i == self.active && slot.live.is_some() {
                                "active".to_owned()
                            } else {
                                slot.status.last().unwrap_or("inactive").to_owned()
                            }),
                            run: Msg::SwitchWorkspace(i),
                        })
                    })
                    .collect()
            }
        }
    }

    /// Closes the open menu of the menu bar, for another popup that takes its place.
    pub(crate) fn close_bar_menu(&self, cx: &mut Cx) {
        cx.update(&self.menu_bar.bar, |s, _| s.open = None);
    }

    pub(crate) fn open_palette(&mut self, cx: &mut Cx, mode: PaletteMode) {
        self.close_bar_menu(cx);
        self.menu = None;
        self.files.menu = None;
        self.tab_menu.menu = None;
        if self.palette.is_none() {
            self.restore_focus = cx.focused_id();
        }
        self.palette = Some(mode);
        cx.update(&self.palette_input, |i, _| *i = InputState::new(""));
        cx.update(&self.palette_list, |l, _| *l = ListState { selected: Some(0), ..ListState::default() });
        cx.request_focus(ids::palette_input());
    }

    fn close_palette(&mut self, cx: &mut Cx) {
        if self.palette.take().is_some()
            && let Some(id) = self.restore_focus.take()
        {
            cx.request_focus(id);
        }
    }

    fn run_palette(&mut self, cx: &mut Cx, at: Option<usize>) {
        let items = self.palette_items(cx);
        let i = at.unwrap_or_else(|| cx.read(&self.palette_list, |l| l.selected.unwrap_or(0)));
        let Some(item) = items.get(i).cloned() else { return };
        let restore = self.restore_focus.take();
        self.palette = None;
        if let Some(id) = restore {
            cx.request_focus(id);
        }
        self.handle(cx, item.run);
    }

    // ---- search ----

    fn run_search(&mut self, cx: &mut Cx) {
        let Some(live) = self.live() else { return };
        let query = cx.read(&live.search_input, |i| i.text.clone());
        let opts = SearchOptions { case_sensitive: live.search_case_sensitive };
        let results = find_in_files(&*self.slots[self.active].ws, &live.scan.files, &query, opts);
        let message = if query.is_empty() {
            "Type something to search for".to_owned()
        } else {
            format!(
                "{} results in {} files{}",
                results.hits.len(),
                results.files_searched,
                if results.truncated { " (stopped at the limit)" } else { "" }
            )
        };
        let list = live.search_list;
        cx.update(&list, |l, _| *l = ListState { selected: Some(0), ..ListState::default() });
        self.live_mut().expect("live").results = results;
        self.say(message);
    }

    fn toggle_search_case(&mut self, cx: &mut Cx) {
        let Some(live) = self.live_mut() else { return };
        live.search_case_sensitive = !live.search_case_sensitive;
        let query = cx.read(&live.search_input, |i| i.text.clone());
        if !query.is_empty() {
            self.run_search(cx);
        } else {
            cx.notify();
        }
    }

    fn collapse_explorer(&mut self, cx: &mut Cx) {
        let Some(tree) = self.live().map(|l| l.tree) else { return };
        cx.update(&tree, |t, _| t.expanded.clear());
    }

    fn refresh_explorer(&mut self, cx: &mut Cx) {
        let Some(slot) = self.slots.get(self.active) else { return };
        if slot.live.is_none() {
            return;
        }
        let fresh = scan_folders(&slot.folders, &self.settings.exclude, SCAN_LIMIT);
        let count = fresh.files.len();
        if let Some(live) = self.live_mut() {
            live.scan = fresh;
        }
        self.say(format!("Refreshed explorer, {count} files"));
        cx.notify();
    }

    /// Whether a search is on: the explorer then shows its results in place of the tree.
    pub(crate) fn search_active(&self) -> bool {
        self.live().is_some_and(|l| !l.results.query.is_empty())
    }

    /// Empties the field and the results; the tree comes back.
    pub(crate) fn search_clear(&mut self, cx: &mut Cx) {
        let Some(live) = self.live_mut() else { return };
        live.results = SearchResults::default();
        let (input, list) = (live.search_input, live.search_list);
        cx.update(&input, |i, _| *i = InputState::new(""));
        cx.update(&list, |l, _| *l = ListState::default());
    }

    fn search_changed(&mut self, cx: &mut Cx) {
        let empty = self.live().is_some_and(|l| cx.read(&l.search_input, |i| i.text.is_empty()));
        if empty && self.search_active() {
            self.search_clear(cx);
        }
    }

    fn search_escape(&mut self, cx: &mut Cx) {
        let typed = self.live().is_some_and(|l| cx.read(&l.search_input, |i| !i.text.is_empty()));
        if !typed && !self.search_active() {
            // A maximized panel is restored before the focus moves.
            if cx.update(&self.dock, |d, _| d.escape()) {
                return;
            }
            if let Some(element) = self.active_editor_element(cx) {
                cx.request_focus(element);
            }
            return;
        }
        let in_results = cx.focus_within(ids::search_list());
        self.search_clear(cx);
        if in_results {
            cx.request_focus(ids::tree());
        }
    }

    pub(crate) fn open_at(&mut self, cx: &mut Cx, path: &str, line: usize, column: usize) {
        self.open_range(cx, path, line, column, line);
    }

    /// Opens `path` with the caret at `line`, `column` (zero-based) and shows the lines from
    /// `line` to `last_line` the way `reveal` places them.
    pub(crate) fn open_range(&mut self, cx: &mut Cx, path: &str, line: usize, column: usize, last_line: usize) {
        let shown_before = self.active_editor_element(cx).and_then(|id| cx.rect_of(id));
        self.open_file(cx, path);
        let Some(buffer) = self.live().and_then(|l| l.buffer(path)) else { return };
        let target = cx.read(&buffer.editor, |e| {
            let rope = e.doc.rope();
            let line = line.min(rope.len_lines().saturating_sub(1));
            let start = rope.line_to_char(line);
            let line_len = rope.line(line).len_chars();
            let caret = start + column.min(line_len.saturating_sub(1));
            crate::reveal::Target { first: line, last: last_line.max(line), caret }
        });
        self.reveal_in(cx, path, target, shown_before);
    }

    // ---- panels ----

    /// Opens a panel and moves the focus into it: a screen reader user who opens a panel is in it.
    pub(crate) fn open_panel(&mut self, cx: &mut Cx, p: Panel) {
        self.show_panel(cx, p);
        if p == Panel::Terminal {
            self.ensure_terminal(cx);
        }
        self.focus_panel(cx, p);
    }

    /// F6 and Shift+F6: the focus goes to the next or previous region of the window (the panels that
    /// are shown, in the order they are laid out), the way a screen reader user jumps between landmarks.
    fn cycle_region(&mut self, cx: &mut Cx, step: isize) {
        // The phone layout has one region on the screen: F6 goes to the next panel, round the end.
        if self.phone.on {
            self.phone_step(cx, step, true);
            return;
        }
        /// Where the focus goes: an element, or the first one inside a panel.
        enum Target {
            Element(Id),
            Inside(Id),
        }
        let (order, maximized) = cx.read(&self.dock, |d| {
            (d.layout.visible_tree().map(|t| t.panel_ids()).unwrap_or_default(), d.maximized().map(str::to_owned))
        });
        let mut regions: Vec<(String, Target)> = Vec::new();
        for id in order {
            let editor = crate::panels::editor_number(&id).is_some();
            if !editor && Panel::from_id(&id).is_none() {
                continue;
            }
            if maximized.as_ref().is_some_and(|m| *m != id) {
                continue;
            }
            let element = taco_ui::widgets::dock_panel_id(App::dock_id(), &id);
            let target = match Panel::from_id(&id) {
                Some(Panel::Explorer) => Target::Element(ids::tree()),
                Some(Panel::Terminal) => Target::Element(ids::terminal()),
                _ if editor => match self.buffer_in(cx, &id) {
                    Some(path) => Target::Element(ids::editor_in(&id, &path)),
                    None => Target::Inside(element),
                },
                _ => Target::Inside(element),
            };
            regions.push((id, target));
        }
        if regions.len() < 2 {
            return;
        }
        // Where the focus is now; anything outside the panels counts as the editor.
        let here = regions
            .iter()
            .position(|(id, _)| cx.focus_within(taco_ui::widgets::dock_panel_id(App::dock_id(), id)))
            .or_else(|| regions.iter().position(|(id, _)| Some(id.as_str()) == self.active_pane_id()))
            .or_else(|| regions.iter().position(|(id, _)| id == "editor"));
        let n = regions.len() as isize;
        let next = match here {
            Some(i) => (i as isize + step).rem_euclid(n) as usize,
            None if step > 0 => 0,
            None => regions.len() - 1,
        };
        match &regions[next].1 {
            Target::Element(id) => cx.request_focus(*id),
            Target::Inside(id) => cx.request_focus_in(*id),
        }
    }

    /// Asks for the terminal of the active workspace; the platform starts it at the next
    /// frame (`services`), because starting a program needs the platform.
    pub(crate) fn ensure_terminal(&mut self, cx: &mut Cx) {
        let Some(slot) = self.slots.get(self.active) else { return };
        if slot.root.is_none() {
            self.say("The terminal runs on this device only; this workspace is remote");
            return;
        }
        if self.live().is_some_and(|l| l.terminal.is_none()) {
            self.services.want_terminal = true;
            // The next frame starts it; an idle window would otherwise draw it on its next beat.
            cx.request_frame_at(cx.now());
        }
    }

    fn restart_terminal(&mut self, cx: &mut Cx) {
        if let Some(live) = self.live_mut() {
            live.terminal = None;
        }
        self.open_panel(cx, Panel::Terminal);
    }

    /// A command that shows or hides a panel (the key, the menu, the palette): the panels that need
    /// their lists read first do that when they are shown.
    pub(crate) fn toggle_panel_command(&mut self, cx: &mut Cx, p: Panel) {
        // The Editor button of the rail shows or hides every editor panel together.
        if p == Panel::Editor {
            if self.phone.on {
                self.phone_show(cx, "editor", true);
            } else {
                self.toggle_editors(cx);
            }
            return;
        }
        if self.panel_open(cx, p) && !self.phone.on {
            self.hide_panel(cx, p);
            return;
        }
        // The one panel of a phone cannot be hidden: pressing its own button leaves it as it is.
        if !self.prepare_panel(cx, p) {
            self.open_panel(cx, p);
        }
    }

    /// What a panel needs read when it is shown: the lists the panels that are not live fill. Returns
    /// true when the panel was shown too (the agents panel and the list of changes show themselves).
    pub(crate) fn prepare_panel(&mut self, cx: &mut Cx, p: Panel) -> bool {
        match p {
            Panel::Tasks => self.tasks_load(cx, false),
            // The panel shows what the node knows now.
            Panel::Group => self.group.next_poll = 0.0,
            Panel::Tests => {
                self.tasks_load(cx, false);
                if self.tasks.model.is_empty() || self.tasks.needs_discover {
                    self.tests_discover(cx);
                }
            }
            Panel::AgentSessions => {
                self.show_agent_sessions(cx);
                return true;
            }
            Panel::Agents => {
                self.show_agents(cx);
                return true;
            }
            // The panel lists what git reports, so showing it asks git.
            Panel::Changes => {
                self.run_command(cx, "git.changes");
                return true;
            }
            _ => {}
        }
        false
    }

    // ---- editor commands ----

    fn with_active_editor(&mut self, cx: &mut Cx, f: impl FnOnce(&mut RustacoEditor)) {
        let Some(id) = self.active_buffer_id(cx) else { return };
        let Some(buffer) = self.live().and_then(|l| l.buffer(&id)) else { return };
        cx.update(&buffer.editor, |e, _| f(e));
    }

    fn step_tab(&mut self, cx: &mut Cx, delta: isize) {
        let Some(live) = self.live() else { return };
        let files: Vec<&String> =
            live.active().files.iter().filter(|f| live.buffer(f).is_some() || live.media(f).is_some()).collect();
        if files.is_empty() {
            return;
        }
        let Some(active) = live.pane_active_tab(cx, &live.active().id) else { return };
        let n = files.len() as isize;
        let at = files.iter().position(|f| **f == active).unwrap_or(0) as isize;
        let next = files[(at + delta).rem_euclid(n) as usize].clone();
        self.activate_tab(cx, &next);
    }

    // ---- the message handler ----

    pub fn run_command(&mut self, cx: &mut Cx, id: &str) {
        match id {
            "file.save" => {
                if let Some(b) = self.active_buffer_id(cx) {
                    self.save_buffer(cx, &b);
                }
            }
            "file.save_all" => self.save_all(cx),
            "file.reload" => {
                if let Some(b) = self.active_buffer_id(cx) {
                    self.reload_buffer(cx, &b);
                }
            }
            "file.close" => {
                if self.close_active_diff(cx) {
                    return;
                }
                let active = self.live().and_then(|l| l.pane_active_tab(cx, &l.active().id));
                if let Some(b) = active {
                    self.close_buffer(cx, &b);
                }
            }
            "file.open" => self.open_palette(cx, PaletteMode::Files),
            "palette.open" => self.open_palette(cx, PaletteMode::Commands),
            "workspace.switch" => self.open_palette(cx, PaletteMode::Workspaces),
            "folder.open" => self.pick_folder(cx),
            "folder.recent" => self.open_palette(cx, PaletteMode::Recent),
            "folder.add" => self.pick_add_folder(cx),
            "folder.remove" => self.remove_folder_command(cx),
            "search.open" => {
                self.show_panel(cx, Panel::Explorer);
                cx.request_focus(ids::search_input());
            }
            "view.explorer" => {
                // "Show explorer" shows the tree: a search that is on ends.
                self.search_clear(cx);
                self.open_panel(cx, Panel::Explorer);
            }
            "view.sidebar" => self.toggle_panel_command(cx, Panel::Explorer),
            "view.next_region" => self.cycle_region(cx, 1),
            "view.previous_region" => self.cycle_region(cx, -1),
            "view.terminal" => self.toggle_panel_command(cx, Panel::Terminal),
            "view.problems" => self.toggle_panel_command(cx, Panel::Problems),
            "view.tasks" => self.toggle_panel_command(cx, Panel::Tasks),
            "view.tests" => self.toggle_panel_command(cx, Panel::Tests),
            "view.web" => self.toggle_panel_command(cx, Panel::Web),
            "view.group" => self.toggle_panel_command(cx, Panel::Group),
            "view.reset_layout" => self.reset_layout(cx),
            "view.split_right" => self.split_editor(cx, taco_ui::dock::DockSide::Right),
            "view.split_down" => self.split_editor(cx, taco_ui::dock::DockSide::Bottom),
            "view.next_editor" => self.focus_editor_step(cx, 1),
            "view.previous_editor" => self.focus_editor_step(cx, -1),
            "view.editor_1" => self.focus_editor_number(cx, 1),
            "view.editor_2" => self.focus_editor_number(cx, 2),
            "view.editor_3" => self.focus_editor_number(cx, 3),
            "view.move_editor" => self.move_editor(cx),
            "view.close_editor" => self.close_editor_panel(cx),
            "task.stop" => self.handle_tasks(cx, crate::tasks::TaskMsg::Stop),
            "task.build" => self.run_build_command(cx),
            "tests.run_all" => self.handle_tasks(cx, crate::tasks::TaskMsg::TestsRunAll),
            "tests.run_failed" => self.handle_tasks(cx, crate::tasks::TaskMsg::TestsRunFailed),
            "tests.run_caret" => self.handle_tasks(cx, crate::tasks::TaskMsg::TestsRunAtCaret),
            "tests.refresh" => self.handle_tasks(cx, crate::tasks::TaskMsg::TestsRefresh),
            "terminal.new" => self.restart_terminal(cx),
            "terminal.remote" => self.remote_terminal_command(cx),
            "tab.next" => self.step_tab(cx, 1),
            "tab.previous" => self.step_tab(cx, -1),
            "editor.fold" => self.with_active_editor(cx, |e| {
                let line = e.doc.rope().char_to_line(e.doc.selections().primary().head);
                e.view.fold(e.doc.model(), line);
            }),
            "editor.unfold" => self.with_active_editor(cx, |e| {
                let line = e.doc.rope().char_to_line(e.doc.selections().primary().head);
                e.view.unfold(e.doc.model(), line);
            }),
            "editor.fold_all" => self.with_active_editor(cx, |e| e.view.fold_all(e.doc.model())),
            "editor.unfold_all" => self.with_active_editor(cx, |e| e.view.unfold_all(e.doc.model())),
            c if self.session_command(cx, c) => {}
            c if self.agents_command(cx, c) => {}
            c if self.update_command(cx, c) => {}
            c if self.web_settings_command(cx, c) => {}
            c if self.ui_control_settings_command(cx, c) => {}
            c if self.extra_ui_command(cx, c) => {}
            c if self.file_command(cx, c) => {}
            c if self.tab_command(cx, c) => {}
            "settings.open_project" => {
                let path = self.slots.get(self.active).map_or_else(
                    || PROJECT_SETTINGS.to_owned(),
                    |s| {
                        if s.is_multi_root() {
                            format!("{}/{PROJECT_SETTINGS}", s.folders[0].key)
                        } else {
                            PROJECT_SETTINGS.to_owned()
                        }
                    },
                );
                self.open_file(cx, &path);
            }
            "settings.open_machine" => self.open_host_settings(cx, Layer::Machine),
            "settings.open_group" => self.open_host_settings(cx, Layer::Group),
            "settings.reload" => {
                self.settings_problems.clear();
                self.user_themes.reload();
                self.settings_problems.extend(self.user_themes.loaded.problems.iter().cloned());
                self.theme_dirty = true;
                self.load_host_settings();
                self.read_project_settings();
                self.apply_settings(cx);
                self.say("Settings reloaded");
            }
            "theme.choose" => self.open_palette(cx, PaletteMode::Themes),
            "theme.toggle_contrast" => {
                // Contrast Night or Contrast Day by the base of the current theme; pressed again,
                // the theme from before comes back (Dark or Light when none is remembered).
                let next = if cx.theme.high_contrast {
                    self.before_contrast.take().unwrap_or_else(|| cx.theme.plain_twin().id.to_owned())
                } else {
                    self.before_contrast = Some(cx.theme.id.to_owned());
                    cx.theme.contrast_twin().id.to_owned()
                };
                self.set_setting(cx, Layer::Machine, "theme", Value::String(next));
            }
            "theme.toggle_motion" => {
                let next = !cx.settings.reduced_motion;
                self.set_setting(cx, Layer::Machine, "reduced_motion", Value::Boolean(next));
            }
            other => {
                if !self.run_feature_command(cx, other) {
                    self.say(format!("Unknown command {other}"));
                }
            }
        }
    }

    pub fn handle(&mut self, cx: &mut Cx, msg: Msg) {
        match msg {
            Msg::Open(path) => self.open_file(cx, &path),
            Msg::Close(id) => self.close_buffer(cx, &id),
            Msg::CloseIn(pane, id) => self.close_tab(cx, &pane, &id),
            Msg::Command(id) => {
                self.record_ui_event("command", format!("Ran command {id}"), Some(id.to_owned()));
                self.run_command(cx, id);
            }
            Msg::RemoteTerminal(node) => self.open_remote_terminal(cx, node),
            Msg::Update(m) => self.handle_update(cx, m),
            Msg::SetTheme(id) => self.set_setting(cx, Layer::Machine, "theme", Value::String(id.into())),
            Msg::PaletteOpen(mode) => self.open_palette(cx, mode),
            Msg::PaletteClose => self.close_palette(cx),
            Msg::PaletteRun(at) => self.run_palette(cx, at),
            Msg::Search => self.run_search(cx),
            Msg::SearchChanged => self.search_changed(cx),
            Msg::SearchEscape => self.search_escape(cx),
            Msg::SearchToggleCase => self.toggle_search_case(cx),
            Msg::SearchClear => self.search_clear(cx),
            Msg::ExplorerCollapseAll => self.collapse_explorer(cx),
            Msg::ExplorerRefresh => self.refresh_explorer(cx),
            Msg::PaneCommand(pane, cmd) => {
                if let Some(live) = self.live_mut()
                    && live.panes.iter().any(|p| p.id == pane)
                {
                    live.active_pane = pane;
                }
                self.run_command(cx, cmd);
            }
            Msg::OpenHit(i) => {
                if let Some(hit) = self.live().and_then(|l| l.results.hits.get(i)).cloned() {
                    self.open_at(cx, &hit.path, hit.line, hit.column);
                }
            }
            Msg::OpenProblem(i) => {
                if let Some(p) = self.live().and_then(|l| l.problems.get(i)).cloned() {
                    self.open_at(cx, &p.path, p.line, p.column);
                }
            }
            Msg::ToggleProblemFilter(errors) => {
                if let Some(live) = self.live_mut() {
                    if errors {
                        live.problems_errors = !live.problems_errors;
                    } else {
                        live.problems_warnings = !live.problems_warnings;
                    }
                    let list = live.problems_list;
                    cx.update(&list, |l, _| l.selected = Some(0));
                }
            }
            Msg::SwitchWorkspace(i) => self.switch_workspace(cx, i),
            Msg::OpenFolder(path) => self.open_folder(cx, path),
            Msg::AddFolder(path) => self.add_folder_to_workspace(cx, path),
            Msg::RemoveWorkspaceFolder(idx) => self.remove_folder_from_workspace(cx, idx),
            Msg::BrowseTo(path) => {
                self.folders.browse = path;
                self.open_palette(cx, PaletteMode::Browse);
            }
            Msg::Tasks(m) => self.handle_tasks(cx, m),
            Msg::ShowMenu(kind, anchor) => {
                self.files.menu = None;
                self.tab_menu.menu = None;
                self.agents.close_picker();
                // On the desktop the four menus are the menu bar's: it opens them and gives them the
                // focus, and gives the focus back when the menu closes.
                let in_bar = if self.phone.on { None } else { crate::view::MENUS.iter().position(|k| *k == kind) };
                if let Some(i) = in_bar {
                    self.menu = None;
                    self.menu_bar.set_open(cx, ids::menu_bar(), Some(i));
                    return;
                }
                self.close_bar_menu(cx);
                if self.menu.is_none() {
                    self.restore_focus = cx.focused_id();
                }
                self.menu = Some((kind, anchor));
                let now = cx.now();
                cx.update(&self.menu_state, |m, _| *m = MenuState::opened(now));
                cx.request_focus(ids::menu());
            }
            Msg::FocusEditor => {
                // Escape in a panel restores a maximized panel first.
                if cx.update(&self.dock, |d, _| d.escape()) {
                    return;
                }
                // On a phone the file is on another panel: go back to it.
                if self.phone.on {
                    let pane = self.active_pane_id().unwrap_or(Panel::Editor.id()).to_owned();
                    self.phone_show(cx, &pane, true);
                    return;
                }
                if let Some(element) = self.active_editor_element(cx) {
                    cx.request_focus(element);
                }
            }
            Msg::CloseMenu => {
                self.menu = None;
                self.close_bar_menu(cx);
                if let Some(id) = self.restore_focus.take() {
                    cx.request_focus(id);
                }
            }
            Msg::TogglePanel(p) => self.toggle_panel_command(cx, p),
            Msg::ShowPanel(p) => {
                if self.phone.on {
                    self.phone_show(cx, p.id(), true);
                } else if !self.panel_open(cx, p) {
                    self.toggle_panel_command(cx, p);
                } else {
                    self.focus_panel(cx, p);
                }
            }
            Msg::PhonePanel(id) => self.phone_show(cx, &id, true),
            Msg::PhoneStep(step) => self.phone_step(cx, step, false),
            Msg::RestoreFocus => {}
            Msg::Ext(m) => self.handle_ext(cx, m),
            Msg::Session(action) => self.session_action(cx, action),
            Msg::Agents(a) => self.agents_action(cx, a),
            Msg::Present(p) => self.handle_present(cx, p),
            Msg::UiControl(u) => self.handle_ui_control(cx, u),
            Msg::Web(w) => self.handle_web(cx, w),
            Msg::Files(f) => self.handle_file_msg(cx, f),
            Msg::Tabs(t) => self.handle_tab_msg(cx, t),
        }
    }

    /// Applies what was queued since the last frame.
    pub(crate) fn drain(&mut self, cx: &mut Cx) {
        if cx.read(&self.queue, |q| q.0.is_empty()) {
            return;
        }
        let msgs = cx.update(&self.queue, |q, _| std::mem::take(&mut q.0));
        for m in msgs {
            self.handle(cx, m);
        }
    }

    /// Synchronizes `saved` and `changed_by_agent` on any buffer whose current text matches its
    /// saved disk hash (e.g. after Ctrl+Z / undo restores the exact saved text for agent or human
    /// edits). Runs once per document version change, so idle frames do zero hashing.
    pub(crate) fn sync_clean_buffers(&mut self, cx: &Cx) {
        let Some(live) = self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) else { return };
        let mut cleaned_ids = Vec::new();
        for b in &mut live.buffers {
            let version = cx.read(&b.editor, |e| e.doc.model().version());
            if version == b.saved {
                b.checked_version = version;
                if b.changed_by_agent.is_some() {
                    b.changed_by_agent = None;
                }
                continue;
            }
            if b.saved == u64::MAX || b.conflict || b.deleted || version == b.checked_version {
                continue;
            }
            b.checked_version = version;
            let matches_disk = cx.read(&b.editor, |e| crate::autosave::text_hash(&e.doc.text()) == b.disk);
            if matches_disk {
                b.saved = version;
                b.changed_by_agent = None;
                cleaned_ids.push(b.id.clone());
            }
        }
        for id in cleaned_ids {
            self.autosave.forget(&id);
        }
    }

    /// The per-frame upkeep that is not a reaction to a message: terminal output, syntax
    /// colours, language server answers. Changes the context only when something changed, so a
    /// quiet application draws no frames.
    pub(crate) fn upkeep(&mut self, cx: &mut Cx) {
        self.finish_pending_reveal(cx);
        self.sync_clean_buffers(cx);
        self.auto_save_tick(cx);
        // What the dock did (a panel maximized or restored) is announced; the layout is kept on disk.
        if let Some(event) = cx.update(&self.dock, |d, _| d.event.take()) {
            let title =
                |id: &str| Panel::from_id(id).map_or_else(|| crate::editors::pane_title(id), |p| p.title().to_owned());
            match event {
                taco_ui::widgets::DockEvent::Maximized(id) => self.say(format!("{} maximized", title(&id))),
                taco_ui::widgets::DockEvent::Restored(id) => self.say(format!("{} restored", title(&id))),
                taco_ui::widgets::DockEvent::CloseRequested(id) => {
                    self.remove_editor_panel(cx, &id);
                    self.say(format!("Closed {}", title(&id)));
                }
                taco_ui::widgets::DockEvent::SplitRequested(id, side) => self.split_editor_panel(cx, Some(id), side),
            }
        }
        self.save_layout_if_changed(cx);
        self.update_present_visibility(cx);
        self.files_upkeep(cx);
        self.tab_menu_upkeep(cx);
        let active = self.active_buffer_id(cx);
        let Some(live) = self.slots.get_mut(self.active).and_then(|s| s.live.as_mut()) else { return };
        let mut more = false;
        if let Some(buffer) = live.buffers.iter_mut().find(|b| Some(&b.id) == active.as_ref())
            && let Some(syntax) = buffer.syntax.as_mut()
            && cx.read(&buffer.editor, |e| syntax.wants_update(e))
        {
            more = cx.update(&buffer.editor, |e, _| syntax.update(e, Duration::from_millis(8)));
        }
        if more {
            let at = cx.now() + 0.016;
            cx.request_frame_at(at);
        }
        self.poll_language_server(cx);
        self.features_upkeep(cx);
    }
}

/// Key text as a menu or the palette shows it: `ctrl-shift-p` becomes `Ctrl+Shift+P`.
pub fn display_keys(keys: &str) -> String {
    keys.split('-')
        .map(|p| {
            let mut c = p.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

impl App {
    /// Whether the find-in-files field of the explorer is at full strength: the pointer is over
    /// it, it has the focus, it holds text, or the screen is a touch screen. At rest it is dimmed.
    pub fn search_field_is_full(&self, cx: &Cx) -> bool {
        let Some(live) = self.live() else { return false };
        cx.theme.touch
            || cx.read(&self.search_hover, |h| *h)
            || cx.read(&live.search_input, |i| !i.text.is_empty())
            || cx.focus_within(ids::search_input())
    }
}
