//! The editor application: workspaces, panels, the file tree, tabs, the command palette, find in
//! files, settings in layers, syntax highlighting, a terminal and a language server client.
//!
//! [`App`] is the Mediator between panels, workspaces and services (spec 3, 13). It reaches
//! files only through `taco_node::Workspace`, so a remote node and a local one look the same.
//! Widgets and keys put [`Msg`]s on a queue and [`App::view`] applies them, so every change to the
//! application happens in one place. Only the active workspace has a [`Live`]; an inactive one
//! keeps its status stream and nothing else (spec 5, memory budget).
//!
//! There is no window here: the host (`apps/taco`) owns the event loop and calls `view` every
//! frame, and tests drive the same `Ui` with synthetic events and read the accessibility tree.

#![allow(
    clippy::type_complexity,
    reason = "callbacks are boxed closures; an alias per signature would hide the signatures"
)]

mod agents_panel;
mod app;
mod autosave;
mod caption;
mod chat_text;
mod chat_time;
pub mod commands;
pub mod diff_widget;
mod editors;
mod features;
mod folders;
pub mod fs;
mod gitcli;
mod group_dialogs;
mod group_panel;
pub mod icons;
pub mod identity;
mod logo;
mod lsp;
pub mod media;
pub mod pair;
mod panels;
mod phone;
pub(crate) mod present;
pub mod recent;
mod remote_terminal;
mod reveal;
pub mod search;
mod services;
pub mod session;
mod session_app;
pub mod settings;
pub mod status;
pub mod syntax;
pub mod tab_menu;
mod tasks;
pub mod terminal;
mod termview;
mod ui_control;
mod updates;
pub mod user_themes;
mod view;
pub mod web_panel;
pub mod workspace_files;

pub use agents_panel::{AgentPicker, AgentsMsg, PRESENT_MCP_DOCS_URL, PublishAction};
pub use app::{
    App, Buffer, BufferKind, HostPaths, Live, MenuKind, Msg, PROJECT_SETTINGS, PaletteItem, PaletteMode, Problem, Slot,
    WorkspaceSpec, display_keys, ids,
};
pub use features::{ExtMsg, HunkOp, completion_option_id};
pub use group_dialogs::{
    CreateGroupDialog, RemoveDialog, RemoveEntry, RemoveReason, SECRET_CAPACITY, STALE_AFTER_SECS, SecretText,
};
pub use logo::{LOGO_PNG, icon_rgba, logo};
pub use lsp::{FAKE_SERVER, LspHandle};
pub use media::{FileContent, ImageFormat, MediaKind, MediaTab};
pub use panels::{LayoutPreset, Panel, default_layout, layout_from_json, layout_to_json};
pub use phone::{PHONE_SHORT_SIDE, SWIPE_DISTANCE, SWIPE_EDGE, SWIPE_SLOPE, SwipeTracker, is_phone};
pub use present::{PresentMsg, session_tab_id};
pub use session_app::{
    Dialog, PREPARING, PairDialog, PairStarter, PairState, Phase, RestoreSummary, SessionAction, SessionSlot,
};
pub use settings::{AgentOpenPages, AgentUiControl};
pub use tab_menu::{CloseConfirm, TabMenuTarget, TabMsg};
pub use tasks::TaskMsg;
pub use ui_control::{PendingUiAction, UiActionLogEntry, UiControlMsg};
pub use updates::{UpdateLauncher, UpdateMsg};
pub use web_panel::{UrlProposal, WebMsg};
pub use workspace_files::{ExplorerMenuTarget, FileDialog, FileMsg, FileTemplate};

use std::cell::RefCell;
use std::rc::Rc;

use taco_platform::UiShell;
use taco_ui::{Cx, Theme, ThemeExt, Ui};

/// A UI with the application in it. `touch` makes rows and controls larger for fingers. The theme
/// starts as dark; the settings layers may change it as the application starts.
pub fn new_app(touch: bool, specs: Vec<WorkspaceSpec>, host: HostPaths) -> (Ui, App) {
    let mut cx = Cx::new(Theme::dark().with_touch(touch));
    let app = App::new(&mut cx, specs, host);
    (Ui::new(cx, commands::keymap(), "Taco"), app)
}

/// The application as an app for a platform host (`taco-platform-desktop` or `-android`): the
/// shell carries the clipboard, the soft keyboard's view of the focused editor and the lifecycle,
/// and each frame gives the application the platform's services (`App::service`).
pub fn new_shell(touch: bool, specs: Vec<WorkspaceSpec>, host: HostPaths) -> UiShell {
    new_shell_with_lsp(touch, specs, host, None)
}

/// Like [`new_shell`], with the way to language servers on other nodes when the host has a
/// group connection (`lsp.rust = "node:auto"`, see `App::set_lsp_connector`).
pub fn new_shell_with_lsp(
    touch: bool,
    specs: Vec<WorkspaceSpec>,
    host: HostPaths,
    lsp: Option<std::sync::Arc<dyn taco_node::lsp::LspConnector>>,
) -> UiShell {
    new_shell_with_connectors(touch, specs, host, lsp, None, None)
}

/// The ways a device with a node of its own reaches the group. A device without a node has none.
#[derive(Clone, Default)]
pub struct Connectors {
    /// Language servers on other nodes (`App::set_lsp_connector`).
    pub lsp: Option<std::sync::Arc<dyn taco_node::lsp::LspConnector>>,
    /// The agents of the group (`App::set_agents_connector`).
    pub agents: Option<std::sync::Arc<dyn taco_agents::AgentsConnector>>,
    /// Running tasks on the group (`App::set_task_launcher`).
    pub tasks: Option<std::sync::Arc<dyn taco_node::launch::TaskLauncher>>,
    /// The devices of the group for the group panel (`App::set_group_connector`).
    pub group: Option<std::sync::Arc<dyn taco_node::group::GroupConnector>>,
    /// Shells on other nodes of the group (`App::set_shell_connector`).
    pub shell: Option<std::sync::Arc<dyn taco_node::shell::ShellConnector>>,
    /// A sentence for the group panel and the status bar: why the editor has no node, or what was left
    /// alone when the groups of two folders were found (`App::set_group_note`).
    pub group_note: Option<String>,
    /// Where to look for updates and how to download them (`App::set_update_source`). `None`: no update notice.
    pub updates: Option<std::sync::Arc<dyn taco_update::UpdateSource>>,
}

/// Like [`new_shell_with_lsp`], with the way to the agents of the group (`App::set_agents_connector`)
/// and the way to run tasks on it (`App::set_task_launcher`) as well.
pub fn new_shell_with_connectors(
    touch: bool,
    specs: Vec<WorkspaceSpec>,
    host: HostPaths,
    lsp: Option<std::sync::Arc<dyn taco_node::lsp::LspConnector>>,
    agents: Option<std::sync::Arc<dyn taco_agents::AgentsConnector>>,
    tasks: Option<std::sync::Arc<dyn taco_node::launch::TaskLauncher>>,
) -> UiShell {
    new_shell_with(touch, specs, host, Connectors { lsp, agents, tasks, ..Connectors::default() })
}

/// The application as an app for a platform host, with every connector the host has.
pub fn new_shell_with(touch: bool, specs: Vec<WorkspaceSpec>, host: HostPaths, connectors: Connectors) -> UiShell {
    let mut cx = Cx::new(Theme::dark().with_touch(touch));
    let mut app = App::new(&mut cx, specs, host);
    if let Some(connector) = connectors.lsp {
        app.set_lsp_connector(connector);
    }
    if let Some(connector) = connectors.agents {
        app.set_agents_connector(connector);
    }
    if let Some(launcher) = connectors.tasks {
        app.set_task_launcher(launcher);
    }
    if let Some(connector) = connectors.group {
        app.set_group_connector(connector);
    }
    if let Some(connector) = connectors.shell {
        app.set_shell_connector(connector);
    }
    if let Some(source) = connectors.updates {
        app.set_update_source(source);
    }
    if let Some(note) = connectors.group_note {
        app.say(note.clone());
        app.set_group_note(Some(note));
    }
    let app = Rc::new(RefCell::new(app));
    let ui = Ui::new(cx, commands::keymap(), "Taco");
    let (for_view, for_editor, for_lifecycle, for_services, for_post, for_save) =
        (app.clone(), app.clone(), app.clone(), app.clone(), app.clone(), app);
    UiShell::new(ui, move |cx| for_view.borrow_mut().view(cx))
        .with_editor_finder(move |cx| for_editor.borrow().focused_editor(cx))
        .with_lifecycle_hook(move |l| for_lifecycle.borrow_mut().lifecycle(l))
        .with_services(move |cx, platform| for_services.borrow_mut().service(cx, platform))
        .with_post_frame(move |cx, platform, scale, overlay| {
            for_post.borrow_mut().sync_webview(cx, platform, scale, overlay)
        })
        .with_save_hook(move |cx, moment| for_save.borrow_mut().save_moment(cx, moment))
}
