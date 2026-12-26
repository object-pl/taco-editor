//! Tasks and the test explorer (roadmap phase 7 and 4b, alpha criterion 3).
//!
//! The Tasks panel runs a command for the open project through a [`TaskLauncher`]: on a device
//! that is in a group the app's node announces it, the group bids, and the chosen node runs it
//! on a snapshot of the project (the session's snapshot, unsaved buffers included); on a
//! desktop without a group the command runs in the project folder. The output streams into a
//! terminal grid, Ctrl+C or Stop cancels, and the panel shows the exit code, the duration and
//! the "why here" record of the placement.
//!
//! A [`StructuredStream`] reads the same bytes on this side: compiler diagnostics go to the
//! Problems panel (paths are the project's), libtest events and cucumber output fill the
//! [`Model`] the test explorer shows. A test run is a task like any other.
//!
//! Layout of the module: [`config`] (`.taco/tasks.toml`), [`model`] (results and their tree),
//! [`sources`] (tests and scenarios found in files), [`cucumber`] (scenario results from text),
//! [`view`] (the two panels). This file is the application's side: state, messages and the
//! per-frame pump.

pub(crate) mod config;
pub(crate) mod cucumber;
pub(crate) mod model;
pub(crate) mod sources;
mod view;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use taco_exec::diagnostics::{Diagnostic, Level, PathRewriter};
use taco_exec::stream::{Item, StructuredStream};
use taco_exec::testevents::parse_junit;
use taco_exec::{Command, WorkKind};
use taco_node::Workspace;
use taco_node::launch::{
    LaunchEvent, LaunchHandle, LaunchSpec, LocalLauncher, MAX_PARALLEL, RunReport, Snapshot, TaskLauncher,
};
use taco_session::GroupCrypto as _;
use taco_term::Terminal;
use taco_ui::widgets::{InputState, ListState, TreeState};
use taco_ui::{Cx, Entity, Id};

use crate::app::{App, Problem};
use crate::panels::Panel;
use crate::session::Event as SessionEvent;
use config::{TaskDef, Tasks};
use cucumber::CucumberParser;
use model::{Counts, Kind, Location, Model, RunPhase, RunSummary, Status, StepRow};
use web_time::Instant;

/// Columns of the output grid: the width of the terminal a node gives a task.
const GRID_COLS: usize = 200;
const GRID_ROWS: usize = 40;

/// How many tasks may wait in the queue behind them.
const MAX_QUEUED: usize = 16;
/// How many ended runs the panel keeps for their output and duration.
const HISTORY_LIMIT: usize = 20;
/// How many newest ended runs keep their full terminal scrollback.
const FULL_HISTORY_GRIDS: usize = 5;
/// Rows kept for older ended runs so their tail stays readable without 2040-row grids.
const COMPACT_HISTORY_ROWS: usize = 200;
/// Maximum unfinished line bytes buffered for test output parsing.
const LINE_LIMIT: usize = 64 * 1024;
/// Sentinel `selected` id after removing the last waiting run with no ended runs, so nothing is
/// highlighted and a second Stop does not fall back to an active run (`alloc_id` starts at 1).
const NO_RUN_SELECTED: u64 = 0;

const NO_LAUNCHER_NOTICE: &str = "This device cannot run tasks itself and has no node of a group to run them. \
    Join a group with a node (Device: Join a group), then run the task again.";

fn waiting_notice(limit: usize, waiting: usize) -> String {
    let tasks = if limit == 1 { "1 task runs".to_owned() } else { format!("{limit} tasks run") };
    format!("{tasks} at once; {waiting} waiting in the queue.")
}

fn closed_workspace_report(project: &str) -> RunReport {
    RunReport {
        exit_code: -1,
        cancelled: false,
        elapsed_ms: 0,
        node: None,
        why_here: String::new(),
        error: Some(format!("workspace {project} was closed before the task started")),
    }
}

/// What a widget or a command asks of the tasks.
#[derive(Clone, Debug, PartialEq)]
pub enum TaskMsg {
    /// Run the offered task with this name.
    Run(String),
    /// Stops the active run in view (or the latest active one when nothing is selected), or
    /// removes the selected waiting run and the rest of its plan.
    Stop,
    /// Stop from the Test explorer: stops the active test run in view, or the latest active one, or
    /// removes the first waiting one when no test runs.
    TestsStop,
    ToggleWhy,
    TestsRunAll,
    TestsRunFailed,
    TestsRunAtCaret,
    TestsRunSelected,
    TestsRefresh,
    /// The test or step with this tree node id was opened (click, Enter).
    TestsOpen(String),
    TestsOpenSelected,
    /// Import the JUnit XML file named in the field of the panel.
    TestsImport,
}

/// What a run is for, so its output goes to the right reader.
#[derive(Clone, Debug, PartialEq)]
enum What {
    Task,
    /// Rust tests: `None` is all of them.
    Rust(Option<Vec<String>>),
    /// Gherkin scenarios by case id; `None` is all of them.
    Scenarios(Option<Vec<String>>),
}

#[derive(Clone)]
struct Planned {
    name: String,
    kind: WorkKind,
    command: Command,
    pin: Option<String>,
    what: What,
    diagnostics: bool,
}

impl Planned {
    fn is_test(&self) -> bool {
        !matches!(self.what, What::Task)
    }
}

/// The workspace folder a task was submitted from, captured so later queue starts, snapshots and
/// launches do not follow `App::active` or another workspace's project settings.
#[derive(Clone)]
struct RunOrigin {
    ws: Rc<dyn Workspace>,
    root: PathBuf,
    project: String,
    remote: Option<String>,
    token: Option<String>,
}

/// A task waiting for a free slot (or for the previous part of its plan).
struct QueuedRun {
    id: u64,
    planned: Planned,
    origin: RunOrigin,
    /// The run that has to end before this one starts (the previous part of a plan).
    waits_for: Option<u64>,
    /// The plan this run belongs to; its later parts are dropped if this one cannot launch or is
    /// stopped (a non-zero exit code continues the plan).
    chain: Option<u64>,
}

/// A run in flight.
struct ActiveRun {
    id: u64,
    chain: Option<u64>,
    planned: Planned,
    origin: RunOrigin,
    /// Set once the snapshot is known and the launcher has the task.
    handle: Option<LaunchHandle>,
    /// Waiting for the session's snapshot before the launch.
    snapshotting: bool,
    /// Sequence number of the `SnapshotNow` request this run waits for.
    snapshot_req: Option<u64>,
    launcher: Arc<dyn TaskLauncher>,
    stream: StructuredStream,
    cucumber: CucumberParser,
    /// The unfinished line of text, for the readers that work on lines.
    line: Vec<u8>,
    /// The cargo suite (`Running ...`) of this run, so overlapping runs do not share it.
    suite: String,
    started: Instant,
    place: Option<String>,
    why_here: String,
    stop_asked: bool,
    /// Compiler diagnostics of this run, replacing earlier ones of the same task.
    problems: Vec<Problem>,
    grid: Rc<RefCell<Terminal>>,
    back: Rc<Cell<usize>>,
}

/// A run that ended, kept so its output, duration and status can still be shown.
struct RunRecord {
    id: u64,
    name: String,
    outcome: Outcome,
    phase: RunPhase,
    place: Option<String>,
    why_here: String,
    grid: Rc<RefCell<Terminal>>,
    back: Rc<Cell<usize>>,
    elapsed_ms: u64,
    counts: Counts,
}

/// How the last run ended, for the status line.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Outcome {
    pub name: String,
    pub exit_code: i32,
    pub cancelled: bool,
    pub elapsed_ms: u64,
    pub node: Option<String>,
    pub error: Option<String>,
}

impl Outcome {
    pub fn describe(&self) -> String {
        let secs = self.elapsed_ms as f64 / 1000.0;
        let place = self.node.as_deref().map(|n| format!(" on {n}")).unwrap_or_default();
        if let Some(e) = &self.error {
            format!("{}: not run: {e}", self.name)
        } else if self.cancelled {
            format!("{}: stopped (interrupted) after {secs:.1} s{place}", self.name)
        } else {
            format!("{}: exit code {} after {secs:.1} s{place}", self.name, self.exit_code)
        }
    }
}

pub(crate) struct TasksState {
    pub file: Tasks,
    pub file_problems: Vec<String>,
    /// The workspace and folder the task file and `Cargo.toml` were read for.
    pub loaded_for: Option<(Rc<dyn Workspace>, Rc<dyn Workspace>)>,
    pub has_cargo: bool,
    pub launcher: Option<Arc<dyn TaskLauncher>>,
    /// Whether this device can run tasks itself when the launcher above is absent.
    pub(crate) can_run_locally: bool,
    runs: Vec<ActiveRun>,
    /// Ended runs, oldest first, capped at `HISTORY_LIMIT`.
    history: Vec<RunRecord>,
    /// The run whose output, status and "why here" are shown.
    selected: Option<u64>,
    /// The list of runs in the panel, and what `place_run_selection` last put in it: the runs in
    /// their order and the selected row.
    pub run_list: Entity<ListState>,
    listed: (Vec<u64>, Option<usize>),
    /// The run id last scrolled into view in `run_list`, so background starts and ends do not snap
    /// the scroll position back while the person scrolls.
    revealed_run: Option<u64>,
    /// Set when the run in view just ended, so `place_run_selection` reveals its new row only if
    /// its active row was visible before.
    just_ended_shown: Option<u64>,
    pub last: Option<Outcome>,
    idle_grid: Rc<RefCell<Terminal>>,
    idle_back: Rc<Cell<usize>>,
    waiting_grid: Rc<RefCell<Terminal>>,
    waiting_back: Rc<Cell<usize>>,
    waiting_shown: RefCell<String>,
    pub why_open: bool,
    /// Compiler diagnostics grouped by `(origin root, task name)` so overlapping runs only replace
    /// their own task's diagnostics and each workspace only sees problems of its own folders.
    diagnostics_by_task: BTreeMap<(PathBuf, String), Vec<Problem>>,
    /// Whether a row in `run_list` was clicked in the current frame, so automatic selection does
    /// not override it.
    clicked_this_frame: bool,
    pub model: Model,
    queue: VecDeque<QueuedRun>,
    next_id: u64,
    pub tree: Entity<TreeState>,
    pub filter: Entity<InputState>,
    pub junit: Entity<InputState>,
    /// The filter the tree was last built with.
    pub filter_seen: String,
    /// Row index and `p.clicks` from `PointerPhase::Down` (`on_click` receives `clicks = 1` on
    /// release), so a double click starts a task once and a press on one row never counts on
    /// another.
    pub(crate) press_clicks: Rc<Cell<Option<(usize, u32)>>>,
    pub(crate) tasks_scroll: Rc<Cell<f32>>,
    pub(crate) tasks_focus_seen: Cell<Option<Id>>,
    pub(crate) why_scroll: Rc<Cell<f32>>,
    /// Things the user should know that are not an output: a missing node, a bad file.
    pub notice: Option<String>,
}

impl TasksState {
    pub(crate) fn new(cx: &mut Cx) -> TasksState {
        TasksState {
            file: Tasks::default(),
            file_problems: Vec::new(),
            loaded_for: None,
            has_cargo: false,
            launcher: None,
            can_run_locally: !cfg!(any(target_os = "android", target_arch = "wasm32")),
            runs: Vec::new(),
            history: Vec::new(),
            selected: None,
            run_list: cx.new_entity(ListState::default()),
            listed: (Vec::new(), None),
            revealed_run: None,
            just_ended_shown: None,
            last: None,
            idle_grid: Rc::new(RefCell::new(Terminal::new(GRID_COLS, GRID_ROWS))),
            idle_back: Rc::new(Cell::new(0)),
            waiting_grid: Rc::new(RefCell::new(Terminal::new(GRID_COLS, GRID_ROWS))),
            waiting_back: Rc::new(Cell::new(0)),
            waiting_shown: RefCell::new(String::new()),
            why_open: true,
            diagnostics_by_task: BTreeMap::new(),
            clicked_this_frame: false,
            model: Model::default(),
            queue: VecDeque::new(),
            next_id: 1,
            tree: cx.new_entity(TreeState::default()),
            filter: cx.new_entity(InputState::new("")),
            junit: cx.new_entity(InputState::new("")),
            filter_seen: String::new(),
            press_clicks: Rc::new(Cell::new(None)),
            tasks_scroll: Rc::new(Cell::new(0.0)),
            tasks_focus_seen: Cell::new(None),
            why_scroll: Rc::new(Cell::new(0.0)),
            notice: None,
        }
    }

    fn active_count(&self) -> usize {
        self.runs.len()
    }

    fn queued_count(&self) -> usize {
        self.queue.len()
    }

    fn is_active(&self, id: u64) -> bool {
        self.runs.iter().any(|r| r.id == id)
    }

    fn is_waiting(&self, id: u64) -> bool {
        self.queue.iter().any(|q| q.id == id)
    }

    pub(crate) fn can_stop(&self) -> bool {
        self.shown_active().is_some() || self.shown_waiting().is_some()
    }

    pub(crate) fn can_stop_tests(&self) -> bool {
        self.runs.iter().any(|r| r.planned.is_test()) || self.queue.iter().any(|q| q.planned.is_test())
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Replaces only the diagnostics `task` reported earlier for `root`.
    fn set_diagnostics(&mut self, root: &Path, task: &str, problems: Vec<Problem>) {
        self.diagnostics_by_task.retain(|(r, t), _| !(t == task && crate::recent::same_folder(r, root)));
        if !problems.is_empty() {
            self.diagnostics_by_task.insert((root.to_path_buf(), task.to_owned()), problems);
        }
    }

    pub(crate) fn retain_diagnostics_for_slots(&mut self, slots: &[crate::app::Slot]) {
        self.diagnostics_by_task.retain(|(root, _), _| {
            slots.iter().any(|s| {
                s.folders.iter().any(|f| f.root.as_deref().is_some_and(|r| crate::recent::same_folder(r, root)))
                    || (s.folders.is_empty() && s.root.as_deref().is_some_and(|r| crate::recent::same_folder(r, root)))
            })
        });
    }

    /// The active run in view: the selected one when it is active, or the latest active one when
    /// nothing is selected.
    fn shown_active(&self) -> Option<&ActiveRun> {
        match self.selected {
            Some(id) => self.runs.iter().find(|r| r.id == id),
            None => self.runs.last(),
        }
    }

    /// The waiting run in view: the selected one when it is in the queue, or the first queued one
    /// when nothing is selected and nothing is running.
    fn shown_waiting(&self) -> Option<&QueuedRun> {
        match self.selected {
            Some(id) => self.queue.iter().find(|q| q.id == id),
            None if self.runs.is_empty() => self.queue.front(),
            None => None,
        }
    }

    /// The ended run in view: the selected one when it has ended, or the latest ended one when
    /// nothing is selected, nothing is running and nothing is waiting.
    fn shown_record(&self) -> Option<&RunRecord> {
        match self.selected {
            Some(id) => self.history.iter().rev().find(|r| r.id == id),
            None if self.runs.is_empty() && self.queue.is_empty() => self.history.last(),
            None => None,
        }
    }

    /// The run in view: the selected one, else the latest active, the first waiting or the latest
    /// ended one.
    fn shown_run(&self) -> Option<u64> {
        self.shown_active()
            .map(|r| r.id)
            .or_else(|| self.shown_waiting().map(|q| q.id))
            .or_else(|| self.shown_record().map(|r| r.id))
    }

    fn listed_ids(&self) -> Vec<u64> {
        self.runs
            .iter()
            .map(|r| r.id)
            .chain(self.queue.iter().map(|q| q.id))
            .chain(self.history.iter().rev().map(|r| r.id))
            .collect()
    }

    /// Takes over the row that a click or a key selected in the list since the last frame.
    pub(crate) fn take_run_selection(&mut self, cx: &Cx) -> Option<u64> {
        let row = cx.read(&self.run_list, |l| l.selected);
        if row != self.listed.1
            && let Some(&id) = row.and_then(|i| self.listed.0.get(i))
        {
            self.selected = Some(id);
            return Some(id);
        }
        None
    }

    /// Keeps the list highlight on the run in view as rows shift, revealing the row when the
    /// selected run changed, or when the selected run just ended and its row was visible before.
    pub(crate) fn place_run_selection(&mut self, cx: &mut Cx) {
        let ids = self.listed_ids();
        let shown = self.shown_run();
        let row = shown.and_then(|id| ids.iter().position(|i| *i == id));
        let (cur_selected, scroll) = cx.read(&self.run_list, |l| (l.selected, l.scroll));
        let viewport = scroll.viewport;
        let row_height = cx.theme.row_height();
        let ended_here = self.just_ended_shown.take();
        let was_visible = self.listed.1.is_some_and(|old| {
            let top = old as f32 * row_height;
            top + row_height > scroll.offset + 0.5 && top < scroll.offset + viewport - 0.5
        });
        let changed = shown != self.revealed_run;
        let moved_on_end = shown.is_some() && ended_here == shown && self.listed.1 != row && was_visible;
        let can_reveal = (changed || moved_on_end) && row.is_some() && viewport > 0.0;
        if shown.is_none() {
            self.revealed_run = None;
        }
        if self.listed.0 != ids || cur_selected != row || can_reveal {
            cx.update(&self.run_list, |l, _| {
                l.selected = row;
                // Before the first layout the list has no height to scroll in.
                if can_reveal && let Some(row) = row {
                    l.scroll.reveal(row, row_height);
                }
            });
            if changed && row.is_some() && viewport > 0.0 {
                self.revealed_run = shown;
            }
        }
        self.listed = (ids, row);
    }

    /// One row per run: active runs first, waiting runs in queue order, then ended runs newest
    /// first.
    fn run_summaries(&self) -> Vec<RunSummary> {
        let mut out = Vec::new();
        for r in &self.runs {
            let phase = if r.snapshotting {
                RunPhase::Snapshotting
            } else if r.stop_asked {
                RunPhase::Stopping
            } else {
                RunPhase::Running
            };
            out.push(RunSummary {
                id: r.id,
                name: r.planned.name.clone(),
                phase,
                elapsed_ms: r.started.elapsed().as_millis() as u64,
                place: r.place.clone(),
                counts: self.model.counts_for_run(r.id),
            });
        }
        for q in &self.queue {
            out.push(RunSummary {
                id: q.id,
                name: q.planned.name.clone(),
                phase: RunPhase::Waiting,
                elapsed_ms: 0,
                place: None,
                counts: Counts::default(),
            });
        }
        for r in self.history.iter().rev() {
            out.push(RunSummary {
                id: r.id,
                name: r.name.clone(),
                phase: r.phase,
                elapsed_ms: r.elapsed_ms,
                place: r.place.clone(),
                counts: r.counts,
            });
        }
        out
    }
}

fn problem_of(d: &Diagnostic, task: &str) -> Option<Problem> {
    let error = match d.level {
        Level::Error => true,
        Level::Warning => false,
        _ => return None,
    };
    let span = d.spans.iter().find(|s| s.primary && !s.external)?;
    Some(Problem {
        path: span.path.clone(),
        line: span.line_start.saturating_sub(1) as usize,
        column: span.column_start.saturating_sub(1) as usize,
        error,
        message: format!("[{task}] {}", d.message),
    })
}

impl App {
    /// Compiler diagnostics reported by tasks for the active workspace's folders, with multi-root
    /// folder prefixes applied when the workspace has several folders.
    pub(crate) fn active_task_problems(&self) -> Vec<Problem> {
        let Some(slot) = self.active_slot() else { return Vec::new() };
        let roots = slot.local_roots();
        let mut out = Vec::new();
        for ((diag_root, _), list) in &self.tasks.diagnostics_by_task {
            let Some((prefix, _)) = roots.iter().find(|(_, r)| crate::recent::same_folder(r, diag_root)) else {
                continue;
            };
            for p in list {
                let mut p = p.clone();
                if let Some(key) = prefix {
                    let rel = p.path.replace('\\', "/");
                    p.path = format!("{key}/{rel}");
                }
                out.push(p);
            }
        }
        out
    }

    /// The launcher the host gave: a node of the group. Without one a desktop runs tasks itself.
    pub fn set_task_launcher(&mut self, launcher: Arc<dyn TaskLauncher>) {
        self.tasks.launcher = Some(launcher);
        self.sync_queue_notice();
    }

    /// How many queued runs are ready to take a slot (not merely waiting on an earlier part of
    /// their own plan).
    fn slot_waiting_count(&self) -> usize {
        self.tasks
            .queue
            .iter()
            .filter(|q| match q.waits_for {
                None => true,
                Some(prev) => !self.tasks.is_active(prev) && !self.tasks.queue.iter().any(|x| x.id == prev),
            })
            .count()
    }

    fn sync_queue_notice(&mut self) {
        if self.pick_launcher().is_some() && self.tasks.notice.as_deref() == Some(NO_LAUNCHER_NOTICE) {
            self.tasks.notice = None;
        }
        let is_waiting = self.tasks.notice.as_deref().is_some_and(|n| n.ends_with("waiting in the queue."));
        let waiting = self.slot_waiting_count();
        if waiting == 0 {
            if is_waiting {
                self.tasks.notice = None;
            }
        } else if is_waiting && let Some(launcher) = self.pick_launcher() {
            let limit = launcher.max_parallel().clamp(1, MAX_PARALLEL);
            self.tasks.notice = Some(waiting_notice(limit, waiting));
        }
    }

    /// The output grid and scrollback of the run in view: active, waiting (with a line explaining
    /// what it waits for), or ended; an empty grid when nothing has run.
    fn shown_task_output(&self) -> (Rc<RefCell<Terminal>>, Rc<Cell<usize>>) {
        if let Some(r) = self.tasks.shown_active() {
            return (r.grid.clone(), r.back.clone());
        }
        if let Some(q) = self.tasks.shown_waiting() {
            let text = self.waiting_output_text(q);
            if *self.tasks.waiting_shown.borrow() != text {
                let mut term = Terminal::new(GRID_COLS, GRID_ROWS);
                term.feed(text.as_bytes());
                *self.tasks.waiting_grid.borrow_mut() = term;
                self.tasks.waiting_back.set(0);
                *self.tasks.waiting_shown.borrow_mut() = text;
            }
            return (self.tasks.waiting_grid.clone(), self.tasks.waiting_back.clone());
        }
        if let Some(r) = self.tasks.shown_record() {
            return (r.grid.clone(), r.back.clone());
        }
        (self.tasks.idle_grid.clone(), self.tasks.idle_back.clone())
    }

    fn waiting_output_text(&self, q: &QueuedRun) -> String {
        if let Some(prev_id) = q.waits_for
            && let Some(prev_name) = self
                .tasks
                .runs
                .iter()
                .find(|r| r.id == prev_id)
                .map(|r| r.planned.name.as_str())
                .or_else(|| self.tasks.queue.iter().find(|x| x.id == prev_id).map(|x| x.planned.name.as_str()))
        {
            return format!("{}: waiting for {prev_name} to finish.\r\n", q.planned.name);
        }
        if self.pick_launcher().is_none() {
            return format!("{}: waiting for a task launcher. {NO_LAUNCHER_NOTICE}\r\n", q.planned.name);
        }
        let running: Vec<&str> = self.tasks.runs.iter().map(|r| r.planned.name.as_str()).collect();
        if running.is_empty() {
            format!("{}: waiting in the queue.\r\n", q.planned.name)
        } else {
            let mut out = format!("{}: waiting for a free slot.\r\nRunning:\r\n", q.planned.name);
            for name in running {
                out.push_str(&format!("  {name}\r\n"));
            }
            out
        }
    }

    /// The launcher for this run: the group's, else this device's when it can run programs.
    fn pick_launcher(&self) -> Option<Arc<dyn TaskLauncher>> {
        if let Some(l) = &self.tasks.launcher {
            return Some(l.clone());
        }
        if !self.tasks.can_run_locally {
            return None;
        }
        let local: Arc<dyn TaskLauncher> = Arc::new(LocalLauncher::new("local"));
        Some(local)
    }

    /// The folder of the active workspace in which a run would start and whose task list is shown:
    /// the folder of the active file, else the first one on this device (no run starts elsewhere).
    pub(crate) fn active_task_folder(&self, cx: &Cx) -> Option<(&crate::app::Slot, &crate::fs::WorkspaceFolder)> {
        let slot = self.slots.get(self.active)?;
        let active_file = self.active_buffer_id(cx);
        let folder = active_file
            .as_deref()
            .and_then(|id| crate::fs::resolve_in_folders(&slot.folders, id))
            .and_then(|(idx, _)| slot.folders.get(idx))
            .filter(|f| f.root.is_some())
            .or_else(|| slot.folders.iter().find(|f| f.root.is_some()))
            .or_else(|| slot.folders.first())?;
        Some((slot, folder))
    }

    /// Reads `.taco/tasks.toml` and `Cargo.toml` for the folder in which a run would start when
    /// the active workspace or folder changed.
    pub(crate) fn tasks_load(&mut self, cx: &Cx, force: bool) {
        let Some((slot, folder)) = self.active_task_folder(cx) else { return };
        let same =
            self.tasks.loaded_for.as_ref().is_some_and(|(w, f)| Rc::ptr_eq(w, &slot.ws) && Rc::ptr_eq(f, &folder.ws));
        if !force && same {
            return;
        }
        let (slot_ws, folder_ws) = (slot.ws.clone(), folder.ws.clone());
        let text = folder_ws.read(Path::new(".taco/tasks.toml")).ok().map(|b| String::from_utf8_lossy(&b).into_owned());
        let (file, problems) = text.as_deref().map(config::parse).unwrap_or_default();
        self.tasks.has_cargo = folder_ws.read(Path::new("Cargo.toml")).is_ok();
        self.tasks.file = file;
        self.tasks.file_problems = problems;
        self.tasks.loaded_for = Some((slot_ws, folder_ws));
        if !same {
            self.tasks.tasks_scroll.set(0.0);
            self.tasks.tasks_focus_seen.set(None);
        }
    }

    /// Reloads `.taco/tasks.toml` and resets project-bound Test explorer state when switching to a
    /// different workspace.
    pub(crate) fn tasks_on_workspace_activated(&mut self, cx: &mut Cx) {
        let same = self
            .slots
            .get(self.active)
            .is_some_and(|slot| self.tasks.loaded_for.as_ref().is_some_and(|(w, _)| Rc::ptr_eq(w, &slot.ws)));
        self.tasks_load(cx, true);
        if !same {
            self.tasks.tasks_scroll.set(0.0);
            self.tasks.tasks_focus_seen.set(None);
            self.tasks.model.clear_project();
            self.tasks.filter_seen.clear();
            cx.update(&self.tasks.tree, |t, _| *t = TreeState::default());
            cx.update(&self.tasks.junit, |i, _| *i = InputState::new(""));
            if self.panel_open(cx, Panel::Tests) {
                self.tests_discover(cx);
            }
        }
    }

    pub(crate) fn tasks_clear_workspace(&mut self, cx: &mut Cx) {
        self.tasks.file = Tasks::default();
        self.tasks.file_problems.clear();
        self.tasks.has_cargo = false;
        self.tasks.loaded_for = None;
        self.tasks.tasks_scroll.set(0.0);
        self.tasks.tasks_focus_seen.set(None);
        self.tasks.model.clear_project();
        self.tasks.filter_seen.clear();
        cx.update(&self.tasks.tree, |t, _| *t = TreeState::default());
        cx.update(&self.tasks.junit, |i, _| *i = InputState::new(""));
    }

    /// The tasks the panel offers.
    pub(crate) fn task_defs(&self) -> Vec<TaskDef> {
        config::offered(&self.tasks.file, self.tasks.has_cargo)
    }

    /// Runs `"cargo build"` when offered by the active workspace, else the first offered task.
    pub(crate) fn run_build_command(&mut self, cx: &mut Cx) {
        self.tasks_load(cx, false);
        let defs = self.task_defs();
        let name = defs.iter().find(|d| d.name == "cargo build").or_else(|| defs.first()).map(|d| d.name.clone());
        if let Some(name) = name {
            self.handle_tasks(cx, TaskMsg::Run(name));
        }
    }

    pub(crate) fn handle_tasks(&mut self, cx: &mut Cx, msg: TaskMsg) {
        self.tasks_load(cx, false);
        match msg {
            TaskMsg::Run(name) => {
                let Some(def) = self.task_defs().into_iter().find(|d| d.name == name) else { return };
                self.show_panel(cx, Panel::Tasks);
                let what = if def.kind == WorkKind::Test { What::Rust(None) } else { What::Task };
                let planned = Planned {
                    name: def.name,
                    kind: def.kind,
                    command: def.command,
                    pin: def.pin,
                    what,
                    diagnostics: def.diagnostics,
                };
                self.submit_plan(cx, vec![planned]);
            }
            TaskMsg::Stop => self.stop_run(cx),
            TaskMsg::TestsStop => self.stop_test_run(cx),
            TaskMsg::ToggleWhy => self.tasks.why_open = !self.tasks.why_open,
            TaskMsg::TestsRunAll => {
                self.tests_discover(cx);
                let rust = self.rust_run(None);
                let mut plan = vec![rust];
                if let Some(g) = self.gherkin_run(None) {
                    plan.push(g);
                }
                self.begin_plan(cx, plan);
            }
            TaskMsg::TestsRunFailed => {
                let mut plan = Vec::new();
                let rust = self.tasks.model.failed_ids(Kind::Rust);
                if !rust.is_empty() {
                    plan.push(self.rust_run(Some(rust)));
                }
                let scenarios = self.tasks.model.failed_ids(Kind::Scenario);
                if !scenarios.is_empty()
                    && let Some(g) = self.gherkin_run(Some(scenarios))
                {
                    plan.push(g);
                }
                if plan.is_empty() {
                    self.tasks.notice = Some("No test has failed, so there is nothing to rerun.".into());
                } else {
                    self.begin_plan(cx, plan);
                }
            }
            TaskMsg::TestsRunAtCaret => match self.test_at_caret(cx) {
                Some((kind, id)) => self.run_ids(cx, kind, vec![id]),
                None => {
                    self.tasks.notice = Some("The caret is not in a test or a scenario.".into());
                }
            },
            TaskMsg::TestsRunSelected => match self.selected_ids(cx) {
                Some((kind, ids)) => self.run_ids(cx, kind, ids),
                None => self.tasks.notice = Some("Select a test, a group or a scenario first.".into()),
            },
            TaskMsg::TestsRefresh => {
                self.tests_discover(cx);
            }
            TaskMsg::TestsOpen(node) => self.open_test_node(cx, &node),
            TaskMsg::TestsOpenSelected => {
                if let Some(node) = cx.read(&self.tasks.tree, |t| t.selected.clone()) {
                    self.open_test_node(cx, &node);
                }
            }
            TaskMsg::TestsImport => self.import_junit(cx),
        }
        cx.notify();
    }

    // ---- planning ----

    fn rust_run(&self, ids: Option<Vec<String>>) -> Planned {
        let filters = ids.clone().unwrap_or_default();
        Planned {
            name: if ids.is_some() { "tests".into() } else { "cargo test".into() },
            kind: WorkKind::Test,
            command: self.tasks.file.tests.rust_command(&filters, true),
            pin: None,
            what: What::Rust(ids),
            diagnostics: true,
        }
    }

    /// The Gherkin run of the given scenarios (all when `None`), if the project says how.
    fn gherkin_run(&self, ids: Option<Vec<String>>) -> Option<Planned> {
        let cfg = &self.tasks.file.tests;
        let name = ids.as_ref().map(|ids| {
            let names: Vec<String> =
                ids.iter().filter_map(|id| self.tasks.model.find(id)).map(|c| regex_escape(&c.leaf)).collect();
            format!("^({})$", names.join("|"))
        });
        let command = cfg.gherkin_command(name.as_deref(), None)?;
        Some(Planned {
            name: "features".into(),
            kind: WorkKind::Test,
            command,
            pin: None,
            what: What::Scenarios(ids),
            diagnostics: true,
        })
    }

    fn run_ids(&mut self, cx: &mut Cx, kind: Kind, ids: Vec<String>) {
        let planned = match kind {
            Kind::Rust => Some(self.rust_run(Some(ids))),
            Kind::Scenario => self.gherkin_run(Some(ids)),
        };
        match planned {
            Some(p) => self.begin_plan(cx, vec![p]),
            None => {
                self.tasks.notice =
                    Some("This project has no Gherkin runner: set `gherkin` under [tests] in .taco/tasks.toml.".into());
            }
        }
    }

    fn begin_plan(&mut self, cx: &mut Cx, plan: Vec<Planned>) {
        self.show_panel(cx, Panel::Tests);
        if plan.is_empty() {
            return;
        }
        self.submit_plan(cx, plan);
    }

    // ---- the runs ----

    /// Captures the workspace folder the task is submitted from: a stable handle to its folder,
    /// its path on disk and the project's name.
    fn capture_origin(&self, cx: &Cx) -> Result<RunOrigin, String> {
        let Some((slot, folder)) = self.active_task_folder(cx) else {
            return Err("This workspace is not a folder on this device, so no task can start from it.".into());
        };
        let Some(root) = folder.root.clone() else {
            return Err("This workspace is not a folder on this device, so no task can start from it.".into());
        };
        Ok(RunOrigin {
            ws: folder.ws.clone(),
            root,
            project: slot.name.clone(),
            remote: self.settings.session_remote.clone(),
            token: self.settings.session_token(),
        })
    }

    fn slot_for(&self, origin: &RunOrigin) -> Option<usize> {
        self.slots.iter().position(|s| {
            s.folders.iter().any(|f| {
                Rc::ptr_eq(&f.ws, &origin.ws)
                    && f.root.as_deref().is_some_and(|r| crate::recent::same_folder(r, &origin.root))
            }) || (s.folders.is_empty()
                && Rc::ptr_eq(&s.ws, &origin.ws)
                && s.root.as_deref().is_some_and(|r| crate::recent::same_folder(r, &origin.root)))
        })
    }

    /// What a run needs to start: the project folder and the launcher. Does not touch the queue.
    fn validate_start(&self, cx: &Cx) -> Result<(RunOrigin, Arc<dyn TaskLauncher>), String> {
        let origin = self.capture_origin(cx)?;
        let Some(launcher) = self.pick_launcher() else {
            return Err(NO_LAUNCHER_NOTICE.into());
        };
        Ok((origin, launcher))
    }

    /// Queues a plan and starts as much of the queue as the slots allow. A plan of several parts
    /// runs them one after another. A rejected submission leaves the existing queue alone.
    fn submit_plan(&mut self, cx: &mut Cx, mut plan: Vec<Planned>) -> bool {
        self.tasks_load(cx, false);
        if plan.is_empty() {
            return false;
        }
        let (origin, launcher) = match self.validate_start(cx) {
            Ok(ok) => ok,
            Err(notice) => {
                self.tasks.notice = Some(notice);
                return false;
            }
        };
        if self.tasks.queue.len() + plan.len() > MAX_QUEUED {
            self.tasks.notice =
                Some(format!("The task queue is full ({MAX_QUEUED} waiting). Wait for a run to end or stop one."));
            return false;
        }
        let clicked = self.tasks.take_run_selection(cx);
        let ids: Vec<u64> = (0..plan.len()).map(|_| self.tasks.alloc_id()).collect();
        let first_id = ids[0];
        let chain = (plan.len() > 1).then_some(first_id);
        let mut waits_for = None;
        for (planned, id) in plan.drain(..).zip(ids) {
            self.tasks.queue.push_back(QueuedRun { id, planned, origin: origin.clone(), waits_for, chain });
            waits_for = Some(id);
        }
        self.tasks.notice = None;
        self.pump_queue(cx);
        if clicked.is_none()
            && !self.tasks.clicked_this_frame
            && (self.tasks.is_active(first_id)
                || self.tasks.is_waiting(first_id)
                || self.tasks.history.iter().any(|r| r.id == first_id))
        {
            self.tasks.selected = Some(first_id);
        }
        self.tasks.place_run_selection(cx);
        let waiting = self.slot_waiting_count();
        if waiting > 0 && self.tasks.notice.is_none() {
            let limit = launcher.max_parallel().clamp(1, MAX_PARALLEL);
            self.tasks.notice = Some(waiting_notice(limit, waiting));
        }
        true
    }

    /// Starts queued runs while a slot is free and the head of the queue is not waiting for a
    /// previous part of its plan. When a run cannot start because there is no launcher, the queue
    /// stays as it is and the notice explains why; if its workspace was closed, it ends at once.
    fn pump_queue(&mut self, cx: &mut Cx) {
        loop {
            // The first run whose plan predecessor has finished (or that has none). A later part
            // of a running plan waits behind its predecessor without blocking independent tasks.
            let next = self.tasks.queue.iter().position(|q| match q.waits_for {
                None => true,
                Some(prev) => !self.tasks.is_active(prev) && !self.tasks.queue.iter().any(|x| x.id == prev),
            });
            let Some(idx) = next else { break };
            let Some(launcher) = self.pick_launcher() else {
                self.tasks.notice = Some(NO_LAUNCHER_NOTICE.into());
                break;
            };
            let limit = launcher.max_parallel().clamp(1, MAX_PARALLEL);
            if self.tasks.runs.len() >= limit {
                break;
            }
            let Some(queued) = self.tasks.queue.remove(idx) else { break };
            let follow = !self.tasks.clicked_this_frame
                && queued.waits_for.is_some_and(|prev| self.tasks.shown_run() == Some(prev));
            let next_id = queued.id;
            let Some(slot_idx) = self.slot_for(&queued.origin) else {
                self.end_closed_workspace(cx, queued, launcher);
                if follow {
                    self.tasks.selected = Some(next_id);
                }
                continue;
            };
            self.start_active(cx, queued.id, queued.planned, queued.chain, queued.origin, slot_idx, launcher);
            if follow {
                self.tasks.selected = Some(next_id);
            }
        }
        self.sync_queue_notice();
    }

    fn end_closed_workspace(&mut self, cx: &mut Cx, mut queued: QueuedRun, launcher: Arc<dyn TaskLauncher>) {
        queued.planned.diagnostics = false;
        let report = closed_workspace_report(&queued.origin.project);
        self.tasks.runs.push(ActiveRun {
            id: queued.id,
            chain: queued.chain,
            planned: queued.planned,
            origin: queued.origin,
            handle: None,
            snapshotting: false,
            snapshot_req: None,
            launcher,
            stream: StructuredStream::new(PathRewriter::unrooted()),
            cucumber: CucumberParser::default(),
            line: Vec::new(),
            suite: String::new(),
            started: Instant::now(),
            place: None,
            why_here: String::new(),
            stop_asked: false,
            problems: Vec::new(),
            grid: Rc::new(RefCell::new(Terminal::new(GRID_COLS, GRID_ROWS))),
            back: Rc::new(Cell::new(0)),
        });
        self.finish_run(cx, queued.id, report);
    }

    #[allow(clippy::too_many_arguments, reason = "each part of the queued run is consumed on start")]
    fn start_active(
        &mut self,
        cx: &mut Cx,
        id: u64,
        planned: Planned,
        chain: Option<u64>,
        origin: RunOrigin,
        slot_idx: usize,
        launcher: Arc<dyn TaskLauncher>,
    ) {
        let dirty = self
            .slots
            .get(slot_idx)
            .and_then(|s| s.live.as_ref())
            .map_or(0, |l| l.buffers.iter().filter(|b| b.is_dirty(cx)).count());
        let grid = Rc::new(RefCell::new(Terminal::new(GRID_COLS, GRID_ROWS)));
        let back = Rc::new(Cell::new(0));
        if slot_idx == self.active {
            match &planned.what {
                What::Task => {}
                What::Rust(ids) => self.tasks.model.begin_for_run(id, ids.as_deref(), Some(Kind::Rust), None),
                What::Scenarios(ids) => {
                    self.tasks.model.begin_for_run(id, ids.as_deref(), Some(Kind::Scenario), None);
                }
            }
        }
        if planned.diagnostics {
            self.tasks.set_diagnostics(&origin.root, &planned.name, Vec::new());
            self.refresh_problems(cx);
        }
        let mut run = ActiveRun {
            id,
            chain,
            planned: planned.clone(),
            origin,
            handle: None,
            snapshotting: false,
            snapshot_req: None,
            launcher: launcher.clone(),
            stream: StructuredStream::new(PathRewriter::unrooted()),
            cucumber: CucumberParser::default(),
            line: Vec::new(),
            suite: String::new(),
            started: Instant::now(),
            place: None,
            why_here: String::new(),
            stop_asked: false,
            problems: Vec::new(),
            grid: grid.clone(),
            back: back.clone(),
        };
        let note = if launcher.needs_snapshot() {
            format!("{} on {}, announced with the session's snapshot\r\n", planned.name, launcher.place())
        } else if dirty > 0 {
            format!("{} on {}; {dirty} unsaved files are not part of this run\r\n", planned.name, launcher.place())
        } else {
            format!("{} on {}\r\n", planned.name, launcher.place())
        };
        grid.borrow_mut().feed(note.as_bytes());
        let snapshot_wanted = launcher.needs_snapshot();
        let snapshot_req = if snapshot_wanted {
            self.slots
                .get_mut(slot_idx)
                .and_then(|s| s.session.as_mut())
                .filter(|s| {
                    crate::recent::same_folder(&s.root, &run.origin.root) && s.writable() && !s.client.is_closed()
                })
                .map(|s| s.request_snapshot())
        } else {
            None
        };
        if let Some(req) = snapshot_req {
            // The coordinator pushes the working state, unsaved buffers included, and answers
            // with the commit; the task is launched then (`tasks_snapshot`).
            run.snapshotting = true;
            run.snapshot_req = Some(req);
            self.tasks.runs.push(run);
        } else {
            self.tasks.runs.push(run);
            if snapshot_wanted {
                grid.borrow_mut().feed(
                    b"No session is open on this device: the task runs on HEAD of the project, not on unsaved work\r\n",
                );
            }
            self.launch(cx, id, Snapshot::Head);
        }
        cx.request_frame_at(cx.now() + 0.05);
    }

    fn matching_snapshot_runs(&self, slot_idx: usize, session_root: &Path, answered: u64) -> Vec<u64> {
        self.tasks
            .runs
            .iter()
            .filter(|r| {
                r.snapshotting
                    && self.slot_for(&r.origin) == Some(slot_idx)
                    && crate::recent::same_folder(&r.origin.root, session_root)
                    && r.snapshot_req.is_none_or(|req| answered >= req)
            })
            .map(|r| r.id)
            .collect()
    }

    /// The active workspace's session answered `SnapshotNow`: launch its waiting tasks whose own
    /// request has now been answered on that commit.
    pub(crate) fn tasks_snapshot(&mut self, cx: &mut Cx, result: Result<Option<taco_session::SnapshotInfo>, String>) {
        let active_slot = self.active;
        let Some((session_root, answered)) = self
            .slots
            .get_mut(active_slot)
            .and_then(|s| s.session.as_mut())
            .map(|s| (s.root.clone(), s.note_snapshot_answered()))
        else {
            return;
        };
        let waiting = self.matching_snapshot_runs(active_slot, &session_root, answered);
        if waiting.is_empty() {
            if let Err(e) = result {
                self.say(format!("Snapshot failed: {e}"));
            }
            return;
        }
        self.finish_snapshot_for(cx, &waiting, result);
    }

    fn finish_snapshot_for(
        &mut self,
        cx: &mut Cx,
        waiting: &[u64],
        result: Result<Option<taco_session::SnapshotInfo>, String>,
    ) {
        let group = self.identity.as_ref().map(|i| i.crypto().group().to_owned());
        for &id in waiting {
            let Some(origin) = self.tasks.runs.iter_mut().find(|r| r.id == id && r.snapshotting).map(|r| {
                r.snapshotting = false;
                r.snapshot_req = None;
                r.origin.clone()
            }) else {
                continue;
            };
            let Some(slot_idx) = self.slot_for(&origin) else {
                self.finish_run(cx, id, closed_workspace_report(&origin.project));
                continue;
            };
            let head = taco_session::local::LocalRepo::open(&origin.root).ok().and_then(|r| r.head().ok());
            let branch = head.as_ref().and_then(|h| h.branch.clone()).unwrap_or_else(|| "detached".into());
            let wip = group.as_ref().map(|g| format!("refs/taco/{g}/wip/{branch}"));
            let last = self
                .slots
                .get(slot_idx)
                .and_then(|s| s.session.as_ref())
                .filter(|s| crate::recent::same_folder(&s.root, &origin.root))
                .and_then(|s| {
                    s.pending
                        .iter()
                        .rev()
                        .find_map(|e| match e {
                            SessionEvent::Status(st) => st.last_snapshot,
                            _ => None,
                        })
                        .or_else(|| s.status.as_ref().and_then(|st| st.last_snapshot))
                });
            let snapshot = match &result {
                Ok(Some(info)) => Snapshot::Commit { id: info.commit.to_string(), refname: wip },
                // Nothing changed since the last snapshot: that one is the working state.
                Ok(None) => match (last, head.as_ref().and_then(|h| h.commit)) {
                    (Some(last), _) => Snapshot::Commit { id: last.to_string(), refname: wip },
                    (None, Some(commit)) => Snapshot::Commit { id: commit.to_string(), refname: None },
                    (None, None) => Snapshot::Head,
                },
                Err(e) => {
                    let msg = format!("Snapshot failed ({e}): the task runs on HEAD\r\n");
                    if let Some(run) = self.tasks.runs.iter().find(|r| r.id == id) {
                        run.grid.borrow_mut().feed(msg.as_bytes());
                    }
                    Snapshot::Head
                }
            };
            self.launch(cx, id, snapshot);
        }
    }

    fn launch(&mut self, cx: &mut Cx, run_id: u64, snapshot: Snapshot) {
        let Some(run) = self.tasks.runs.iter().find(|r| r.id == run_id) else { return };
        let spec = LaunchSpec {
            project: run.origin.project.clone(),
            kind: run.planned.kind,
            command: run.planned.command.clone(),
            root: run.origin.root.clone(),
            snapshot,
            remote: run.origin.remote.clone(),
            token: run.origin.token.clone(),
            pin: run.planned.pin.clone(),
        };
        let launcher = run.launcher.clone();
        match launcher.launch(spec) {
            Ok(handle) => {
                if let Some(run) = self.tasks.runs.iter_mut().find(|r| r.id == run_id) {
                    run.handle = Some(handle);
                    run.started = Instant::now();
                }
            }
            Err(e) => {
                let report = RunReport {
                    exit_code: -1,
                    cancelled: false,
                    elapsed_ms: 0,
                    node: None,
                    why_here: String::new(),
                    error: Some(e.to_string()),
                };
                self.finish_run(cx, run_id, report);
            }
        }
    }

    fn stop_active_by_id(&mut self, cx: &mut Cx, id: u64) {
        let mut started = false;
        let mut chain = None;
        if let Some(run) = self.tasks.runs.iter_mut().find(|r| r.id == id) {
            run.stop_asked = true;
            started = run.handle.is_some();
            if let Some(h) = &run.handle {
                h.cancel();
            }
            if started {
                run.grid.borrow_mut().feed(b"^C\r\n");
            }
            chain = run.chain;
        }
        if let Some(c) = chain {
            self.tasks.queue.retain(|q| q.chain != Some(c));
            if let Some(sel) = self.tasks.selected
                && sel != NO_RUN_SELECTED
                && !self.tasks.is_active(sel)
                && !self.tasks.is_waiting(sel)
                && !self.tasks.history.iter().any(|r| r.id == sel)
            {
                self.tasks.selected = Some(id);
            }
            self.sync_queue_notice();
        }
        if !started {
            // Still waiting for the snapshot: nothing started yet.
            let report = RunReport {
                exit_code: 130,
                cancelled: true,
                elapsed_ms: 0,
                node: None,
                why_here: String::new(),
                error: None,
            };
            self.finish_run(cx, id, report);
        }
        self.tasks.place_run_selection(cx);
    }

    /// Stops the active or waiting run in view (falling back when nothing is selected). Stopping a
    /// waiting run removes it and later parts of its plan without ever selecting an active run.
    fn stop_run(&mut self, cx: &mut Cx) {
        if let Some(id) = self.tasks.shown_active().map(|r| r.id) {
            self.stop_active_by_id(cx, id);
            return;
        }
        if let Some(id) = self.tasks.shown_waiting().map(|q| q.id) {
            self.remove_waiting(cx, id);
        }
    }

    /// Takes a waiting run and the later parts of its plan out of the queue. The view moves only if
    /// it was on one of them.
    fn remove_waiting(&mut self, cx: &mut Cx, id: u64) {
        let shown = self.tasks.shown_run();
        let Some(pos) = self.tasks.queue.iter().position(|q| q.id == id) else { return };
        let removed = self.tasks.queue.remove(pos).expect("checked above");
        if let Some(c) = removed.chain {
            self.tasks.queue.retain(|q| !(q.chain == Some(c) && q.id > removed.id));
        }
        let next_waiting = self.tasks.queue.get(pos).or_else(|| self.tasks.queue.back()).map(|q| q.id);
        let newest_ended = self.tasks.history.last().map(|r| r.id);
        if shown.is_some_and(|s| s == id || !self.tasks.listed_ids().contains(&s)) {
            self.tasks.selected = next_waiting.or(newest_ended).or(Some(NO_RUN_SELECTED));
        }
        self.sync_queue_notice();
        self.tasks.place_run_selection(cx);
    }

    fn stop_test_run(&mut self, cx: &mut Cx) {
        let target = self
            .tasks
            .shown_active()
            .filter(|r| r.planned.is_test())
            .or_else(|| self.tasks.runs.iter().rev().find(|r| r.planned.is_test()))
            .map(|r| r.id);
        if let Some(id) = target {
            self.stop_active_by_id(cx, id);
            return;
        }
        let waiting = self
            .tasks
            .shown_waiting()
            .filter(|q| q.planned.is_test())
            .or_else(|| self.tasks.queue.iter().find(|q| q.planned.is_test()))
            .map(|q| q.id);
        if let Some(id) = waiting {
            self.remove_waiting(cx, id);
        }
    }

    /// Settles snapshotting runs: polls sessions of background workspaces, ends runs whose
    /// workspace closed, and launches on HEAD when a session is gone or its channel ended.
    fn pump_snapshots(&mut self, cx: &mut Cx) {
        let mut slots_to_poll: Vec<usize> = Vec::new();
        for run in self.tasks.runs.iter().filter(|r| r.snapshotting) {
            if let Some(idx) = self.slot_for(&run.origin)
                && !slots_to_poll.contains(&idx)
            {
                slots_to_poll.push(idx);
            }
        }
        for idx in slots_to_poll {
            let Some((session_root, events)) =
                self.slots.get_mut(idx).and_then(|s| s.session.as_mut()).map(|s| (s.root.clone(), s.client.poll()))
            else {
                continue;
            };
            for event in events {
                match event {
                    SessionEvent::Snapshot(result) => {
                        let Some(answered) = self
                            .slots
                            .get_mut(idx)
                            .and_then(|s| s.session.as_mut())
                            .map(|s| s.note_snapshot_answered())
                        else {
                            continue;
                        };
                        let ids = self.matching_snapshot_runs(idx, &session_root, answered);
                        if ids.is_empty() {
                            if idx == self.active
                                && let Err(e) = result
                            {
                                self.say(format!("Snapshot failed: {e}"));
                            }
                        } else {
                            self.finish_snapshot_for(cx, &ids, result);
                        }
                    }
                    other => {
                        if let Some(session) = self.slots.get_mut(idx).and_then(|s| s.session.as_mut()) {
                            session.pending.push_back(other);
                        }
                    }
                }
            }
        }

        let still_waiting: Vec<(u64, RunOrigin, Option<u64>)> = self
            .tasks
            .runs
            .iter()
            .filter(|r| r.snapshotting)
            .map(|r| (r.id, r.origin.clone(), r.snapshot_req))
            .collect();
        for (id, origin, req) in still_waiting {
            let Some(idx) = self.slot_for(&origin) else {
                if let Some(run) = self.tasks.runs.iter_mut().find(|r| r.id == id && r.snapshotting) {
                    run.snapshotting = false;
                    run.snapshot_req = None;
                    run.planned.diagnostics = false;
                }
                self.finish_run(cx, id, closed_workspace_report(&origin.project));
                continue;
            };
            let session = self
                .slots
                .get(idx)
                .and_then(|s| s.session.as_ref())
                .filter(|s| crate::recent::same_folder(&s.root, &origin.root));
            let reason = match session {
                None => Some("the session closed"),
                Some(s) if s.pending.iter().any(|e| matches!(e, SessionEvent::Snapshot(_))) => None,
                Some(s) if matches!(s.phase, crate::session_app::Phase::Failed(_)) => Some("the session failed"),
                Some(s) if s.client.is_closed() => Some("the session ended"),
                Some(s) if req.is_some_and(|r| s.snapshots_sent < r) => Some("the session restarted"),
                Some(_) => None,
            };
            if let Some(why) = reason {
                self.finish_snapshot_for(cx, &[id], Err(why.into()));
            }
        }
    }

    /// Reads what the launchers sent since the last frame, and keeps the tree open for a filter.
    /// Called every frame.
    pub(crate) fn pump_tasks(&mut self, cx: &mut Cx) {
        self.tasks.clicked_this_frame = self.tasks.take_run_selection(cx).is_some();
        let filter = cx.read(&self.tasks.filter, |i| i.text.clone());
        if filter != self.tasks.filter_seen {
            self.tasks.filter_seen.clone_from(&filter);
            if !filter.is_empty() {
                let ids = Model::folder_ids(&self.tasks.model.tree(&filter));
                cx.update(&self.tasks.tree, |t, _| t.expanded.extend(ids));
            }
            cx.notify();
        }
        self.pump_snapshots(cx);
        let active_ids: Vec<u64> = self.tasks.runs.iter().map(|r| r.id).collect();
        let mut frames: Vec<(u64, Vec<LaunchEvent>)> = Vec::new();
        for id in active_ids {
            let Some(handle) = self.tasks.runs.iter().find(|r| r.id == id).and_then(|r| r.handle.as_ref()) else {
                continue;
            };
            let events: Vec<LaunchEvent> = handle.events.try_iter().collect();
            if !events.is_empty() {
                frames.push((id, events));
            }
        }
        for (id, events) in frames {
            let mut done = None;
            for event in events {
                match event {
                    LaunchEvent::Placed { node, why_here } => {
                        let update_model = self
                            .tasks
                            .runs
                            .iter()
                            .find(|r| r.id == id)
                            .is_some_and(|r| r.planned.is_test() && self.slot_for(&r.origin) == Some(self.active));
                        if let Some(run) = self.tasks.runs.iter_mut().find(|r| r.id == id) {
                            run.place.clone_from(&node);
                            run.why_here = why_here;
                        }
                        if update_model && let Some(node) = node {
                            self.tasks.model.place = Some(node);
                        }
                    }
                    LaunchEvent::Output(bytes) => self.on_output(id, &bytes),
                    LaunchEvent::Done(report) => {
                        done = Some(report);
                        break;
                    }
                }
            }
            if let Some(report) = done {
                self.finish_run(cx, id, report);
            }
        }
        if !self.tasks.queue.is_empty() {
            self.pump_queue(cx);
        } else {
            self.sync_queue_notice();
        }
        self.tasks.place_run_selection(cx);
        self.tasks.clicked_this_frame = false;
        if self.tasks.runs.is_empty() {
            return;
        }
        // Asking the group may have to dial a device that slept: the status bar says so once.
        if self.tasks.runs.iter().any(|r| r.handle.is_some() && r.place.is_none()) {
            self.say_connecting_once("task");
        }
        cx.request_frame_at(cx.now() + 0.05);
        cx.notify();
    }

    fn on_output(&mut self, run_id: u64, bytes: &[u8]) {
        let items = match self.tasks.runs.iter_mut().find(|r| r.id == run_id) {
            Some(run) => run.stream.push(bytes),
            None => return,
        };
        self.on_items(run_id, items);
    }

    fn on_items(&mut self, run_id: u64, items: Vec<Item>) {
        let in_active = self
            .tasks
            .runs
            .iter()
            .find(|r| r.id == run_id)
            .is_some_and(|r| self.slot_for(&r.origin) == Some(self.active));
        let Some(run) = self.tasks.runs.iter_mut().find(|r| r.id == run_id) else { return };
        let place = run.place.clone();
        let is_rust = matches!(run.planned.what, What::Rust(_));
        let is_scenarios = matches!(run.planned.what, What::Scenarios(_));
        for item in items {
            match item {
                Item::Text(bytes) => {
                    run.grid.borrow_mut().feed(&bytes);
                    if is_rust || is_scenarios {
                        for &b in &bytes {
                            if b == b'\n' {
                                run.line.push(b'\n');
                                let line = String::from_utf8_lossy(&run.line).into_owned();
                                run.line.clear();
                                feed_test_line(
                                    &mut self.tasks.model,
                                    run,
                                    run_id,
                                    in_active,
                                    place.as_deref(),
                                    is_rust,
                                    is_scenarios,
                                    &line,
                                );
                            } else {
                                if run.line.last() == Some(&b'\r') {
                                    run.line.clear();
                                }
                                if b == b'\r' || run.line.len() < LINE_LIMIT {
                                    run.line.push(b);
                                }
                            }
                        }
                    }
                }
                Item::Test(event) => {
                    if is_rust {
                        if in_active {
                            self.tasks.model.apply_for_run(run_id, &event, place.as_deref(), &run.suite);
                        } else {
                            self.tasks.model.apply_for_background_run(run_id, &event);
                        }
                    }
                }
                Item::Diagnostic(d) => {
                    if run.planned.diagnostics
                        && let Some(p) = problem_of(&d, &run.planned.name)
                        && !run.problems.contains(&p)
                    {
                        run.problems.push(p);
                    }
                }
            }
        }
    }

    fn finish_run(&mut self, cx: &mut Cx, run_id: u64, report: RunReport) {
        let Some(pos) = self.tasks.runs.iter().position(|r| r.id == run_id) else { return };
        let in_active = self.slot_for(&self.tasks.runs[pos].origin) == Some(self.active);
        let was_shown = self.tasks.shown_run() == Some(run_id);
        let follow_plan = !self.tasks.clicked_this_frame && was_shown;
        // Whatever the stream still held, any unfinished line without '\n', and the last scenario.
        let rest = self.tasks.runs[pos].stream.finish();
        self.on_items(run_id, rest);
        let trailing = {
            let run = &mut self.tasks.runs[pos];
            let is_rust = matches!(run.planned.what, What::Rust(_));
            let is_scenarios = matches!(run.planned.what, What::Scenarios(_));
            let place = run.place.clone();
            if (is_rust || is_scenarios) && !run.line.is_empty() {
                let mut tail = std::mem::take(&mut run.line);
                if tail.last() == Some(&b'\r') {
                    tail.pop();
                }
                if !tail.is_empty() {
                    let line = String::from_utf8_lossy(&tail).into_owned();
                    feed_test_line(
                        &mut self.tasks.model,
                        run,
                        run_id,
                        in_active,
                        place.as_deref(),
                        is_rust,
                        is_scenarios,
                        &line,
                    );
                }
            }
            run.cucumber.finish().map(|s| (s, place))
        };
        if let Some((s, place)) = trailing {
            apply_scenario(&mut self.tasks.model, run_id, &s, place.as_deref(), in_active);
        }
        let mut run = self.tasks.runs.remove(pos);
        let is_test = run.planned.is_test();
        let node = report.node.clone().or_else(|| run.place.clone());
        if in_active && is_test {
            self.tasks.model.elapsed_ms = Some(report.elapsed_ms);
            if node.is_some() {
                self.tasks.model.place.clone_from(&node);
            }
        }
        if !report.why_here.is_empty() {
            run.why_here.clone_from(&report.why_here);
        }
        let why_here = std::mem::take(&mut run.why_here);
        // Tests that were running when this run ended did not finish; another run's stay running.
        self.tasks.model.settle_running_for(run_id);
        if run.planned.diagnostics {
            if self.slot_for(&run.origin).is_some() {
                self.tasks.set_diagnostics(&run.origin.root, &run.planned.name, std::mem::take(&mut run.problems));
            } else {
                self.tasks.retain_diagnostics_for_slots(&self.slots);
            }
            self.refresh_problems(cx);
        }
        let outcome = Outcome {
            name: run.planned.name.clone(),
            exit_code: report.exit_code,
            cancelled: report.cancelled || run.stop_asked,
            elapsed_ms: report.elapsed_ms,
            node: node.clone(),
            error: report.error.clone(),
        };
        let phase = if outcome.error.is_some() {
            RunPhase::NotRun
        } else if outcome.cancelled {
            RunPhase::Stopped
        } else if outcome.exit_code == 0 {
            RunPhase::Passed
        } else {
            RunPhase::Failed
        };
        let line = outcome.describe();
        run.grid.borrow_mut().feed(format!("\r\n[{line}]\r\n").as_bytes());
        self.say(line);
        if in_active && is_test {
            self.open_folders(cx);
        }
        let counts = self.tasks.model.counts_for_run(run_id);
        let ok = outcome.error.is_none() && !outcome.cancelled;
        let chain = run.chain;
        self.tasks.last = Some(outcome.clone());
        let record = RunRecord {
            id: run.id,
            name: run.planned.name.clone(),
            outcome,
            phase,
            place: node,
            why_here,
            grid: run.grid,
            back: run.back,
            elapsed_ms: report.elapsed_ms,
            counts,
        };
        self.tasks.history.push(record);
        if self.tasks.history.len() > FULL_HISTORY_GRIDS {
            let trim_up_to = self.tasks.history.len() - FULL_HISTORY_GRIDS;
            for old in &self.tasks.history[..trim_up_to] {
                old.grid.borrow_mut().retain_last_rows(COMPACT_HISTORY_ROWS);
            }
        }
        if self.tasks.history.len() > HISTORY_LIMIT {
            let excess = self.tasks.history.len() - HISTORY_LIMIT;
            for old in self.tasks.history.drain(..excess) {
                self.tasks.model.forget_run(old.id);
            }
            if let Some(id) = self.tasks.selected
                && id != NO_RUN_SELECTED
                && !self.tasks.is_active(id)
                && !self.tasks.is_waiting(id)
                && !self.tasks.history.iter().any(|r| r.id == id)
            {
                self.tasks.selected = self.tasks.history.last().map(|r| r.id);
            }
        }
        // A non-zero exit code continues the plan; only a launch error or Stop drops the rest,
        // while independent queued tasks still run.
        if !ok && let Some(c) = chain {
            self.tasks.queue.retain(|q| q.chain != Some(c));
            if let Some(sel) = self.tasks.selected
                && sel != NO_RUN_SELECTED
                && !self.tasks.is_active(sel)
                && !self.tasks.is_waiting(sel)
                && !self.tasks.history.iter().any(|r| r.id == sel)
            {
                self.tasks.selected = Some(run_id);
            }
        }
        let next_in_plan = if follow_plan && ok && chain.is_some() {
            self.tasks.queue.iter().find(|q| q.waits_for == Some(run_id)).map(|q| q.id)
        } else {
            None
        };
        if self.tasks.runs.iter().all(|r| r.place.is_some()) {
            self.connecting_over("task");
        }
        self.pump_queue(cx);
        if let Some(next_id) = next_in_plan
            && (self.tasks.is_active(next_id)
                || self.tasks.is_waiting(next_id)
                || self.tasks.history.iter().any(|r| r.id == next_id))
        {
            self.tasks.selected = Some(next_id);
        }
        if self.tasks.selected == Some(NO_RUN_SELECTED) && self.tasks.runs.is_empty() && self.tasks.queue.is_empty() {
            // Nothing is left that a second Stop could hit, so the view may show the last run again.
            self.tasks.selected = None;
        }
        if was_shown && self.tasks.shown_run() == Some(run_id) {
            self.tasks.just_ended_shown = Some(run_id);
        }
        cx.notify();
    }

    // ---- the test explorer ----

    /// Finds the tests and scenarios of the project in its files. Results already known stay.
    pub(crate) fn tests_discover(&mut self, cx: &mut Cx) {
        self.tasks_load(cx, false);
        let Some(slot) = self.slots.get(self.active) else { return };
        let Some(live) = slot.live.as_ref() else { return };
        let features = self.tasks.file.tests.features.clone();
        let mut found = 0usize;
        let mut scanned = 0usize;
        for path in live.scan.files.iter().take(20_000) {
            let is_rust = path.ends_with(".rs") && !path.starts_with("target/");
            let is_feature = path.ends_with(".feature") && (features.is_empty() || path.starts_with(&features));
            if !is_rust && !is_feature {
                continue;
            }
            let Ok(bytes) = slot.ws.read(Path::new(path)) else { continue };
            if bytes.len() > 512 * 1024 {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            scanned += 1;
            if is_rust {
                for t in sources::scan_rust(path, &text) {
                    self.tasks.model.add_defined(
                        &t.id,
                        &t.suite,
                        Location { path: path.clone(), line: t.line, column: 1 },
                    );
                    found += 1;
                }
            } else if let Some(f) = sources::parse_feature(&text) {
                let suite = format!("{} ({})", f.name, path.rsplit('/').next().unwrap_or(path));
                for s in &f.scenarios {
                    if s.tags.iter().chain(&f.tags).any(|t| t == "pending") {
                        continue;
                    }
                    let steps = s
                        .steps
                        .iter()
                        .map(|st| StepRow {
                            text: format!("{} {}", st.keyword, st.text),
                            line: st.line,
                            status: Status::NotRun,
                        })
                        .collect();
                    self.tasks.model.add_scenario(
                        &suite,
                        &s.name,
                        Location { path: path.clone(), line: s.line, column: 1 },
                        steps,
                    );
                    found += 1;
                }
            }
        }
        self.say(format!("Test explorer: {found} tests and scenarios in {scanned} files"));
        self.open_folders(cx);
        cx.notify();
    }

    /// Opens the folders (suites and modules) of a small tree, so the results are in view.
    fn open_folders(&mut self, cx: &mut Cx) {
        if self.tasks.model.cases().len() > 150 {
            return;
        }
        let ids: Vec<String> =
            Model::folder_ids(&self.tasks.model.tree("")).into_iter().filter(|id| id.starts_with("d:")).collect();
        cx.update(&self.tasks.tree, |t, _| t.expanded.extend(ids));
    }

    /// The test or scenario the caret is in, from the active buffer.
    fn test_at_caret(&mut self, cx: &mut Cx) -> Option<(Kind, String)> {
        let id = self.active_buffer_id(cx)?;
        let editor = self.live()?.buffer(&id)?.editor;
        let (text, line) = cx.read(&editor, |e| {
            let rope = e.doc.rope();
            (rope.to_string(), rope.char_to_line(e.doc.selections().primary().head) + 1)
        });
        if id.ends_with(".rs") {
            let tests = sources::scan_rust(&id, &text);
            let t = tests.iter().rev().find(|t| t.line <= line)?;
            return Some((Kind::Rust, t.id.clone()));
        }
        if id.ends_with(".feature") {
            let f = sources::parse_feature(&text)?;
            let s = f.scenarios.iter().rev().find(|s| s.line <= line)?;
            return Some((Kind::Scenario, Model::scenario_id(&id, &s.name)));
        }
        None
    }

    /// The ids behind the selected tree node: one test, or everything in a folder.
    fn selected_ids(&mut self, cx: &mut Cx) -> Option<(Kind, Vec<String>)> {
        let node = cx.read(&self.tasks.tree, |t| t.selected.clone())?;
        let model = &self.tasks.model;
        if let Some(rest) = node.strip_prefix("t:").or_else(|| node.strip_prefix("s:")) {
            let i: usize = rest.split(':').next()?.parse().ok()?;
            let c = model.case(i)?;
            return Some((c.kind, vec![c.id.clone()]));
        }
        let folder = node.strip_prefix("d:")?;
        let path: Vec<&str> = folder.split('\u{1}').collect();
        let inside: Vec<&model::Case> = model
            .cases()
            .iter()
            .filter(|c| c.path.len() >= path.len() && c.path.iter().zip(&path).all(|(a, b)| a == b))
            .collect();
        let kind = inside.first()?.kind;
        Some((kind, inside.iter().filter(|c| c.kind == kind).map(|c| c.id.clone()).collect()))
    }

    /// The place a test node leads to: the failure, the definition, or a step's definition.
    fn node_target(&self, node: &str) -> Option<Location> {
        let model = &self.tasks.model;
        if let Some(rest) = node.strip_prefix("s:") {
            let mut parts = rest.split(':');
            let (i, k): (usize, usize) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
            let case = model.case(i)?;
            let step = case.steps.get(k)?;
            let feature = case.defined.as_ref()?;
            // The text of the step without its keyword.
            let text = step.text.split_once(' ').map_or(step.text.as_str(), |(_, t)| t);
            if let Some(def) = self.find_step_definition(text) {
                return Some(def);
            }
            return Some(Location { path: feature.path.clone(), line: step.line, column: 1 });
        }
        let i: usize = node.strip_prefix("t:")?.parse().ok()?;
        model.case(i)?.target().cloned()
    }

    /// Looks for the step in the Rust files under `tests/` of the workspace.
    fn find_step_definition(&self, text: &str) -> Option<Location> {
        let slot = self.slots.get(self.active)?;
        let live = slot.live.as_ref()?;
        for path in
            live.scan.files.iter().filter(|p| p.ends_with(".rs") && (p.contains("tests/") || p.contains("step")))
        {
            let Ok(bytes) = slot.ws.read(Path::new(path)) else { continue };
            if let Some(line) = sources::find_step_definition(text, &String::from_utf8_lossy(&bytes)) {
                return Some(Location { path: path.clone(), line, column: 1 });
            }
        }
        None
    }

    pub(crate) fn open_test_node(&mut self, cx: &mut Cx, node: &str) {
        if let Some(at) = self.node_target(node) {
            self.open_at(cx, &at.path, at.line.saturating_sub(1), at.column.saturating_sub(1));
        }
    }

    fn import_junit(&mut self, cx: &mut Cx) {
        let path = cx.read(&self.tasks.junit, |i| i.text.trim().to_owned());
        if path.is_empty() {
            self.tasks.notice =
                Some("Type the path of a JUnit XML file (relative to the project) and press Enter.".into());
            return;
        }
        let Some(slot) = self.slots.get(self.active) else { return };
        let bytes = match slot.ws.read(Path::new(&path)) {
            Ok(b) => b,
            Err(e) => {
                self.tasks.notice = Some(format!("{path}: {e}"));
                return;
            }
        };
        match parse_junit(&String::from_utf8_lossy(&bytes)) {
            Ok(events) => {
                let n = events.len();
                self.tasks.model.import(&events, &format!("junit: {path}"));
                self.open_folders(cx);
                self.tasks.notice = Some(format!("Imported {path} ({n} events). Results from a file are read only."));
            }
            Err(e) => self.tasks.notice = Some(format!("{path}: {e}")),
        }
    }
}

#[allow(clippy::too_many_arguments, reason = "applies one parsed text line to either rust or gherkin state")]
fn feed_test_line(
    model: &mut Model,
    run: &mut ActiveRun,
    run_id: u64,
    in_active: bool,
    place: Option<&str>,
    is_rust: bool,
    is_scenarios: bool,
    line: &str,
) {
    if is_rust {
        if let Some(suite) = Model::suite_of_line(line) {
            run.suite = suite;
        }
        if in_active {
            model.note_text(line);
        }
    } else if is_scenarios && let Some(s) = run.cucumber.push_line(line) {
        apply_scenario(model, run_id, &s, place, in_active);
    }
}

fn apply_scenario(model: &mut Model, run_id: u64, s: &cucumber::ScenarioResult, place: Option<&str>, in_active: bool) {
    if in_active {
        // The case whose scenario name matches; the feature file is not in the output.
        let id = model
            .cases()
            .iter()
            .find(|c| {
                c.kind == Kind::Scenario
                    && c.leaf == s.name
                    && c.path.first().is_some_and(|p| p.starts_with(&s.feature))
            })
            .map(|c| c.id.clone());
        if let Some(id) = id {
            model.apply_scenario_for_run(run_id, &id, s.status, &s.output, place, &s.steps);
            return;
        }
    }
    model.apply_background_scenario_for_run(run_id, &s.feature, &s.name, s.status);
}

/// Escapes the characters of a regular expression.
pub(crate) fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first project the explorer has to read is this repository.
    #[test]
    fn this_repository_is_read_by_its_own_explorer() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let text = std::fs::read_to_string(root.join(".taco/tasks.toml")).expect("the repository's tasks file");
        let (file, problems) = config::parse(&text);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(file.tests.features, "tests/features");
        let command = file.tests.gherkin_command(Some("^Open$"), None).expect("a Gherkin runner");
        assert_eq!(command.program, "cargo");
        assert!(command.args.iter().any(|a| a == "taco-acceptance"), "{:?}", command.args);

        let mut scenarios = 0;
        let mut declared = 0;
        for entry in std::fs::read_dir(root.join("tests/features")).expect("the features").flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "feature") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("a feature");
            declared += text.lines().filter(|l| l.trim_start().starts_with("Scenario:")).count();
            let feature = sources::parse_feature(&text).unwrap_or_else(|| panic!("{} has no Feature:", path.display()));
            for s in &feature.scenarios {
                assert!(!s.steps.is_empty(), "{}: {} has no steps", path.display(), s.name);
                scenarios += 1;
            }
        }
        assert_eq!(scenarios, declared, "every scenario of every feature is read");
        assert!(scenarios > 40, "{scenarios} scenarios");

        let model_rs = std::fs::read_to_string(root.join("crates/taco-app/src/tasks/model.rs")).expect("a source file");
        let tests = sources::scan_rust("crates/taco-app/src/tasks/model.rs", &model_rs);
        assert!(
            tests
                .iter()
                .any(|t| t.id == "tasks::model::tests::the_filter_keeps_matching_tests_and_the_folders_above_them"),
            "{:?}",
            tests.iter().map(|t| &t.id).collect::<Vec<_>>()
        );
    }

    #[test]
    fn scenario_names_are_escaped_for_the_name_filter() {
        assert_eq!(regex_escape("Open a (big) file: a.rs"), "Open a \\(big\\) file: a\\.rs");
        assert_eq!(regex_escape("plain"), "plain");
    }

    #[test]
    fn the_outcome_reads_as_a_sentence() {
        let mut o = Outcome {
            name: "cargo test".into(),
            exit_code: 101,
            cancelled: false,
            elapsed_ms: 3200,
            node: Some("desk".into()),
            error: None,
        };
        assert_eq!(o.describe(), "cargo test: exit code 101 after 3.2 s on desk");
        o.cancelled = true;
        assert!(o.describe().contains("stopped (interrupted)"));
        o.error = Some("no node ran the task".into());
        assert_eq!(o.describe(), "cargo test: not run: no node ran the task");
    }

    mod queue {
        use super::*;
        use crate::app::{HostPaths, WorkspaceSpec};
        use std::path::PathBuf;
        use std::sync::Mutex;
        use taco_exec::testevents::TestEvent;

        #[derive(Default)]
        struct FakeState {
            started: Vec<String>,
            specs: Vec<LaunchSpec>,
            events: Vec<(String, std::sync::mpsc::Sender<LaunchEvent>)>,
            cancels: Vec<String>,
        }

        impl FakeState {
            fn send(&self, name: &str, event: LaunchEvent) {
                let (_, tx) = self.events.iter().rev().find(|(n, _)| n == name).expect("the task started");
                let _ = tx.send(event);
            }

            fn finish(&self, name: &str, exit_code: i32, cancelled: bool) {
                self.send(
                    name,
                    LaunchEvent::Done(RunReport {
                        exit_code,
                        cancelled,
                        elapsed_ms: 1250,
                        node: Some("desktop".into()),
                        why_here: "fake launcher".into(),
                        error: None,
                    }),
                );
            }
        }

        struct FakeLauncher {
            state: Arc<Mutex<FakeState>>,
        }

        impl TaskLauncher for FakeLauncher {
            fn place(&self) -> String {
                "desktop".into()
            }

            fn needs_snapshot(&self) -> bool {
                false
            }

            fn launch(&self, spec: LaunchSpec) -> std::io::Result<LaunchHandle> {
                let name = spec.command.args.first().cloned().expect("the task name is its first argument");
                let (tx, rx) = std::sync::mpsc::channel();
                let state = self.state.clone();
                let cancel_name = name.clone();
                let cancel = Arc::new(move || {
                    state.lock().unwrap().cancels.push(cancel_name.clone());
                });
                let mut state = self.state.lock().unwrap();
                state.started.push(name.clone());
                state.specs.push(spec);
                state.events.push((name, tx));
                Ok(LaunchHandle::new(rx, cancel))
            }
        }

        struct TempProject(PathBuf);

        impl TempProject {
            fn new(tag: &str) -> Self {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let dir = std::env::temp_dir().join(format!("taco-tasks-queue-{tag}-{}-{n}", std::process::id()));
                std::fs::create_dir_all(&dir).unwrap();
                TempProject(dir)
            }
        }

        impl Drop for TempProject {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn planned(name: &str, what: What) -> Planned {
            Planned {
                name: name.to_owned(),
                kind: WorkKind::Build,
                command: Command::new("fake", &[name]),
                pin: None,
                what,
                diagnostics: false,
            }
        }

        fn app_with_fake(tag: &str) -> (taco_ui::Ui, App, Arc<Mutex<FakeState>>, TempProject) {
            let project = TempProject::new(tag);
            let (ui, mut app) =
                crate::new_app(false, vec![WorkspaceSpec::local(&project.0).unwrap()], HostPaths::default());
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(FakeLauncher { state: state.clone() }));
            (ui, app, state, project)
        }

        fn tasks_plan(names: &[&str]) -> Vec<Planned> {
            names.iter().map(|n| planned(n, What::Task)).collect()
        }

        #[test]
        fn queue_runs_up_to_the_limit_and_starts_the_next_when_one_ends() {
            let (mut ui, mut app, state, _project) = app_with_fake("limit");
            for name in ["t0", "t1", "t2", "t3", "t4", "t5"] {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[name])));
            }
            {
                let s = state.lock().unwrap();
                assert_eq!(s.started, ["t0", "t1", "t2", "t3"], "only the limit starts at once");
            }
            assert_eq!(app.tasks.active_count(), 4);
            assert_eq!(app.tasks.queued_count(), 2);
            assert!(app.tasks.notice.as_deref().is_some_and(|n| n.contains("queue")), "{:?}", app.tasks.notice);

            state.lock().unwrap().finish("t0", 0, false);
            app.pump_tasks(&mut ui.cx);
            {
                let s = state.lock().unwrap();
                assert_eq!(s.started, ["t0", "t1", "t2", "t3", "t4"], "the next queued task took the free slot");
            }
            assert_eq!(app.tasks.active_count(), 4);
            assert_eq!(app.tasks.queued_count(), 1);

            state.lock().unwrap().finish("t1", 0, false);
            app.pump_tasks(&mut ui.cx);
            assert_eq!(state.lock().unwrap().started, ["t0", "t1", "t2", "t3", "t4", "t5"]);
            assert_eq!(app.tasks.active_count(), 4);
            assert_eq!(app.tasks.queued_count(), 0);
            for name in ["t2", "t3", "t4", "t5"] {
                state.lock().unwrap().finish(name, 0, false);
                app.pump_tasks(&mut ui.cx);
            }
            assert_eq!(app.tasks.active_count(), 0);
            assert_eq!(app.tasks.queued_count(), 0);
        }

        #[test]
        fn settling_one_run_updates_its_own_status_and_counters() {
            let (mut ui, mut app, state, _project) = app_with_fake("counts");
            let at = Location { path: "src/lib.rs".into(), line: 1, column: 1 };
            app.tasks.model.add_defined("a", "tests", at.clone());
            app.tasks.model.add_defined("b", "tests", at);
            assert!(app.submit_plan(&mut ui.cx, vec![planned("run-a", What::Rust(Some(vec!["a".into()])))]));
            assert!(app.submit_plan(&mut ui.cx, vec![planned("run-b", What::Rust(Some(vec!["b".into()])))]));
            let id_a = app.tasks.runs.iter().find(|r| r.planned.name == "run-a").unwrap().id;
            let id_b = app.tasks.runs.iter().find(|r| r.planned.name == "run-b").unwrap().id;
            app.tasks.model.apply_for_run(id_a, &TestEvent::Started { name: "a".into() }, Some("desktop"), "tests");
            app.tasks.model.apply_for_run(id_b, &TestEvent::Started { name: "b".into() }, Some("desktop"), "tests");
            let (ca, cb) = (app.tasks.model.counts_for_run(id_a), app.tasks.model.counts_for_run(id_b));
            assert_eq!((ca.running, cb.running), (1, 1));
            app.tasks.model.apply_for_run(
                id_b,
                &TestEvent::Finished {
                    name: "b".into(),
                    status: taco_exec::testevents::TestStatus::Passed,
                    seconds: Some(0.25),
                    detail: None,
                },
                Some("desktop"),
                "tests",
            );
            state.lock().unwrap().finish("run-b", 0, false);
            app.pump_tasks(&mut ui.cx);
            let b_record = app.tasks.history.iter().find(|r| r.name == "run-b").expect("run-b ended");
            assert_eq!(b_record.counts.passed, 1);
            assert_eq!(b_record.counts.running, 0);
            let ca = app.tasks.model.counts_for_run(id_a);
            assert_eq!(ca.running, 1, "run-a is still running after run-b ended");
            assert_eq!(app.tasks.model.counts_for_run(id_b).passed, 1);

            state.lock().unwrap().finish("run-a", 101, false);
            app.pump_tasks(&mut ui.cx);
            let a_record = app.tasks.history.iter().find(|r| r.name == "run-a").expect("run-a ended");
            assert_eq!(a_record.counts.running, 0, "the end of run-a settles only its own running test");
            assert_eq!(a_record.counts.not_run, 1);
            assert_eq!(app.tasks.model.counts_for_run(id_a).running, 0);
            assert_eq!(app.tasks.model.counts_for_run(id_b).passed, 1);
        }

        #[test]
        fn a_missing_launcher_keeps_the_queue_for_when_a_launcher_returns() {
            let (mut ui, mut app, state, _project) = app_with_fake("missing");
            for name in ["t0", "t1", "t2", "t3", "t4", "t5"] {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[name])));
            }
            assert_eq!(app.tasks.active_count(), 4);
            assert_eq!(app.tasks.queued_count(), 2);

            app.tasks.launcher = None;
            app.tasks.can_run_locally = false;
            state.lock().unwrap().finish("t0", 0, false);
            app.pump_tasks(&mut ui.cx);
            assert_eq!(state.lock().unwrap().started, ["t0", "t1", "t2", "t3"], "nothing started without a launcher");
            assert_eq!(app.tasks.queued_count(), 2, "the missing launcher did not lose the queue");
            assert_eq!(app.tasks.active_count(), 3);
            assert!(
                app.tasks.notice.as_deref().is_some_and(|n| n.contains("cannot run tasks")),
                "{:?}",
                app.tasks.notice
            );

            assert!(!app.submit_plan(&mut ui.cx, tasks_plan(&["t6"])));
            assert_eq!(app.tasks.queued_count(), 2, "a rejected submission left the queue alone");

            app.set_task_launcher(Arc::new(FakeLauncher { state: state.clone() }));
            app.pump_queue(&mut ui.cx);
            assert_eq!(state.lock().unwrap().started, ["t0", "t1", "t2", "t3", "t4"]);
            assert_eq!(app.tasks.active_count(), 4);
            assert_eq!(app.tasks.queued_count(), 1);
            state.lock().unwrap().finish("t4", 0, false);
            app.pump_tasks(&mut ui.cx);
            assert_eq!(state.lock().unwrap().started.last().map(String::as_str), Some("t5"));
            assert_eq!(app.tasks.queued_count(), 0);
        }

        #[test]
        fn a_full_queue_is_refused_with_a_notice() {
            let (mut ui, mut app, _state, _project) = app_with_fake("full");
            for name in ["t0", "t1", "t2", "t3"] {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[name])));
            }
            for i in 0..MAX_QUEUED {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[&format!("q{i}")])));
            }
            assert_eq!(app.tasks.queued_count(), MAX_QUEUED);
            assert!(!app.submit_plan(&mut ui.cx, tasks_plan(&["overflow"])));
            assert_eq!(app.tasks.queued_count(), MAX_QUEUED, "a refused task did not change the queue");
            assert!(app.tasks.notice.as_deref().is_some_and(|n| n.contains("queue is full")), "{:?}", app.tasks.notice);
        }

        fn frames(ui: &mut taco_ui::Ui, app: &mut App, now: &mut f64, n: usize) {
            let mut platform = taco_platform::headless::HeadlessPlatform::default();
            for _ in 0..n {
                *now += 0.25;
                ui.set_time(*now);
                app.service(&mut ui.cx, &mut platform);
                ui.frame(*now, &mut |cx| app.view(cx));
            }
        }

        #[test]
        fn the_list_of_runs_scrolls_and_leaves_room_for_the_output() {
            let (mut ui, mut app, state, _project) = app_with_fake("list");
            let mut now = 0.0;
            ui.set_viewport(1000.0, 640.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));
            let names: Vec<String> = (0..12).map(|i| format!("t{i}")).collect();
            for name in &names {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[name])));
                frames(&mut ui, &mut app, &mut now, 1);
                state.lock().unwrap().finish(name, 0, false);
                frames(&mut ui, &mut app, &mut now, 2);
            }
            let list = taco_ui::Id::new("task-runs");
            let panel = ui.rect_of(Panel::Tasks.element()).expect("the panel is open");
            let rows = ui.rect_of(list).expect("the list of runs is shown");
            let output = ui.rect_of(taco_ui::Id::new("task-output")).expect("the output is shown");
            assert!(rows.h <= panel.h / 3.0 + 48.0, "the list takes {} of {}", rows.h, panel.h);
            assert!(output.h >= 48.0 && output.y >= rows.y + rows.h, "the output keeps {output:?} under {rows:?}");
            assert!(output.y + output.h <= panel.y + panel.h + 0.5, "the output ends inside the panel");

            let shown = |app: &App| {
                let id = app.tasks.shown_run().unwrap();
                app.tasks.history.iter().find(|r| r.id == id).unwrap().name.clone()
            };
            assert_eq!(shown(&app), "t11", "the latest run is in view");
            // The keys reach every run, also the ones that did not fit, and show their output.
            ui.set_focus(Some(list));
            let key = |ui: &mut taco_ui::Ui, app: &mut App, now: &mut f64, k: &str| {
                ui.key_down(&taco_ui::Keystroke::parse(k).unwrap(), None);
                frames(ui, app, now, 2);
            };
            key(&mut ui, &mut app, &mut now, "down");
            assert_eq!(shown(&app), "t10");
            key(&mut ui, &mut app, &mut now, "end");
            assert_eq!(shown(&app), "t0");
            let last = ui.rect_of(list.with(11usize)).expect("the oldest run was scrolled into view");
            assert!(last.y >= rows.y - 0.5 && last.y + last.h <= rows.y + rows.h + 0.5, "{last:?} in {rows:?}");
            // One click is enough.
            ui.pointer_down(last.x + 40.0, last.y - 4.0, taco_ui::Button::Primary, Default::default(), false);
            ui.pointer_up(last.x + 40.0, last.y - 4.0, taco_ui::Button::Primary, Default::default(), false);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(shown(&app), "t1");

            // A new run is shown, and the row selected by hand does not stay behind.
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["next"])));
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(app.tasks.runs[0].id, app.tasks.shown_run().unwrap());
            assert_eq!(ui.cx.read(&app.tasks.run_list, |l| l.selected), Some(0));
        }

        #[test]
        fn stopping_the_selected_run_leaves_other_runs_and_the_queue() {
            let (mut ui, mut app, state, _project) = app_with_fake("stop");
            for name in ["t0", "t1", "t2", "t3", "t4"] {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[name])));
            }
            let id0 = app.tasks.runs.iter().find(|r| r.planned.name == "t0").unwrap().id;
            app.tasks.selected = Some(id0);
            app.handle_tasks(&mut ui.cx, TaskMsg::Stop);
            assert_eq!(state.lock().unwrap().cancels, ["t0"], "Ctrl+C reaches the selected run");
            assert!(app.tasks.runs.iter().find(|r| r.id == id0).unwrap().stop_asked);
            assert_eq!(app.tasks.active_count(), 4);
            assert_eq!(app.tasks.queued_count(), 1);
        }

        #[test]
        fn queued_runs_stay_with_their_workspace_and_end_if_it_closed() {
            let proj_a = TempProject::new("ws-a");
            let proj_b = TempProject::new("ws-b");
            let specs = vec![WorkspaceSpec::local(&proj_a.0).unwrap(), WorkspaceSpec::local(&proj_b.0).unwrap()];
            let (mut ui, mut app) = crate::new_app(false, specs, HostPaths::default());
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(FakeLauncher { state: state.clone() }));
            let name_a = app.slots[0].name.clone();

            for name in ["t0", "t1", "t2", "t3", "queued-a", "closed-a"] {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[name])));
            }
            // Switch to the second workspace and reorder the slots before a slot frees.
            app.switch_workspace(&mut ui.cx, 1);
            app.slots.swap(0, 1);
            app.active = 0;
            assert_eq!(app.slots[app.active].root.as_deref(), Some(proj_b.0.as_path()));

            state.lock().unwrap().finish("t0", 0, false);
            app.pump_tasks(&mut ui.cx);
            {
                let s = state.lock().unwrap();
                let spec = s.specs.iter().find(|sp| sp.command.args == ["queued-a"]).expect("queued-a launched");
                assert_eq!(spec.root, proj_a.0, "queued run launches in the workspace it was submitted from");
                assert_eq!(spec.project, name_a, "queued run keeps its original project name");
            }

            // Close workspace A (now at index 1) while workspace B stays open, then free another slot.
            app.switch_workspace(&mut ui.cx, 1);
            app.remove_folder_from_workspace(&mut ui.cx, 0);
            assert_eq!(app.slots.len(), 1);
            assert_eq!(app.slots[app.active].root.as_deref(), Some(proj_b.0.as_path()));

            state.lock().unwrap().finish("t1", 0, false);
            app.pump_tasks(&mut ui.cx);
            assert!(
                !state.lock().unwrap().started.iter().any(|n| n == "closed-a"),
                "a run whose workspace was closed must not start in another workspace"
            );
            let ended = app.tasks.history.iter().find(|r| r.name == "closed-a").expect("closed-a ended");
            assert_eq!(ended.phase, RunPhase::NotRun);
            assert!(ended.outcome.error.as_deref().is_some_and(|e| e.contains("closed")), "{:?}", ended.outcome.error);
        }

        #[test]
        fn a_double_click_on_a_task_row_starts_it_once_and_a_later_click_starts_it_again() {
            let (mut ui, mut app, state, project) = app_with_fake("dblclick");
            std::fs::create_dir_all(project.0.join(".taco")).unwrap();
            std::fs::write(
                project.0.join(".taco/tasks.toml"),
                "[[task]]\nname = \"build\"\ncommand = \"fake build\"\n",
            )
            .unwrap();
            app.tasks_load(&ui.cx, true);
            let mut now = 0.0;
            ui.set_viewport(1000.0, 640.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));
            frames(&mut ui, &mut app, &mut now, 2);

            let row = ui.rect_of(taco_ui::Id::new("task-run").with("build")).expect("the task row is shown");
            let (x, y) = (row.x + 24.0, row.y + 8.0);
            // A double click: two primary presses and releases within 0.4 s.
            ui.pointer_down(x, y, taco_ui::Button::Primary, Default::default(), false);
            ui.pointer_up(x, y, taco_ui::Button::Primary, Default::default(), false);
            now += 0.05;
            ui.set_time(now);
            ui.pointer_down(x, y, taco_ui::Button::Primary, Default::default(), false);
            ui.pointer_up(x, y, taco_ui::Button::Primary, Default::default(), false);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(state.lock().unwrap().started, ["build"], "a double click starts the task once");

            // A second single click after the double-click window starts it again on purpose.
            frames(&mut ui, &mut app, &mut now, 3);
            ui.pointer_down(x, y, taco_ui::Button::Primary, Default::default(), false);
            ui.pointer_up(x, y, taco_ui::Button::Primary, Default::default(), false);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(state.lock().unwrap().started, ["build", "build"], "a later single click starts it again");

            // A double tap through touch events also starts it once.
            frames(&mut ui, &mut app, &mut now, 3);
            ui.touch(taco_ui::Touch { id: 1, phase: taco_ui::TouchPhase::Start, x, y });
            ui.touch(taco_ui::Touch { id: 1, phase: taco_ui::TouchPhase::End, x, y });
            now += 0.05;
            ui.set_time(now);
            ui.touch(taco_ui::Touch { id: 2, phase: taco_ui::TouchPhase::Start, x, y });
            ui.touch(taco_ui::Touch { id: 2, phase: taco_ui::TouchPhase::End, x, y });
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(state.lock().unwrap().started.len(), 3, "a double tap starts the task once");
        }

        #[test]
        fn stop_and_ctrl_c_on_an_ended_run_do_not_cancel_another_running_task() {
            let (mut ui, mut app, state, _project) = app_with_fake("stop-ended");
            let mut now = 0.0;
            ui.set_viewport(1000.0, 640.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["running"])));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["done"])));
            state.lock().unwrap().finish("done", 0, false);
            frames(&mut ui, &mut app, &mut now, 2);

            let done_id = app.tasks.history.iter().find(|r| r.name == "done").unwrap().id;
            app.tasks.selected = Some(done_id);
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(
                ui.rect_of(taco_ui::Id::new("task-stop")).is_none(),
                "the Stop button is hidden while an ended run is in view"
            );

            app.handle_tasks(&mut ui.cx, TaskMsg::Stop);
            ui.set_focus(Some(taco_ui::Id::new("task-output")));
            ui.key_down(&taco_ui::Keystroke::parse("ctrl-c").unwrap(), None);
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(
                state.lock().unwrap().cancels.is_empty(),
                "neither Stop nor Ctrl+C on an ended run cancels another active task"
            );
            assert_eq!(app.tasks.active_count(), 1);

            // When nothing is selected, the fallback to the latest active run still applies.
            app.tasks.selected = None;
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(ui.rect_of(taco_ui::Id::new("task-stop")).is_some());
            app.handle_tasks(&mut ui.cx, TaskMsg::Stop);
            assert_eq!(state.lock().unwrap().cancels, ["running"]);
        }

        #[test]
        fn why_here_belongs_only_to_the_run_whose_output_is_shown() {
            let (mut ui, mut app, state, _project) = app_with_fake("why-shown");
            let mut now = 0.0;
            ui.set_viewport(1000.0, 640.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["r1"])));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["r2"])));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["r3"])));
            {
                let s = state.lock().unwrap();
                s.send("r1", LaunchEvent::Placed { node: Some("node-a".into()), why_here: "r1 on node-a".into() });
                s.send(
                    "r1",
                    LaunchEvent::Done(RunReport {
                        exit_code: 0,
                        cancelled: false,
                        elapsed_ms: 100,
                        node: Some("node-a".into()),
                        why_here: "r1 on node-a".into(),
                        error: None,
                    }),
                );
                s.send("r2", LaunchEvent::Placed { node: Some("node-b".into()), why_here: "r2 on node-b".into() });
                s.send(
                    "r3",
                    LaunchEvent::Done(RunReport {
                        exit_code: -1,
                        cancelled: false,
                        elapsed_ms: 0,
                        node: None,
                        why_here: String::new(),
                        error: Some("no node".into()),
                    }),
                );
            }
            frames(&mut ui, &mut app, &mut now, 2);

            let why_in_view = |ui: &taco_ui::Ui| {
                ui.accessibility().find(taco_ui::Role::Group, "Why here").and_then(|n| n.value().map(str::to_owned))
            };
            let id_r1 = app.tasks.history.iter().find(|r| r.name == "r1").unwrap().id;
            let id_r2 = app.tasks.runs.iter().find(|r| r.planned.name == "r2").unwrap().id;
            let id_r3 = app.tasks.history.iter().find(|r| r.name == "r3").unwrap().id;

            // Ended r1 in view while r2 is active shows r1's why_here, never r2's.
            app.tasks.selected = Some(id_r1);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(why_in_view(&ui).as_deref(), Some("r1 on node-a"));

            // Active r2 in view shows r2's why_here.
            app.tasks.selected = Some(id_r2);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(why_in_view(&ui).as_deref(), Some("r2 on node-b"));

            // Finish r2 (so it was the latest run with a why_here), then view r3 which has none.
            state.lock().unwrap().send(
                "r2",
                LaunchEvent::Done(RunReport {
                    exit_code: 0,
                    cancelled: false,
                    elapsed_ms: 100,
                    node: Some("node-b".into()),
                    why_here: "r2 on node-b".into(),
                    error: None,
                }),
            );
            app.tasks.selected = Some(id_r3);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(why_in_view(&ui), None, "an ended run without why_here must not show another run's");
        }

        #[test]
        fn queued_starts_leave_the_view_alone_plans_follow_in_view_and_a_same_frame_click_wins() {
            let (mut ui, mut app, state, _project) = app_with_fake("view-follow");
            let mut now = 0.0;
            ui.set_viewport(1000.0, 640.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));
            for name in ["t0", "t1", "t2", "t3"] {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[name])));
                let latest = app.tasks.runs.last().unwrap().id;
                assert_eq!(app.tasks.shown_run(), Some(latest), "submitting a run selects it");
            }
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["t4"])));
            let id_t1 = app.tasks.runs.iter().find(|r| r.planned.name == "t1").unwrap().id;
            app.tasks.selected = Some(id_t1);
            frames(&mut ui, &mut app, &mut now, 2);

            // t0 finishes and t4 starts by itself from the queue: t1 stays in view.
            state.lock().unwrap().finish("t0", 0, false);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(state.lock().unwrap().started.last().map(String::as_str), Some("t4"));
            assert_eq!(app.tasks.shown_run(), Some(id_t1), "a queued start must not take over the view");

            for name in ["t1", "t2", "t3", "t4"] {
                state.lock().unwrap().finish(name, 0, false);
            }
            frames(&mut ui, &mut app, &mut now, 2);

            // A two-part plan follows from the first part to the second when the first was in view.
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["part1", "part2"])));
            let id_part1 = app.tasks.runs[0].id;
            assert_eq!(app.tasks.shown_run(), Some(id_part1));
            frames(&mut ui, &mut app, &mut now, 2);
            state.lock().unwrap().finish("part1", 0, false);
            frames(&mut ui, &mut app, &mut now, 2);
            let id_part2 = app.tasks.runs.iter().find(|r| r.planned.name == "part2").unwrap().id;
            assert_eq!(app.tasks.shown_run(), Some(id_part2), "the view follows to the next part of the plan");
            state.lock().unwrap().finish("part2", 0, false);
            frames(&mut ui, &mut app, &mut now, 2);

            // Clicking a row in the same frame that the plan advances must win over auto-following.
            // At 1000x640 `#task-runs` shows 2 rows (`step1` and waiting `step2`), so scroll row 2
            // (`part2`) into view before clicking it.
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["step1", "step2"])));
            frames(&mut ui, &mut app, &mut now, 2);
            let part2_row = app.tasks.run_summaries().iter().position(|r| r.id == id_part2).expect("part2 listed");
            let list_rect = ui.rect_of(taco_ui::Id::new("task-runs")).expect("run list");
            ui.scroll(list_rect.x + 12.0, list_rect.y + 12.0, 0.0, 24.0);
            frames(&mut ui, &mut app, &mut now, 1);
            let row = ui.rect_of(taco_ui::Id::new("task-runs").with(part2_row)).expect("ended part2 row");
            ui.pointer_down(row.x + 24.0, row.y + 4.0, taco_ui::Button::Primary, Default::default(), false);
            ui.pointer_up(row.x + 24.0, row.y + 4.0, taco_ui::Button::Primary, Default::default(), false);
            state.lock().unwrap().finish("step1", 0, false);
            frames(&mut ui, &mut app, &mut now, 1);
            assert!(app.tasks.runs.iter().any(|r| r.planned.name == "step2"));
            assert_eq!(app.tasks.shown_run(), Some(id_part2), "the row clicked in the same frame wins");
        }

        #[test]
        fn test_counts_stay_with_their_run_after_rerun_failed_takes_a_case_over() {
            let (mut ui, mut app, state, _project) = app_with_fake("rerun-counts");
            let at = Location { path: "src/lib.rs".into(), line: 1, column: 1 };
            app.tasks.model.add_defined("ok", "tests", at.clone());
            app.tasks.model.add_defined("bad", "tests", at);

            assert!(app.submit_plan(&mut ui.cx, vec![planned("run-all", What::Rust(None))]));
            let id_all = app.tasks.runs[0].id;
            app.tasks.model.apply_for_run(id_all, &TestEvent::Started { name: "ok".into() }, Some("desktop"), "tests");
            app.tasks.model.apply_for_run(
                id_all,
                &TestEvent::Finished {
                    name: "bad".into(),
                    status: taco_exec::testevents::TestStatus::Failed,
                    seconds: Some(0.1),
                    detail: Some("panicked at src/lib.rs:2:5:\nno".into()),
                },
                Some("desktop"),
                "tests",
            );
            assert_eq!(app.tasks.model.counts_for_run(id_all).failed, 1);

            // While run-all is still running `ok`, Rerun failed takes `bad` over and passes it.
            assert!(app.submit_plan(&mut ui.cx, vec![planned("rerun", What::Rust(Some(vec!["bad".into()])))]));
            let id_rerun = app.tasks.runs.iter().find(|r| r.planned.name == "rerun").unwrap().id;
            app.tasks.model.apply_for_run(
                id_rerun,
                &TestEvent::Started { name: "bad".into() },
                Some("desktop"),
                "tests",
            );
            app.tasks.model.apply_for_run(
                id_rerun,
                &TestEvent::Finished {
                    name: "bad".into(),
                    status: taco_exec::testevents::TestStatus::Passed,
                    seconds: Some(0.1),
                    detail: None,
                },
                Some("desktop"),
                "tests",
            );
            state.lock().unwrap().finish("rerun", 0, false);
            app.pump_tasks(&mut ui.cx);

            let active_row = app.tasks.run_summaries().into_iter().find(|r| r.id == id_all).unwrap();
            assert_eq!(active_row.counts.failed, 1, "run-all keeps its failure count while still running");

            app.tasks.model.apply_for_run(
                id_all,
                &TestEvent::Finished {
                    name: "ok".into(),
                    status: taco_exec::testevents::TestStatus::Passed,
                    seconds: Some(0.2),
                    detail: None,
                },
                Some("desktop"),
                "tests",
            );
            state.lock().unwrap().finish("run-all", 101, false);
            app.pump_tasks(&mut ui.cx);

            let rec_all = app.tasks.history.iter().find(|r| r.id == id_all).unwrap();
            let rec_rerun = app.tasks.history.iter().find(|r| r.id == id_rerun).unwrap();
            assert_eq!((rec_all.counts.passed, rec_all.counts.failed), (1, 1));
            assert_eq!((rec_rerun.counts.passed, rec_rerun.counts.failed), (1, 0));
        }

        fn diagnostic_task(name: &str) -> Planned {
            let mut p = planned(name, What::Task);
            p.diagnostics = true;
            p
        }

        fn compiler_error_json(file: &str, line: u32, msg: &str) -> Vec<u8> {
            format!(
                "{{\"reason\":\"compiler-message\",\"message\":{{\"level\":\"error\",\"message\":\"{msg}\",\
                 \"spans\":[{{\"file_name\":\"{file}\",\"line_start\":{line},\"column_start\":1,\"is_primary\":true}}]}}}}\n"
            )
            .into_bytes()
        }

        #[test]
        fn overlapping_runs_only_replace_compiler_diagnostics_of_the_same_task() {
            let (mut ui, mut app, state, _project) = app_with_fake("diagnostics");
            assert!(app.submit_plan(&mut ui.cx, vec![diagnostic_task("check")]));
            state.lock().unwrap().send("check", LaunchEvent::Output(compiler_error_json("src/a.rs", 3, "bad type")));
            state.lock().unwrap().finish("check", 101, false);
            app.pump_tasks(&mut ui.cx);
            assert_eq!(app.live().unwrap().problems.len(), 1);

            // Starting a different task (`clippy`) must not erase `check`'s problem.
            assert!(app.submit_plan(&mut ui.cx, vec![diagnostic_task("clippy")]));
            assert_eq!(
                app.live().unwrap().problems.iter().map(|p| p.message.as_str()).collect::<Vec<_>>(),
                ["[check] bad type"]
            );

            // Starting `check` again clears only `check`'s old problem while `clippy` finishes with its own.
            state
                .lock()
                .unwrap()
                .send("clippy", LaunchEvent::Output(compiler_error_json("src/b.rs", 7, "needless clone")));
            state.lock().unwrap().finish("clippy", 101, false);
            app.pump_tasks(&mut ui.cx);
            assert_eq!(app.live().unwrap().problems.len(), 2);

            assert!(app.submit_plan(&mut ui.cx, vec![diagnostic_task("check")]));
            assert_eq!(
                app.live().unwrap().problems.iter().map(|p| p.message.as_str()).collect::<Vec<_>>(),
                ["[clippy] needless clone"],
                "restarting `check` leaves `clippy`'s diagnostics untouched"
            );
            state
                .lock()
                .unwrap()
                .send("check", LaunchEvent::Output(compiler_error_json("src/a.rs", 9, "missing semicolon")));
            state.lock().unwrap().finish("check", 101, false);
            app.pump_tasks(&mut ui.cx);

            let messages: Vec<&str> = app.live().unwrap().problems.iter().map(|p| p.message.as_str()).collect();
            assert_eq!(messages, ["[check] missing semicolon", "[clippy] needless clone"]);
        }

        struct SerialNodeLauncher {
            state: Arc<Mutex<FakeState>>,
        }

        impl TaskLauncher for SerialNodeLauncher {
            fn place(&self) -> String {
                "the group, through node desk".into()
            }

            fn needs_snapshot(&self) -> bool {
                false
            }

            fn max_parallel(&self) -> usize {
                1
            }

            fn launch(&self, spec: LaunchSpec) -> std::io::Result<LaunchHandle> {
                FakeLauncher { state: self.state.clone() }.launch(spec)
            }
        }

        #[test]
        fn a_single_slot_node_launcher_queues_the_other_runs_in_the_app() {
            let project = TempProject::new("node-serial");
            let (mut ui, mut app) =
                crate::new_app(false, vec![WorkspaceSpec::local(&project.0).unwrap()], HostPaths::default());
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(SerialNodeLauncher { state: state.clone() }));

            for name in ["n0", "n1", "n2"] {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[name])));
            }
            assert_eq!(state.lock().unwrap().started, ["n0"], "only one run is handed to the node at a time");
            assert_eq!(app.tasks.active_count(), 1);
            assert_eq!(app.tasks.queued_count(), 2);
            assert!(app.tasks.notice.as_deref().is_some_and(|n| n.contains("waiting in the queue")));

            state.lock().unwrap().finish("n0", 0, false);
            app.pump_tasks(&mut ui.cx);
            assert_eq!(state.lock().unwrap().started, ["n0", "n1"]);
            assert_eq!(app.tasks.active_count(), 1);
            assert_eq!(app.tasks.queued_count(), 1);

            state.lock().unwrap().finish("n1", 0, false);
            app.pump_tasks(&mut ui.cx);
            assert_eq!(state.lock().unwrap().started, ["n0", "n1", "n2"]);
            assert_eq!(app.tasks.queued_count(), 0);
            assert_eq!(app.tasks.notice, None, "the waiting notice clears once the queue is empty");
        }

        #[test]
        fn a_two_part_plan_runs_in_order_continues_past_nonzero_exit_and_drops_on_stop() {
            let (mut ui, mut app, state, _project) = app_with_fake("two-part");
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["first", "second"])));
            assert_eq!(state.lock().unwrap().started, ["first"], "the second part waits for the first");
            assert_eq!(app.tasks.queued_count(), 1);

            // A non-zero exit code continues the plan to its second part.
            state.lock().unwrap().finish("first", 101, false);
            app.pump_tasks(&mut ui.cx);
            assert_eq!(state.lock().unwrap().started, ["first", "second"]);
            state.lock().unwrap().finish("second", 0, false);
            app.pump_tasks(&mut ui.cx);

            // Stopping the first part drops the second part while keeping an independent queued run.
            app.set_task_launcher(Arc::new(SerialNodeLauncher { state: state.clone() }));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["stop-1", "stop-2"])));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["independent"])));
            assert_eq!(app.tasks.queued_count(), 2);

            let stop1_id = app.tasks.runs.iter().find(|r| r.planned.name == "stop-1").unwrap().id;
            app.tasks.selected = Some(stop1_id);
            app.handle_tasks(&mut ui.cx, TaskMsg::Stop);
            assert_eq!(state.lock().unwrap().cancels, ["stop-1"]);
            assert_eq!(app.tasks.queued_count(), 1, "only stop-2 was dropped from the queue");

            state.lock().unwrap().finish("stop-1", 130, true);
            app.pump_tasks(&mut ui.cx);
            assert!(
                !state.lock().unwrap().started.iter().any(|n| n == "stop-2"),
                "stop-2 must not run after stop-1 was stopped"
            );
            assert_eq!(state.lock().unwrap().started.last().map(String::as_str), Some("independent"));
        }

        struct SnapshotLauncher {
            state: Arc<Mutex<FakeState>>,
        }

        impl TaskLauncher for SnapshotLauncher {
            fn place(&self) -> String {
                "the group, through node desk".into()
            }

            fn needs_snapshot(&self) -> bool {
                true
            }

            fn launch(&self, spec: LaunchSpec) -> std::io::Result<LaunchHandle> {
                FakeLauncher { state: self.state.clone() }.launch(spec)
            }
        }

        fn git_in(dir: &Path, args: &[&str]) -> String {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .expect("git is available");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }

        fn local_session_host(tag: &str) -> (TempProject, HostPaths) {
            let cfg = TempProject::new(&format!("{tag}-cfg"));
            crate::identity::GroupDir::new(cfg.0.join("identity")).create_group("desk").unwrap();
            std::fs::write(
                cfg.0.join("machine.toml"),
                "auto_save = false\n[lsp]\nrust = \"off\"\n[session]\nadapter = \"git\"\n",
            )
            .unwrap();
            let host = HostPaths {
                group: None,
                machine: Some(cfg.0.join("machine.toml")),
                identity: Some(cfg.0.join("identity")),
            };
            (cfg, host)
        }

        fn git_workspace_with_bare(tag: &str, readme: &str) -> (TempProject, TempProject, String) {
            let bare = TempProject::new(&format!("{tag}-bare"));
            let work = TempProject::new(tag);
            let ok = std::process::Command::new("git")
                .args(["init", "--bare", "-q", "--initial-branch=main"])
                .arg(&bare.0)
                .status()
                .expect("git init --bare")
                .success();
            assert!(ok);
            let ok = std::process::Command::new("git")
                .args(["init", "-q", "--initial-branch=main"])
                .arg(&work.0)
                .status()
                .expect("git init")
                .success();
            assert!(ok);
            let remote = bare.0.display().to_string().replace('\\', "/");
            std::fs::create_dir_all(work.0.join(".taco")).unwrap();
            std::fs::write(
                work.0.join(".taco/settings.toml"),
                format!(
                    "auto_save = false\n[lsp]\nrust = \"off\"\n[session]\nremote = \"{remote}\"\nadapter = \"git\"\n"
                ),
            )
            .unwrap();
            std::fs::write(work.0.join("README.md"), readme).unwrap();
            git_in(&work.0, &["add", "."]);
            git_in(&work.0, &["commit", "-q", "-m", "init"]);
            git_in(&work.0, &["push", "-q", &remote, "main"]);
            let head = git_in(&work.0, &["rev-parse", "HEAD"]);
            (bare, work, head)
        }

        fn wait_session_writable(ui: &mut taco_ui::Ui, app: &mut App) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while std::time::Instant::now() < deadline {
                app.pump_session(&mut ui.cx);
                if app.session().is_some_and(|s| s.writable()) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            panic!("session did not become writable");
        }

        #[test]
        fn a_snapshot_for_one_workspace_never_launches_a_waiting_run_of_another() {
            let (_cfg, host) = local_session_host("snap-iso");
            let (bare_a, proj_a, head_a) = git_workspace_with_bare("snap-a", "project a\n");
            let (_bare_b, proj_b, head_b) = git_workspace_with_bare("snap-b", "project b\n");
            assert_ne!(head_a, head_b);

            let specs = vec![WorkspaceSpec::local(&proj_a.0).unwrap(), WorkspaceSpec::local(&proj_b.0).unwrap()];
            let (mut ui, mut app) = crate::new_app(false, specs, host);
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(SnapshotLauncher { state: state.clone() }));

            wait_session_writable(&mut ui, &mut app);
            app.switch_workspace(&mut ui.cx, 1);
            wait_session_writable(&mut ui, &mut app);

            // Submit a task in workspace A so it waits for A's snapshot, then switch to B.
            app.switch_workspace(&mut ui.cx, 0);
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["from-a"])));
            assert!(app.tasks.runs.iter().any(|r| r.planned.name == "from-a" && r.snapshotting));

            app.switch_workspace(&mut ui.cx, 1);
            let foreign = taco_session::git::ObjectId::from_hex("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
            // A snapshot arriving for active workspace B while nothing waits in B must NOT launch A's run.
            app.tasks_snapshot(
                &mut ui.cx,
                Ok(Some(taco_session::SnapshotInfo { commit: foreign, time: 1, changed: 1 })),
            );
            assert!(
                !state.lock().unwrap().started.iter().any(|n| n == "from-a"),
                "workspace B's snapshot must not launch workspace A's waiting run"
            );

            // Submit a task in B as well, and deliver B's snapshot: only B's run gets B's commit.
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["from-b"])));
            app.tasks_snapshot(
                &mut ui.cx,
                Ok(Some(taco_session::SnapshotInfo { commit: foreign, time: 2, changed: 1 })),
            );
            {
                let s = state.lock().unwrap();
                assert_eq!(s.started, ["from-b"]);
                let spec_b = s.specs.iter().find(|sp| sp.command.args == ["from-b"]).unwrap();
                assert_eq!(spec_b.root, proj_b.0);
                assert!(matches!(&spec_b.snapshot, Snapshot::Commit { id, .. } if id == &foreign.to_string()));
            }

            // Pumping tasks finishes A's own snapshot in the background with A's commit and root.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while std::time::Instant::now() < deadline {
                app.pump_tasks(&mut ui.cx);
                if state.lock().unwrap().started.iter().any(|n| n == "from-a") {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            let s = state.lock().unwrap();
            let spec_a = s.specs.iter().find(|sp| sp.command.args == ["from-a"]).expect("from-a launched");
            assert_eq!(spec_a.root, proj_a.0);
            match &spec_a.snapshot {
                Snapshot::Commit { id, .. } => {
                    assert_ne!(id, &foreign.to_string());
                    assert_ne!(id, &head_b);
                    if id != &head_a {
                        assert_eq!(git_in(&bare_a.0, &["cat-file", "-t", id]), "commit");
                    }
                }
                other => panic!("expected Snapshot::Commit for workspace A, got {other:?}"),
            }
        }

        #[test]
        fn background_workspace_session_events_are_kept_for_pump_session() {
            struct SerialSnapshotLauncher {
                state: Arc<Mutex<FakeState>>,
            }
            impl TaskLauncher for SerialSnapshotLauncher {
                fn place(&self) -> String {
                    "the group, through node desk".into()
                }
                fn needs_snapshot(&self) -> bool {
                    true
                }
                fn max_parallel(&self) -> usize {
                    1
                }
                fn launch(&self, spec: LaunchSpec) -> std::io::Result<LaunchHandle> {
                    FakeLauncher { state: self.state.clone() }.launch(spec)
                }
            }

            let (_cfg, host) = local_session_host("bg-events");
            let (_bare_a, proj_a, head_a) = git_workspace_with_bare("bg-a", "project a\n");
            let (_bare_b, proj_b, _head_b) = git_workspace_with_bare("bg-b", "project b\n");

            let specs = vec![WorkspaceSpec::local(&proj_a.0).unwrap(), WorkspaceSpec::local(&proj_b.0).unwrap()];
            let (mut ui, mut app) = crate::new_app(false, specs, host);
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(SerialSnapshotLauncher { state: state.clone() }));

            wait_session_writable(&mut ui, &mut app);
            // Edit + submit two serial tasks on workspace A, then switch to workspace B so A's
            // session events arrive while A is in the background.
            app.slots[0]
                .session
                .as_ref()
                .unwrap()
                .client
                .send(crate::session::Command::Edit("README.md".into(), b"unsaved in a\n".to_vec()));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["bg-snap"])));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["bg-after"])));
            app.switch_workspace(&mut ui.cx, 1);
            wait_session_writable(&mut ui, &mut app);

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !state.lock().unwrap().started.iter().any(|n| n == "bg-snap") {
                assert!(std::time::Instant::now() < deadline, "bg-snap did not start");
                app.pump_tasks(&mut ui.cx);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            {
                let s = state.lock().unwrap();
                let spec_a = s.specs.iter().find(|sp| sp.command.args == ["bg-snap"]).expect("bg-snap launched");
                assert_eq!(spec_a.root, proj_a.0);
                match &spec_a.snapshot {
                    Snapshot::Commit { id, .. } => assert_ne!(id, &head_a, "launched on the new wip snapshot commit"),
                    other => panic!("expected Snapshot::Commit, got {other:?}"),
                }
            }

            // Send Release before finishing bg-snap so Release is processed strictly ahead of
            // bg-after's SnapshotNow, ensuring Log(Pushed), Status and Released are all polled
            // while workspace A is still in the background.
            app.slots[0].session.as_ref().unwrap().client.send(crate::session::Command::Release);
            state.lock().unwrap().finish("bg-snap", 0, false);

            let has_expected_pending = |app: &App| {
                let pending = &app.slots[0].session.as_ref().unwrap().pending;
                let has_log = pending.iter().any(|e| matches!(e, SessionEvent::Log(_)));
                let has_status = pending.iter().any(|e| matches!(e, SessionEvent::Status(_)));
                let has_released = pending.iter().any(|e| matches!(e, SessionEvent::Released(Ok(()))));
                has_log && has_status && has_released
            };
            while !state.lock().unwrap().started.iter().any(|n| n == "bg-after") || !has_expected_pending(&app) {
                assert!(std::time::Instant::now() < deadline, "background events did not arrive in pending");
                app.pump_tasks(&mut ui.cx);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(
                app.slots[0].session.as_ref().unwrap().phase,
                crate::session_app::Phase::Open,
                "non-snapshot events wait in pending until workspace A is pumped"
            );

            app.switch_workspace(&mut ui.cx, 0);
            app.pump_session(&mut ui.cx);
            let session_a = app.session().expect("workspace A session");
            assert_eq!(
                session_a.phase,
                crate::session_app::Phase::Released,
                "Released event from background polling was preserved for pump_session"
            );
            assert!(session_a.last_pushed.is_some(), "Pushed log event was preserved for pump_session");
            assert!(
                session_a.status.as_ref().and_then(|st| st.last_snapshot).is_some(),
                "Status event was preserved for pump_session"
            );
        }

        #[test]
        fn waiting_runs_are_listed_in_order_selectable_and_removable_with_their_plan() {
            let (mut ui, mut app, state, _project) = app_with_fake("waiting-list");
            let mut now = 0.0;
            ui.set_viewport(1000.0, 640.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));

            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["ended"])));
            state.lock().unwrap().finish("ended", 0, false);
            app.pump_tasks(&mut ui.cx);

            app.set_task_launcher(Arc::new(SerialNodeLauncher { state: state.clone() }));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["running"])));
            let running_id = app.tasks.runs[0].id;
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["wait-1", "wait-2"])));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["wait-other"])));
            app.tasks.selected = Some(running_id);
            frames(&mut ui, &mut app, &mut now, 2);

            // The list draws only the rows in its window, so the order is read from its rows' source.
            let lines: Vec<String> = app.tasks.run_summaries().iter().map(|r| r.line()).collect();
            assert_eq!(lines.len(), 5, "{lines:?}");
            assert!(lines[0].starts_with("running: running"), "{lines:?}");
            assert_eq!(lines[1], "wait-1: waiting");
            assert_eq!(lines[2], "wait-2: waiting");
            assert_eq!(lines[3], "wait-other: waiting");
            assert!(lines[4].starts_with("ended: passed"), "{lines:?}");

            let list = taco_ui::Id::new("task-runs");
            let click_row = |ui: &mut taco_ui::Ui, app: &mut App, now: &mut f64, idx: usize| {
                let row = ui.rect_of(list.with(idx)).expect("row is visible");
                ui.pointer_down(row.x + 20.0, row.y + row.h * 0.5, taco_ui::Button::Primary, Default::default(), false);
                ui.pointer_up(row.x + 20.0, row.y + row.h * 0.5, taco_ui::Button::Primary, Default::default(), false);
                frames(ui, app, now, 2);
            };

            click_row(&mut ui, &mut app, &mut now, 1);
            assert_eq!(app.tasks.shown_waiting().map(|q| q.planned.name.as_str()), Some("wait-1"));
            assert!(ui.rect_of(taco_ui::Id::new("task-stop")).is_some(), "Stop button is shown for a waiting run");
            let out_wait1 = ui
                .accessibility()
                .expect(taco_ui::Role::Terminal, "Task output")
                .value()
                .unwrap_or_default()
                .to_owned();
            assert!(out_wait1.contains("wait-1") && out_wait1.contains("running"), "{out_wait1:?}");

            click_row(&mut ui, &mut app, &mut now, 2);
            let out_wait2 = ui
                .accessibility()
                .expect(taco_ui::Role::Terminal, "Task output")
                .value()
                .unwrap_or_default()
                .to_owned();
            assert!(out_wait2.contains("waiting for wait-1"), "{out_wait2:?}");

            // Clicking Stop on wait-1 removes wait-1 and its plan continuation wait-2, leaving running and wait-other.
            click_row(&mut ui, &mut app, &mut now, 1);
            let stop_btn = ui.rect_of(taco_ui::Id::new("task-stop")).expect("Stop button shown");
            ui.pointer_down(
                stop_btn.x + 8.0,
                stop_btn.y + stop_btn.h * 0.5,
                taco_ui::Button::Primary,
                Default::default(),
                false,
            );
            ui.pointer_up(
                stop_btn.x + 8.0,
                stop_btn.y + stop_btn.h * 0.5,
                taco_ui::Button::Primary,
                Default::default(),
                false,
            );
            frames(&mut ui, &mut app, &mut now, 2);

            assert!(state.lock().unwrap().cancels.is_empty(), "active task was not cancelled");
            let remaining: Vec<&str> = app.tasks.queue.iter().map(|q| q.planned.name.as_str()).collect();
            assert_eq!(remaining, ["wait-other"]);

            // Ctrl+C in the output removes the selected waiting run too.
            click_row(&mut ui, &mut app, &mut now, 1);
            assert_eq!(app.tasks.shown_waiting().map(|q| q.planned.name.as_str()), Some("wait-other"));
            ui.set_focus(Some(taco_ui::Id::new("task-output")));
            ui.key_down(&taco_ui::Keystroke::parse("ctrl-c").unwrap(), None);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(app.tasks.queued_count(), 0);
            assert!(state.lock().unwrap().cancels.is_empty());
        }

        #[test]
        fn tasks_panel_keeps_four_lines_of_output_in_low_narrow_and_touch_layouts() {
            let project = TempProject::new("layout-fit");
            std::fs::write(project.0.join("Cargo.toml"), "[package]\nname = \"fit\"\nversion = \"0.1.0\"\n").unwrap();
            std::fs::create_dir_all(project.0.join(".taco")).unwrap();
            std::fs::write(
                project.0.join(".taco/tasks.toml"),
                concat!(
                    "[[task]]\nname = \"lint\"\ncommand = \"cargo clippy\"\n",
                    "[[task]]\nname = \"doc\"\ncommand = \"cargo doc\"\n",
                    "[[task]]\nname = \"bench\"\ncommand = \"cargo bench\"\n",
                ),
            )
            .unwrap();
            let long_why: String =
                (1..=18).map(|i| format!("node-{i}: busy running another build")).collect::<Vec<_>>().join("\n");

            for touch in [false, true] {
                for (w, h) in [(1000.0, 640.0), (500.0, 300.0), (420.0, 640.0)] {
                    let (mut ui, mut app) =
                        crate::new_app(touch, vec![WorkspaceSpec::local(&project.0).unwrap()], HostPaths::default());
                    let state = Arc::new(Mutex::new(FakeState::default()));
                    app.set_task_launcher(Arc::new(FakeLauncher { state: state.clone() }));
                    let mut now = 0.0;
                    ui.set_viewport(w, h, 1.0);
                    frames(&mut ui, &mut app, &mut now, 1);
                    app.tasks_load(&ui.cx, false);
                    app.open_panel(&mut ui.cx, Panel::Tasks);

                    for i in 0..5 {
                        let name = format!("done-{i}");
                        assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[&name])));
                        state.lock().unwrap().finish(&name, 0, false);
                        app.pump_tasks(&mut ui.cx);
                    }
                    assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["live-a"])));
                    assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["live-b"])));
                    state
                        .lock()
                        .unwrap()
                        .send("live-b", LaunchEvent::Placed { node: Some("desk".into()), why_here: long_why.clone() });
                    app.pump_tasks(&mut ui.cx);
                    app.tasks.why_open = true;
                    frames(&mut ui, &mut app, &mut now, 2);

                    let panel = ui.rect_of(Panel::Tasks.element()).expect("Tasks panel is open");
                    assert!(panel.h >= 200.0, "touch={touch} {w}x{h}: {panel:?}");
                    let out = ui.rect_of(taco_ui::Id::new("task-output")).expect("Task output is laid out");
                    let min_out = 4.0 * app.cell.1 + 12.0;
                    assert!(
                        out.h + 0.5 >= min_out,
                        "touch={touch} {w}x{h}: output {out:?} has less than 4 lines ({min_out}) in {panel:?}"
                    );
                    assert!(
                        out.y + out.h <= panel.y + panel.h + 0.5,
                        "touch={touch} {w}x{h}: output {out:?} overflows panel {panel:?}"
                    );
                    frames(&mut ui, &mut app, &mut now, 1);
                    assert_eq!(
                        ui.rect_of(taco_ui::Id::new("task-output")),
                        Some(out),
                        "touch={touch} {w}x{h}: layout stays stable from frame to frame"
                    );
                }
            }
        }

        #[test]
        fn scrolling_the_run_list_does_not_jump_back_when_other_runs_start_or_end() {
            let (mut ui, mut app, state, _project) = app_with_fake("scroll-stay");
            let mut now = 0.0;
            ui.set_viewport(1000.0, 640.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));

            for i in 0..10 {
                let name = format!("hist-{i}");
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[&name])));
                state.lock().unwrap().finish(&name, 0, false);
                app.pump_tasks(&mut ui.cx);
            }
            for name in ["keep", "finish-me", "other-a", "other-b", "queued-next"] {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[name])));
            }
            let keep_id = app.tasks.runs.iter().find(|r| r.planned.name == "keep").unwrap().id;
            app.tasks.selected = Some(keep_id);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(ui.cx.read(&app.tasks.run_list, |l| l.scroll.offset), 0.0);

            let list_rect = ui.rect_of(taco_ui::Id::new("task-runs")).expect("run list is shown");
            ui.scroll(list_rect.x + 20.0, list_rect.y + 10.0, 0.0, 140.0);
            frames(&mut ui, &mut app, &mut now, 2);
            let scrolled = ui.cx.read(&app.tasks.run_list, |l| l.scroll.offset);
            assert!(scrolled >= 100.0, "the person scrolled away from row 0: {scrolled}");

            // Another run ends and a waiting run starts from the queue while `keep` stays selected.
            state.lock().unwrap().finish("finish-me", 0, false);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(app.tasks.shown_run(), Some(keep_id));
            assert_eq!(
                ui.cx.read(&app.tasks.run_list, |l| l.scroll.offset),
                scrolled,
                "a start or end of another run must not jump the scrolled list back"
            );

            // Submitting a new run changes the selected run, which does reveal it at the top.
            state.lock().unwrap().finish("other-a", 0, false);
            app.pump_tasks(&mut ui.cx);
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["fresh"])));
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(ui.cx.read(&app.tasks.run_list, |l| l.scroll.offset) < scrolled);
        }

        /// The live "Task status"; its label carries the value too.
        fn task_status(tree: &taco_ui::A11yTree) -> taco_ui::A11yNode<'_> {
            tree.by_role(taco_ui::Role::Status)
                .into_iter()
                .find(|n| n.label().is_some_and(|l| l.starts_with("Task status")))
                .expect("the task status is in the accessibility tree")
        }

        #[test]
        fn active_rows_use_whole_seconds_ended_keep_tenths_and_task_status_omits_ticking_time() {
            let (mut ui, mut app, state, _project) = app_with_fake("a11y-time");
            let mut now = 0.0;
            ui.set_viewport(1000.0, 640.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));

            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["solo"])));
            state
                .lock()
                .unwrap()
                .send("solo", LaunchEvent::Placed { node: Some("desktop".into()), why_here: "placed".into() });
            app.pump_tasks(&mut ui.cx);
            frames(&mut ui, &mut app, &mut now, 2);

            {
                let tree = ui.accessibility();
                let options = tree.by_role(taco_ui::Role::ListBoxOption);
                assert_eq!(options.len(), 1);
                let label = options[0].label().unwrap();
                assert_eq!(label, "solo: running on desktop, 0 s");
                assert!(!label.contains('.'), "active row label must not expose tenths: {label}");

                let status = task_status(&tree);
                assert_eq!(status.live(), Some(taco_ui::Live::Polite));
                assert_eq!(status.value(), Some("solo: running on desktop"));
            }

            state.lock().unwrap().send(
                "solo",
                LaunchEvent::Done(RunReport {
                    exit_code: 1,
                    cancelled: false,
                    elapsed_ms: 1200,
                    node: Some("desktop".into()),
                    why_here: "placed".into(),
                    error: None,
                }),
            );
            app.pump_tasks(&mut ui.cx);
            frames(&mut ui, &mut app, &mut now, 2);

            {
                let tree = ui.accessibility();
                let options = tree.by_role(taco_ui::Role::ListBoxOption);
                assert_eq!(options[0].label(), Some("solo: FAILED on desktop, 1.2 s"));
                let status = task_status(&tree).value().unwrap().to_owned();
                assert!(
                    status.contains("solo: exit code 1") && status.contains("on desktop"),
                    "single ended run keeps acceptance text: {status}"
                );
            }

            for name in ["r1", "r2", "r3", "r4", "w1", "w2"] {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[name])));
            }
            state
                .lock()
                .unwrap()
                .send("r2", LaunchEvent::Placed { node: Some("desktop".into()), why_here: "placed".into() });
            app.pump_tasks(&mut ui.cx);
            let r2_id = app.tasks.runs.iter().find(|r| r.planned.name == "r2").unwrap().id;
            app.tasks.selected = Some(r2_id);
            frames(&mut ui, &mut app, &mut now, 2);

            let multi_status = task_status(&ui.accessibility()).value().unwrap().to_owned();
            assert_eq!(multi_status, "r2: running on desktop; 4 running, 2 waiting");
        }

        #[test]
        fn starting_a_task_from_a_row_places_the_highlight_on_the_new_run_in_the_same_frame() {
            let project = TempProject::new("first-frame-sel");
            std::fs::create_dir_all(project.0.join(".taco")).unwrap();
            std::fs::write(
                project.0.join(".taco/tasks.toml"),
                "[[task]]\nname = \"build\"\ncommand = \"fake build\"\n",
            )
            .unwrap();
            let (mut ui, mut app) =
                crate::new_app(false, vec![WorkspaceSpec::local(&project.0).unwrap()], HostPaths::default());
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(FakeLauncher { state: state.clone() }));
            let mut now = 0.0;
            ui.set_viewport(1000.0, 640.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));

            for name in ["older", "newer"] {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[name])));
                state.lock().unwrap().finish(name, 0, false);
                app.pump_tasks(&mut ui.cx);
            }
            let older_id = app.tasks.history.iter().find(|r| r.name == "older").unwrap().id;
            app.tasks.selected = Some(older_id);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(ui.cx.read(&app.tasks.run_list, |l| l.selected), Some(1));

            let btn = ui.rect_of(taco_ui::Id::new("task-run").with("build")).expect("task button is shown");
            ui.pointer_down(btn.x + 12.0, btn.y + btn.h * 0.5, taco_ui::Button::Primary, Default::default(), false);
            ui.pointer_up(btn.x + 12.0, btn.y + btn.h * 0.5, taco_ui::Button::Primary, Default::default(), false);

            // One single frame drains `TaskMsg::Run` and must already draw row 0 selected.
            frames(&mut ui, &mut app, &mut now, 1);
            assert_eq!(ui.cx.read(&app.tasks.run_list, |l| l.selected), Some(0));
            let tree = ui.accessibility();
            let options = tree.by_role(taco_ui::Role::ListBoxOption);
            assert!(options[0].label().unwrap().starts_with("build: running"), "{:?}", options[0].label());
            assert_eq!(options[0].is_selected(), Some(true), "new run is highlighted on its very first frame");
            assert_eq!(options[1].is_selected(), Some(false));
        }

        #[test]
        fn tab_scrolls_a_clipped_task_row_into_view() {
            let project = TempProject::new("tab-tasks-scroll");
            let mut toml = String::new();
            for i in 0..8 {
                toml.push_str(&format!("[[task]]\nname = \"task-{i}\"\ncommand = \"fake {i}\"\n"));
            }
            std::fs::create_dir_all(project.0.join(".taco")).unwrap();
            std::fs::write(project.0.join(".taco/tasks.toml"), toml).unwrap();

            let (mut ui, mut app) =
                crate::new_app(false, vec![WorkspaceSpec::local(&project.0).unwrap()], HostPaths::default());
            let mut now = 0.0;
            ui.set_viewport(500.0, 300.0, 1.0);
            frames(&mut ui, &mut app, &mut now, 1);
            app.tasks_load(&ui.cx, false);
            app.open_panel(&mut ui.cx, Panel::Tasks);
            frames(&mut ui, &mut app, &mut now, 2);

            let defs_id = Id::new("task-defs");
            let first_row = Id::new("task-run").with("task-0");
            let last_row = Id::new("task-run").with("task-7");
            let vp = ui.rect_of(defs_id).expect("task list viewport");
            assert!(
                ui.rect_of(last_row).unwrap().bottom() > vp.bottom() + 10.0,
                "last task row starts clipped below {vp:?}"
            );

            ui.set_focus(Some(first_row));
            frames(&mut ui, &mut app, &mut now, 1);
            for _ in 0..7 {
                ui.key_down(&taco_ui::Keystroke::parse("tab").unwrap(), None);
                frames(&mut ui, &mut app, &mut now, 1);
            }
            assert_eq!(ui.focused(), Some(last_row));
            assert!(ui.needs_frame(), "Tab asked for the follow-up frame without other activity");
            // The focus moves inside a frame, so the list follows in the next one.
            frames(&mut ui, &mut app, &mut now, 1);
            let vp_after = ui.rect_of(defs_id).unwrap();
            let last_rect = ui.rect_of(last_row).unwrap();
            assert!(
                last_rect.y >= vp_after.y - 0.5 && last_rect.bottom() <= vp_after.bottom() + 0.5,
                "Tab scrolled {last_rect:?} into {vp_after:?}"
            );
        }

        #[test]
        fn both_panels_open_stop_in_test_explorer_stops_the_latest_active_test_run() {
            let (mut ui, mut app, state, _project) = app_with_fake("both-stop-ids");
            let mut now = 0.0;
            ui.set_viewport(1200.0, 720.0, 1.0);
            app.open_panel(&mut ui.cx, Panel::Tasks);
            app.open_panel(&mut ui.cx, Panel::Tests);

            assert!(app.submit_plan(&mut ui.cx, vec![planned("test-run", What::Rust(None))]));
            assert!(app.submit_plan(&mut ui.cx, vec![planned("build-run", What::Task)]));
            assert_eq!(app.tasks.shown_active().map(|r| r.planned.name.as_str()), Some("build-run"));
            frames(&mut ui, &mut app, &mut now, 2);

            let task_stop = ui.rect_of(Id::new("task-stop")).expect("Tasks Stop button");
            let tests_stop = ui.rect_of(Id::new("tests-stop")).expect("Test explorer Stop button");
            assert_ne!(task_stop, tests_stop, "each panel has its own Stop button id");

            // Clicking Stop in the Test explorer stops `test-run`, not the plain `build-run` in view.
            ui.pointer_down(
                tests_stop.x + 8.0,
                tests_stop.y + tests_stop.h * 0.5,
                taco_ui::Button::Primary,
                Default::default(),
                false,
            );
            ui.pointer_up(
                tests_stop.x + 8.0,
                tests_stop.y + tests_stop.h * 0.5,
                taco_ui::Button::Primary,
                Default::default(),
                false,
            );
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(state.lock().unwrap().cancels, ["test-run"]);

            state.lock().unwrap().finish("test-run", 130, true);
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(ui.rect_of(Id::new("tests-stop")).is_none(), "Test explorer hides Stop once no test run is active");
            assert!(ui.rect_of(Id::new("task-stop")).is_some(), "Tasks keeps Stop for active build-run");
        }

        #[test]
        fn diagnostics_of_the_same_task_stay_in_their_workspace_use_folder_prefixes_and_drop_on_close() {
            let proj_a = TempProject::new("diag-ws-a");
            let proj_b = TempProject::new("diag-ws-b");
            let proj_b2 = TempProject::new("diag-ws-b2");
            let specs = vec![WorkspaceSpec::local(&proj_a.0).unwrap(), WorkspaceSpec::local(&proj_b.0).unwrap()];
            let (mut ui, mut app) = crate::new_app(false, specs, HostPaths::default());
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(FakeLauncher { state: state.clone() }));

            assert!(app.submit_plan(&mut ui.cx, vec![diagnostic_task("check")]));
            state.lock().unwrap().send("check", LaunchEvent::Output(compiler_error_json("src/lib.rs", 2, "only in a")));
            state.lock().unwrap().finish("check", 101, false);
            app.pump_tasks(&mut ui.cx);
            assert_eq!(app.live().unwrap().problems.len(), 1);
            assert_eq!(app.live().unwrap().problems[0].path, "src/lib.rs");
            assert_eq!(app.live().unwrap().problems[0].message, "[check] only in a");

            // Switching to workspace B shows none of A's task problems, and running `check` in B
            // does not overwrite A's `check` problem.
            app.switch_workspace(&mut ui.cx, 1);
            assert!(app.live().unwrap().problems.is_empty(), "{:?}", app.live().unwrap().problems);
            assert!(app.submit_plan(&mut ui.cx, vec![diagnostic_task("check")]));
            state.lock().unwrap().send("check", LaunchEvent::Output(compiler_error_json("src/lib.rs", 8, "only in b")));
            state.lock().unwrap().finish("check", 101, false);
            app.pump_tasks(&mut ui.cx);
            assert_eq!(app.live().unwrap().problems.len(), 1);
            assert_eq!(app.live().unwrap().problems[0].path, "src/lib.rs");
            assert_eq!(app.live().unwrap().problems[0].message, "[check] only in b");

            // Adding a second folder to B prefixes problem paths with B's first folder key.
            app.add_folder_to_workspace(&mut ui.cx, proj_b2.0.clone());
            let key_b = app.slots[1].folders[0].key.clone();
            assert_eq!(app.live().unwrap().problems[0].path, format!("{key_b}/src/lib.rs"));

            // Switching back to A immediately shows A's problem; closing A drops its stored entries.
            app.switch_workspace(&mut ui.cx, 0);
            assert_eq!(app.live().unwrap().problems.len(), 1);
            assert_eq!(app.live().unwrap().problems[0].path, "src/lib.rs");
            assert_eq!(app.live().unwrap().problems[0].message, "[check] only in a");

            app.remove_folder_from_workspace(&mut ui.cx, 0);
            assert!(
                !app.tasks.diagnostics_by_task.keys().any(|(r, _)| crate::recent::same_folder(r, &proj_a.0)),
                "closed workspace's task diagnostics were dropped"
            );
            assert_eq!(app.live().unwrap().problems.len(), 1);
            assert_eq!(app.live().unwrap().problems[0].message, "[check] only in b");
        }

        #[test]
        fn workspace_switch_reloads_tasks_clears_tests_and_runs_the_drawn_task_name() {
            let proj_a = TempProject::new("switch-tasks-a");
            let proj_b = TempProject::new("switch-tasks-b");
            std::fs::create_dir_all(proj_a.0.join(".taco")).unwrap();
            std::fs::create_dir_all(proj_a.0.join("src")).unwrap();
            std::fs::write(
                proj_a.0.join(".taco/tasks.toml"),
                "[[task]]\nname = \"alpha\"\ncommand = \"fake alpha\"\n\
                 [[task]]\nname = \"beta\"\ncommand = \"fake beta\"\n",
            )
            .unwrap();
            std::fs::write(proj_a.0.join("src/lib.rs"), "#[test]\nfn only_in_a() {}\n").unwrap();

            std::fs::create_dir_all(proj_b.0.join(".taco")).unwrap();
            std::fs::write(
                proj_b.0.join(".taco/tasks.toml"),
                "[[task]]\nname = \"gamma\"\ncommand = \"fake gamma\"\n\
                 [[task]]\nname = \"delta\"\ncommand = \"fake delta\"\n",
            )
            .unwrap();

            let specs = vec![WorkspaceSpec::local(&proj_a.0).unwrap(), WorkspaceSpec::local(&proj_b.0).unwrap()];
            let (mut ui, mut app) = crate::new_app(false, specs, HostPaths::default());
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(FakeLauncher { state: state.clone() }));
            let mut now = 0.0;
            ui.set_viewport(1200.0, 720.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tests));
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(ui.rect_of(Id::new("task-run").with("alpha")).is_some());
            assert!(app.tasks.model.find("only_in_a").is_some());

            app.switch_workspace(&mut ui.cx, 1);
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(ui.rect_of(Id::new("task-run").with("alpha")).is_none(), "old workspace tasks are gone");
            let delta_btn = ui.rect_of(Id::new("task-run").with("delta")).expect("new workspace tasks are drawn");
            assert!(app.tasks.model.find("only_in_a").is_none(), "old workspace tests were cleared");

            // Click `delta`, then reorder `tasks.toml` before the queued message drains so index 1
            // is no longer `delta`: `TaskMsg::Run` carries `"delta"` and still runs `delta`.
            ui.pointer_down(
                delta_btn.x + 12.0,
                delta_btn.y + delta_btn.h * 0.5,
                taco_ui::Button::Primary,
                Default::default(),
                false,
            );
            ui.pointer_up(
                delta_btn.x + 12.0,
                delta_btn.y + delta_btn.h * 0.5,
                taco_ui::Button::Primary,
                Default::default(),
                false,
            );
            std::fs::write(
                proj_b.0.join(".taco/tasks.toml"),
                "[[task]]\nname = \"prep\"\ncommand = \"fake prep\"\n\
                 [[task]]\nname = \"gamma\"\ncommand = \"fake gamma\"\n\
                 [[task]]\nname = \"delta\"\ncommand = \"fake delta\"\n",
            )
            .unwrap();
            app.tasks.loaded_for = None;
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(state.lock().unwrap().started, ["delta"]);

            // A message naming a task no longer offered is refused, and `task.build` without Cargo
            // falls back to the first offered task (`prep`).
            app.handle_tasks(&mut ui.cx, TaskMsg::Run("alpha".into()));
            assert_eq!(state.lock().unwrap().started, ["delta"]);
            app.run_command(&mut ui.cx, "task.build");
            assert_eq!(state.lock().unwrap().started, ["delta", "prep"]);
        }

        #[test]
        fn snapshot_sequence_ignores_earlier_save_answers_and_never_launches_twice_in_one_poll() {
            let (_cfg, host) = local_session_host("snap-seq");
            let (_bare, proj, _head) = git_workspace_with_bare("snap-seq-ws", "initial\n");
            let (mut ui, mut app) = crate::new_app(false, vec![WorkspaceSpec::local(&proj.0).unwrap()], host);
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(SnapshotLauncher { state: state.clone() }));
            wait_session_writable(&mut ui, &mut app);

            // Simulate an earlier save's SnapshotNow (#1), then the task's SnapshotNow (#2), and a
            // third SnapshotNow (#3) whose answer arrives in the same poll as #2.
            let seq_save = app.slots[0].session.as_mut().unwrap().request_snapshot();
            assert_eq!(seq_save, 1);
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["after-save"])));
            let run_id = app.tasks.runs[0].id;
            assert_eq!(app.tasks.runs[0].snapshot_req, Some(2));
            let seq_extra = app.slots[0].session.as_mut().unwrap().request_snapshot();
            assert_eq!(seq_extra, 3);

            let c_save = taco_session::git::ObjectId::from_hex("1111111111111111111111111111111111111111").unwrap();
            let c_task = taco_session::git::ObjectId::from_hex("2222222222222222222222222222222222222222").unwrap();
            let c_extra = taco_session::git::ObjectId::from_hex("3333333333333333333333333333333333333333").unwrap();

            // Answer #1 belongs to the earlier save: the task must keep waiting for #2.
            app.tasks_snapshot(
                &mut ui.cx,
                Ok(Some(taco_session::SnapshotInfo { commit: c_save, time: 1, changed: 1 })),
            );
            assert!(state.lock().unwrap().started.is_empty(), "save's older snapshot must not launch the task");
            assert!(app.tasks.runs[0].snapshotting);

            // Answers #2 and #3 processed in one poll must launch `after-save` once, on `c_task`.
            {
                let pending = &mut app.slots[0].session.as_mut().unwrap().pending;
                pending.push_back(SessionEvent::Snapshot(Ok(Some(taco_session::SnapshotInfo {
                    commit: c_task,
                    time: 2,
                    changed: 1,
                }))));
                pending.push_back(SessionEvent::Snapshot(Ok(Some(taco_session::SnapshotInfo {
                    commit: c_extra,
                    time: 3,
                    changed: 1,
                }))));
            }
            app.pump_session(&mut ui.cx);
            app.finish_snapshot_for(
                &mut ui.cx,
                &[run_id],
                Ok(Some(taco_session::SnapshotInfo { commit: c_extra, time: 3, changed: 1 })),
            );

            let s = state.lock().unwrap();
            assert_eq!(s.started, ["after-save"], "task must launch once even when two snapshots arrive");
            assert!(matches!(&s.specs[0].snapshot, Snapshot::Commit { id, .. } if id == &c_task.to_string()));
        }

        #[test]
        fn a_waiting_run_launches_on_head_when_its_session_disappears_or_closes() {
            let (_cfg, host) = local_session_host("snap-gone");
            let (_bare_a, proj_a, _head_a) = git_workspace_with_bare("gone-a", "a\n");
            let (_bare_b, proj_b, _head_b) = git_workspace_with_bare("gone-b", "b\n");
            let specs = vec![WorkspaceSpec::local(&proj_a.0).unwrap(), WorkspaceSpec::local(&proj_b.0).unwrap()];
            let (mut ui, mut app) = crate::new_app(false, specs, host);
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(SnapshotLauncher { state: state.clone() }));

            wait_session_writable(&mut ui, &mut app);
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["bg-orphan"])));
            assert!(app.tasks.runs.iter().any(|r| r.planned.name == "bg-orphan" && r.snapshotting));

            app.switch_workspace(&mut ui.cx, 1);
            wait_session_writable(&mut ui, &mut app);
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["active-orphan"])));
            assert!(app.tasks.runs.iter().any(|r| r.planned.name == "active-orphan" && r.snapshotting));

            // Background workspace A's session fails, and active workspace B's session is dropped
            // (as when leaving the group). Neither run may stay blocked in `snapshotting`.
            // The real session of A may answer at any time, so its run waits for an answer that never comes.
            app.tasks.runs.iter_mut().find(|r| r.planned.name == "bg-orphan").unwrap().snapshot_req = Some(99);
            let session_a = app.slots[0].session.as_mut().unwrap();
            session_a.snapshots_sent = 99;
            session_a.phase = crate::session_app::Phase::Failed("broken".into());
            app.slots[1].session = None;

            app.pump_tasks(&mut ui.cx);
            assert!(app.tasks.runs.iter().all(|r| !r.snapshotting));
            {
                let s = state.lock().unwrap();
                assert!(s.started.contains(&"bg-orphan".to_owned()));
                assert!(s.started.contains(&"active-orphan".to_owned()));
                for spec in &s.specs {
                    assert!(matches!(spec.snapshot, Snapshot::Head), "expected HEAD fallback, got {:?}", spec.snapshot);
                }
            }
            for run in &app.tasks.runs {
                assert!(run.grid.borrow().text().contains("Snapshot failed"), "{}", run.grid.borrow().text());
            }
        }

        #[test]
        fn queued_run_keeps_its_projects_session_remote_and_skips_another_folders_session() {
            let (_cfg, host) = local_session_host("origin-remote");
            let (bare_a, proj_a, _head_a) = git_workspace_with_bare("rem-a", "a\n");
            let (bare_b, proj_b, _head_b) = git_workspace_with_bare("rem-b", "b\n");
            let extra_folder = TempProject::new("extra-no-session");
            std::fs::write(extra_folder.0.join("note.rs"), "fn demo() {}\n").unwrap();

            let remote_a = bare_a.0.display().to_string().replace('\\', "/");
            let remote_b = bare_b.0.display().to_string().replace('\\', "/");
            assert_ne!(remote_a, remote_b);

            let specs = vec![WorkspaceSpec::local(&proj_a.0).unwrap(), WorkspaceSpec::local(&proj_b.0).unwrap()];
            let (mut ui, mut app) = crate::new_app(false, specs, host);
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(SerialNodeLauncher { state: state.clone() }));

            // Submit two serial runs in A, then switch to B so `app.settings.session_remote` is B's.
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["first-a"])));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["queued-a"])));
            app.switch_workspace(&mut ui.cx, 1);
            assert_eq!(app.settings.session_remote.as_deref(), Some(remote_b.as_str()));

            state.lock().unwrap().finish("first-a", 0, false);
            app.pump_tasks(&mut ui.cx);
            {
                let s = state.lock().unwrap();
                let spec = s.specs.iter().find(|sp| sp.command.args == ["queued-a"]).expect("queued-a launched");
                assert_eq!(spec.remote.as_deref(), Some(remote_a.as_str()), "kept project A's remote");
            }

            // In workspace B, wait for B's session on `proj_b`, then add a second root folder and
            // open a file in it: a task submitted from that second folder must not use `proj_b`'s session.
            wait_session_writable(&mut ui, &mut app);
            app.set_task_launcher(Arc::new(SnapshotLauncher { state: state.clone() }));
            app.add_folder_to_workspace(&mut ui.cx, extra_folder.0.clone());
            let second_key = app.slots[1].folders[1].key.clone();
            app.open_file(&mut ui.cx, &format!("{second_key}/note.rs"));

            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["in-second-root"])));
            assert!(
                !app.tasks.runs.iter().any(|r| r.planned.name == "in-second-root" && r.snapshotting),
                "second folder must not wait on the first folder's session"
            );
            let s = state.lock().unwrap();
            let spec2 = s.specs.iter().find(|sp| sp.command.args == ["in-second-root"]).expect("launched on HEAD");
            assert_eq!(spec2.root, extra_folder.0);
            assert!(matches!(spec2.snapshot, Snapshot::Head));
        }

        #[test]
        fn selection_moves_to_failed_plan_step_and_stopping_waiting_never_selects_an_active_run() {
            let (mut ui, mut app, state, _project) = app_with_fake("sel-cases");
            app.set_task_launcher(Arc::new(SerialNodeLauncher { state: state.clone() }));

            // Selecting a waiting continuation of a plan that then fails moves selection to the failed run.
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["plan-1", "plan-2"])));
            let id_p1 = app.tasks.runs[0].id;
            let id_p2 = app.tasks.queue[0].id;
            app.tasks.selected = Some(id_p2);
            state.lock().unwrap().send(
                "plan-1",
                LaunchEvent::Done(RunReport {
                    exit_code: -1,
                    cancelled: false,
                    elapsed_ms: 5,
                    node: None,
                    why_here: String::new(),
                    error: Some("launch failed".into()),
                }),
            );
            app.pump_tasks(&mut ui.cx);
            assert_eq!(app.tasks.queued_count(), 0);
            assert_eq!(app.tasks.selected, Some(id_p1), "selection moved from dropped plan-2 to failed plan-1");

            // With no ended runs, stopping waiting runs selects the next waiting one, then empty
            // (never the active run), and a further Stop does nothing.
            app.tasks.history.clear();
            for name in ["live", "w-first", "w-second"] {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[name])));
            }
            let w_first = app.tasks.queue[0].id;
            let w_second = app.tasks.queue[1].id;
            app.tasks.selected = Some(w_first);
            app.handle_tasks(&mut ui.cx, TaskMsg::Stop);
            assert_eq!(app.tasks.selected, Some(w_second), "selected next waiting run");

            app.handle_tasks(&mut ui.cx, TaskMsg::Stop);
            assert_eq!(app.tasks.queued_count(), 0);
            assert_eq!(app.tasks.shown_run(), None, "no run selected when only active runs remain");
            assert!(!app.tasks.can_stop());
            app.handle_tasks(&mut ui.cx, TaskMsg::Stop);
            assert!(state.lock().unwrap().cancels.is_empty(), "second Stop must not cancel active run");

            // When an ended run exists, stopping the last waiting run selects the ended run.
            state.lock().unwrap().finish("live", 0, false);
            app.pump_tasks(&mut ui.cx);
            let ended_id = app.tasks.history.last().unwrap().id;
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["live-2"])));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["w-only"])));
            let w_only = app.tasks.queue[0].id;
            app.tasks.selected = Some(w_only);
            app.handle_tasks(&mut ui.cx, TaskMsg::Stop);
            assert_eq!(app.tasks.selected, Some(ended_id));
            assert!(state.lock().unwrap().cancels.is_empty());
        }

        #[test]
        fn the_test_explorer_stops_waiting_tests_and_the_last_run_comes_back_into_view() {
            let (mut ui, mut app, state, _project) = app_with_fake("tests-waiting");
            app.set_task_launcher(Arc::new(SerialNodeLauncher { state: state.clone() }));
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["live"])));
            assert!(!app.tasks.can_stop_tests());
            let mut plan = tasks_plan(&["cargo test", "features"]);
            plan[0].what = What::Rust(None);
            plan[1].what = What::Scenarios(None);
            assert!(app.submit_plan(&mut ui.cx, plan));

            assert!(app.tasks.can_stop_tests(), "waiting tests can be stopped");
            app.handle_tasks(&mut ui.cx, TaskMsg::TestsStop);
            assert_eq!(app.tasks.queued_count(), 0);
            assert!(state.lock().unwrap().cancels.is_empty(), "the running task goes on");
            assert_eq!(app.tasks.shown_run(), None);

            state.lock().unwrap().finish("live", 0, false);
            app.pump_tasks(&mut ui.cx);
            assert_eq!(app.tasks.shown_record().map(|r| r.name.as_str()), Some("live"));
        }

        #[test]
        fn a_multi_part_plan_does_not_show_the_slot_waiting_notice() {
            let (mut ui, mut app, _state, _project) = app_with_fake("plan-notice");
            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["part-1", "part-2"])));
            assert_eq!(app.tasks.queued_count(), 1);
            assert_eq!(app.tasks.notice, None, "part-2 only waits on part-1, not on a slot");

            for name in ["fill-1", "fill-2", "fill-3"] {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[name])));
            }
            assert_eq!(app.tasks.active_count(), 4);
            assert_eq!(app.tasks.notice, None);

            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["needs-a-slot"])));
            assert!(
                app.tasks.notice.as_deref().is_some_and(|n| n.contains("1 waiting in the queue")),
                "{:?}",
                app.tasks.notice
            );
        }

        #[test]
        fn a_plain_task_does_not_overwrite_the_test_explorer_summary_place_or_duration() {
            let (mut ui, mut app, state, _project) = app_with_fake("summary-keep");
            assert!(app.submit_plan(&mut ui.cx, vec![planned("cargo test", What::Rust(None))]));
            state
                .lock()
                .unwrap()
                .send("cargo test", LaunchEvent::Placed { node: Some("test-node".into()), why_here: String::new() });
            state.lock().unwrap().send(
                "cargo test",
                LaunchEvent::Output(
                    b"{\"type\":\"test\",\"event\":\"ok\",\"name\":\"t::one\",\"exec_time\":0.1}\n".to_vec(),
                ),
            );
            state.lock().unwrap().send(
                "cargo test",
                LaunchEvent::Done(RunReport {
                    exit_code: 0,
                    cancelled: false,
                    elapsed_ms: 4200,
                    node: Some("test-node".into()),
                    why_here: String::new(),
                    error: None,
                }),
            );
            app.pump_tasks(&mut ui.cx);
            let before = app.tasks.model.summary();
            assert_eq!(app.tasks.model.place.as_deref(), Some("test-node"));
            assert_eq!(app.tasks.model.elapsed_ms, Some(4200));

            assert!(app.submit_plan(&mut ui.cx, vec![planned("cargo build", What::Task)]));
            state
                .lock()
                .unwrap()
                .send("cargo build", LaunchEvent::Placed { node: Some("build-node".into()), why_here: String::new() });
            state.lock().unwrap().send(
                "cargo build",
                LaunchEvent::Done(RunReport {
                    exit_code: 0,
                    cancelled: false,
                    elapsed_ms: 300,
                    node: Some("build-node".into()),
                    why_here: String::new(),
                    error: None,
                }),
            );
            app.pump_tasks(&mut ui.cx);
            assert_eq!(app.tasks.model.place.as_deref(), Some("test-node"));
            assert_eq!(app.tasks.model.elapsed_ms, Some(4200));
            assert_eq!(app.tasks.model.summary(), before);
        }

        #[test]
        fn a_shared_test_stays_running_until_every_active_run_sharing_it_ends() {
            let proj_a = TempProject::new("shared-test-a");
            let proj_b = TempProject::new("shared-test-b");
            let specs = vec![WorkspaceSpec::local(&proj_a.0).unwrap(), WorkspaceSpec::local(&proj_b.0).unwrap()];
            let (mut ui, mut app) = crate::new_app(false, specs, HostPaths::default());
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(FakeLauncher { state: state.clone() }));

            assert!(app.submit_plan(&mut ui.cx, vec![planned("run-1", What::Rust(None))]));
            assert!(app.submit_plan(&mut ui.cx, vec![planned("run-2", What::Rust(None))]));
            let id_1 = app.tasks.runs[0].id;

            let started = b"{\"type\":\"test\",\"event\":\"started\",\"name\":\"pkg::bin$shared_case\"}\n".to_vec();
            let passed =
                b"{\"type\":\"test\",\"event\":\"ok\",\"name\":\"pkg::bin$shared_case\",\"exec_time\":0.1}\n".to_vec();
            state.lock().unwrap().send("run-1", LaunchEvent::Output(started.clone()));
            state.lock().unwrap().send("run-2", LaunchEvent::Output(started.clone()));
            app.pump_tasks(&mut ui.cx);
            assert_eq!(app.tasks.model.find("shared_case").unwrap().status, Status::Running);

            // `run-2` stops without finishing: `shared_case` stays running under `run-1`.
            state.lock().unwrap().finish("run-2", 130, true);
            app.pump_tasks(&mut ui.cx);
            assert_eq!(app.tasks.model.find("shared_case").unwrap().status, Status::Running);

            // `run-3` starts and finishes `shared_case` while `run-1` still runs it: still running.
            assert!(app.submit_plan(&mut ui.cx, vec![planned("run-3", What::Rust(None))]));
            state.lock().unwrap().send("run-3", LaunchEvent::Output(started));
            state.lock().unwrap().send("run-3", LaunchEvent::Output(passed.clone()));
            state.lock().unwrap().finish("run-3", 0, false);
            app.pump_tasks(&mut ui.cx);
            assert_eq!(app.tasks.model.find("shared_case").unwrap().status, Status::Running);

            // Switch to workspace B so `run-1` finishes `shared_case` in the background: the shared
            // key clears `running` in `run-1`'s row count instead of leaving it stuck running.
            app.switch_workspace(&mut ui.cx, 1);
            state.lock().unwrap().send("run-1", LaunchEvent::Output(passed));
            state.lock().unwrap().finish("run-1", 0, false);
            app.pump_tasks(&mut ui.cx);
            let c1 = app.tasks.model.counts_for_run(id_1);
            assert_eq!((c1.passed, c1.running), (1, 0));
        }

        #[test]
        fn ending_the_selected_run_reveals_its_new_row_only_when_it_was_visible_before() {
            let (mut ui, mut app, state, _project) = app_with_fake("reveal-on-end");
            let mut now = 0.0;
            ui.set_viewport(1000.0, 640.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));
            app.set_task_launcher(Arc::new(SerialNodeLauncher { state: state.clone() }));

            assert!(app.submit_plan(&mut ui.cx, tasks_plan(&["watch-me"])));
            let watch_id = app.tasks.runs[0].id;
            for i in 0..6 {
                assert!(app.submit_plan(&mut ui.cx, tasks_plan(&[&format!("w-{i}")])));
            }
            app.tasks.selected = Some(watch_id);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(ui.cx.read(&app.tasks.run_list, |l| l.scroll.offset), 0.0);

            // `watch-me` was visible at row 0; ending moves it below the 5 remaining waiting runs
            // (row 6) and reveals its new row inside `#task-runs`.
            state.lock().unwrap().finish("watch-me", 0, false);
            frames(&mut ui, &mut app, &mut now, 2);
            let list_id = Id::new("task-runs");
            let list_rect = ui.rect_of(list_id).expect("run list");
            let ended_rect = ui.rect_of(list_id.with(6usize)).expect("revealed ended row");
            assert!(
                ended_rect.y >= list_rect.y - 0.5 && ended_rect.bottom() <= list_rect.bottom() + 0.5,
                "visible selected run was revealed at its new row: {ended_rect:?} in {list_rect:?}"
            );

            // Select active `w-0` at row 0, scroll away from row 0, then end `w-0`: scroll must stay put.
            let w0_id = app.tasks.runs[0].id;
            app.tasks.selected = Some(w0_id);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(ui.cx.read(&app.tasks.run_list, |l| l.scroll.offset), 0.0);
            ui.scroll(list_rect.x + 16.0, list_rect.y + 12.0, 0.0, 96.0);
            frames(&mut ui, &mut app, &mut now, 2);
            let scrolled = ui.cx.read(&app.tasks.run_list, |l| l.scroll.offset);
            assert!(scrolled >= 72.0, "{scrolled}");

            state.lock().unwrap().finish("w-0", 0, false);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(app.tasks.shown_run(), Some(w0_id));
            assert_eq!(
                ui.cx.read(&app.tasks.run_list, |l| l.scroll.offset),
                scrolled,
                "ending a selected run the person scrolled away from must not jump the list"
            );
        }

        #[test]
        fn test_line_buffer_caps_long_lines_handles_lone_cr_parses_unterminated_tail_and_counts_bg_scenarios() {
            let proj_a = TempProject::new("line-buf-a");
            let proj_b = TempProject::new("line-buf-b");
            let specs = vec![WorkspaceSpec::local(&proj_a.0).unwrap(), WorkspaceSpec::local(&proj_b.0).unwrap()];
            let (mut ui, mut app) = crate::new_app(false, specs, HostPaths::default());
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(FakeLauncher { state: state.clone() }));

            // Plain tasks do not buffer into `ActiveRun::line`.
            assert!(app.submit_plan(&mut ui.cx, vec![planned("plain", What::Task)]));
            state.lock().unwrap().send("plain", LaunchEvent::Output(vec![b'x'; 100_000]));
            app.pump_tasks(&mut ui.cx);
            assert!(app.tasks.runs[0].line.is_empty());
            state.lock().unwrap().finish("plain", 0, false);
            app.pump_tasks(&mut ui.cx);

            // Test runs cap `line` at `LINE_LIMIT` and replace its content after a lone `\r`.
            assert!(app.submit_plan(&mut ui.cx, vec![planned("rust-out", What::Rust(None))]));
            state.lock().unwrap().send("rust-out", LaunchEvent::Output(vec![b'a'; 100_000]));
            app.pump_tasks(&mut ui.cx);
            assert_eq!(app.tasks.runs[0].line.len(), LINE_LIMIT);
            state.lock().unwrap().send(
                "rust-out",
                LaunchEvent::Output(b"\r     Running tests tests/int.rs (target/debug/deps/int-1)".to_vec()),
            );
            state.lock().unwrap().finish("rust-out", 0, false);
            app.pump_tasks(&mut ui.cx);
            app.tasks.model.apply(
                &TestEvent::Finished {
                    name: "tail_case".into(),
                    status: taco_exec::testevents::TestStatus::Passed,
                    seconds: Some(0.01),
                    detail: None,
                },
                None,
            );
            assert_eq!(
                app.tasks.model.find("tail_case").map(|c| c.path.as_slice()),
                Some(["tests/int.rs".to_owned()].as_slice()),
                "lone `\\r` + unterminated last line updated the model suite on finish"
            );

            // A Gherkin run in a background workspace whose final step line lacks `\n` still parses
            // that last line on finish and counts the scenario for the run's row.
            assert!(app.submit_plan(&mut ui.cx, vec![planned("features", What::Scenarios(None))]));
            let feat_id = app.tasks.runs[0].id;
            app.switch_workspace(&mut ui.cx, 1);
            state.lock().unwrap().send(
                "features",
                LaunchEvent::Output(
                    "Feature: Greeting\n  Scenario: No trailing newline\n    \u{2714} Given hello".into(),
                ),
            );
            state.lock().unwrap().finish("features", 0, false);
            app.pump_tasks(&mut ui.cx);
            let rec = app.tasks.history.iter().find(|r| r.id == feat_id).unwrap();
            assert_eq!(rec.counts.passed, 1, "{:?}", rec.counts);
        }

        #[test]
        fn task_list_and_header_follow_the_active_file_across_folders_and_start_runs_there() {
            let proj_a = TempProject::new("active-folder-a");
            let proj_b = TempProject::new("active-folder-b");
            std::fs::write(proj_a.0.join("Cargo.toml"), "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n").unwrap();
            std::fs::create_dir_all(proj_a.0.join(".taco")).unwrap();
            std::fs::write(
                proj_a.0.join(".taco/tasks.toml"),
                "[[task]]\nname = \"build-a\"\ncommand = \"fake build-a\"\n",
            )
            .unwrap();
            std::fs::create_dir_all(proj_a.0.join("src")).unwrap();
            std::fs::write(proj_a.0.join("src/lib.rs"), "#[test]\nfn case_in_a() {}\n").unwrap();

            std::fs::create_dir_all(proj_b.0.join(".taco")).unwrap();
            std::fs::write(
                proj_b.0.join(".taco/tasks.toml"),
                "[[task]]\nname = \"lint-b\"\ncommand = \"fake lint-b\"\n",
            )
            .unwrap();
            std::fs::create_dir_all(proj_b.0.join("src")).unwrap();
            std::fs::write(proj_b.0.join("src/lib.rs"), "#[test]\nfn case_in_b() {}\n").unwrap();

            let (mut ui, mut app) =
                crate::new_app(false, vec![WorkspaceSpec::local(&proj_a.0).unwrap()], HostPaths::default());
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(FakeLauncher { state: state.clone() }));
            app.add_folder_to_workspace(&mut ui.cx, proj_b.0.clone());
            let key_a = app.slots[0].folders[0].key.clone();
            let key_b = app.slots[0].folders[1].key.clone();

            let mut now = 0.0;
            ui.set_viewport(1200.0, 720.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tests));
            frames(&mut ui, &mut app, &mut now, 2);

            // No active file falls back to the first folder (A).
            assert_eq!(app.active_buffer_id(&ui.cx), None);
            assert!(ui.rect_of(Id::new("task-run").with("build-a")).is_some());
            assert!(ui.rect_of(Id::new("task-run").with("cargo build")).is_some());
            assert!(ui.rect_of(Id::new("task-run").with("lint-b")).is_none());
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {key_a}")).is_some());
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {key_b}")).is_none());
            assert!(app.tasks.model.find("case_in_a").is_some());
            assert!(app.tasks.model.find("case_in_b").is_some());
            let discovered_version = app.tasks.model.version;

            // Active file in A keeps A's tasks, header and Test explorer tree.
            let file_a = format!("{key_a}/src/lib.rs");
            let file_b = format!("{key_b}/src/lib.rs");
            app.open_file(&mut ui.cx, &file_a);
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(ui.rect_of(Id::new("task-run").with("build-a")).is_some());
            assert!(ui.rect_of(Id::new("task-run").with("lint-b")).is_none());
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {key_a}")).is_some());
            assert_eq!(app.tasks.model.version, discovered_version);

            // Moving the active file to B switches the list and header to B without clearing or rescanning tests.
            app.open_file(&mut ui.cx, &file_b);
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(ui.rect_of(Id::new("task-run").with("lint-b")).is_some());
            assert!(ui.rect_of(Id::new("task-run").with("build-a")).is_none());
            assert!(ui.rect_of(Id::new("task-run").with("cargo build")).is_none());
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {key_b}")).is_some());
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {key_a}")).is_none());
            assert!(app.tasks.model.find("case_in_a").is_some());
            assert!(app.tasks.model.find("case_in_b").is_some());
            assert_eq!(app.tasks.model.version, discovered_version);

            let btn = ui.rect_of(Id::new("task-run").with("lint-b")).expect("B's task button");
            ui.pointer_down(btn.x + 12.0, btn.y + btn.h * 0.5, taco_ui::Button::Primary, Default::default(), false);
            ui.pointer_up(btn.x + 12.0, btn.y + btn.h * 0.5, taco_ui::Button::Primary, Default::default(), false);
            frames(&mut ui, &mut app, &mut now, 2);
            {
                let s = state.lock().unwrap();
                assert_eq!(s.started, ["lint-b"]);
                assert_eq!(s.specs[0].root, proj_b.0, "run starts in folder B whose list is shown");
            }
            app.handle_tasks(&mut ui.cx, TaskMsg::Run("build-a".into()));
            assert_eq!(state.lock().unwrap().started, ["lint-b"], "A's task is not offered while B is active");

            // Switching back to A brings A's list and header back and starts runs in A.
            app.activate_tab(&mut ui.cx, &file_a);
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(ui.rect_of(Id::new("task-run").with("build-a")).is_some());
            assert!(ui.rect_of(Id::new("task-run").with("cargo build")).is_some());
            assert!(ui.rect_of(Id::new("task-run").with("lint-b")).is_none());
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {key_a}")).is_some());
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {key_b}")).is_none());
            assert_eq!(app.tasks.model.version, discovered_version);

            let btn = ui.rect_of(Id::new("task-run").with("build-a")).expect("A's task button");
            ui.pointer_down(btn.x + 12.0, btn.y + btn.h * 0.5, taco_ui::Button::Primary, Default::default(), false);
            ui.pointer_up(btn.x + 12.0, btn.y + btn.h * 0.5, taco_ui::Button::Primary, Default::default(), false);
            frames(&mut ui, &mut app, &mut now, 2);
            {
                let s = state.lock().unwrap();
                assert_eq!(s.started, ["lint-b", "build-a"]);
                assert_eq!(s.specs[1].root, proj_a.0, "run starts in folder A after switching back");
            }

            // Closing all open files returns to no active file -> first folder (A).
            app.activate_tab(&mut ui.cx, &file_b);
            frames(&mut ui, &mut app, &mut now, 1);
            assert!(ui.rect_of(Id::new("task-run").with("lint-b")).is_some());
            app.close_tab(&mut ui.cx, "editor", &file_b);
            app.close_tab(&mut ui.cx, "editor", &file_a);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(app.active_buffer_id(&ui.cx), None);
            assert!(ui.rect_of(Id::new("task-run").with("build-a")).is_some());
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {key_a}")).is_some());

            // With the panel closed, moving between folders reads nothing; opening it shows the right list.
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));
            app.open_file(&mut ui.cx, &file_b);
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(app.task_defs().iter().any(|d| d.name == "build-a"), "still the list of A");
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(ui.rect_of(Id::new("task-run").with("lint-b")).is_some());
        }

        #[test]
        fn removing_the_folder_of_the_active_file_falls_back_to_the_first_folder() {
            let proj_a = TempProject::new("remove-active-a");
            let proj_b = TempProject::new("remove-active-b");
            let proj_c = TempProject::new("remove-active-c");
            for (proj, name) in [(&proj_a, "from-a"), (&proj_b, "from-b"), (&proj_c, "from-c")] {
                std::fs::create_dir_all(proj.0.join(".taco")).unwrap();
                std::fs::write(
                    proj.0.join(".taco/tasks.toml"),
                    format!("[[task]]\nname = \"{name}\"\ncommand = \"fake {name}\"\n"),
                )
                .unwrap();
            }
            std::fs::write(proj_b.0.join("note.rs"), "pub fn demo() {}\n").unwrap();

            let (mut ui, mut app) =
                crate::new_app(false, vec![WorkspaceSpec::local(&proj_a.0).unwrap()], HostPaths::default());
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(FakeLauncher { state: state.clone() }));
            app.add_folder_to_workspace(&mut ui.cx, proj_b.0.clone());
            app.add_folder_to_workspace(&mut ui.cx, proj_c.0.clone());
            let key_a = app.slots[0].folders[0].key.clone();
            let key_b = app.slots[0].folders[1].key.clone();

            let mut now = 0.0;
            ui.set_viewport(1000.0, 640.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));
            app.open_file(&mut ui.cx, &format!("{key_b}/note.rs"));
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(ui.rect_of(Id::new("task-run").with("from-b")).is_some());
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {key_b}")).is_some());

            // Removing folder B closes its open file and falls back to the first folder (A).
            app.remove_folder_from_workspace(&mut ui.cx, 1);
            frames(&mut ui, &mut app, &mut now, 2);
            assert_eq!(app.active_buffer_id(&ui.cx), None);
            assert!(ui.rect_of(Id::new("task-run").with("from-a")).is_some());
            assert!(ui.rect_of(Id::new("task-run").with("from-b")).is_none());
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {key_a}")).is_some());
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {key_b}")).is_none());

            app.handle_tasks(&mut ui.cx, TaskMsg::Run("from-a".into()));
            {
                let s = state.lock().unwrap();
                assert_eq!(s.started, ["from-a"]);
                assert_eq!(s.specs[0].root, proj_a.0);
            }

            // Removing folder C leaves a single-folder workspace: the folder label disappears.
            app.remove_folder_from_workspace(&mut ui.cx, 1);
            frames(&mut ui, &mut app, &mut now, 2);
            assert!(!app.slots[0].is_multi_root());
            assert!(ui.rect_of(Id::new("task-run").with("from-a")).is_some());
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {key_a}")).is_none());
        }

        #[test]
        fn a_folder_that_is_not_on_this_device_gives_way_to_one_that_is() {
            let local = TempProject::new("on-device");
            let remote = TempProject::new("elsewhere");
            for (proj, name) in [(&local, "here"), (&remote, "there")] {
                std::fs::create_dir_all(proj.0.join(".taco")).unwrap();
                std::fs::write(
                    proj.0.join(".taco/tasks.toml"),
                    format!("[[task]]\nname = \"{name}\"\ncommand = \"fake {name}\"\n"),
                )
                .unwrap();
            }
            let ws: Rc<dyn Workspace> = Rc::new(crate::fs::LocalWorkspace::open(&remote.0).unwrap());
            let entry = crate::fs::WorkspaceFolder::from_parts("elsewhere".into(), ws.clone(), None);
            let spec = WorkspaceSpec { name: "elsewhere".into(), ws, root: None, folders: vec![entry] };
            let (mut ui, mut app) = crate::new_app(false, vec![spec], HostPaths::default());
            let state = Arc::new(Mutex::new(FakeState::default()));
            app.set_task_launcher(Arc::new(FakeLauncher { state: state.clone() }));
            app.add_folder_to_workspace(&mut ui.cx, local.0.clone());
            assert!(app.slots[0].is_multi_root());

            app.handle_tasks(&mut ui.cx, TaskMsg::Run("here".into()));
            let s = state.lock().unwrap();
            assert_eq!(s.started, ["here"]);
            assert_eq!(s.specs[0].root, local.0);
        }

        struct CountingWorkspace {
            inner: crate::fs::LocalWorkspace,
            tasks_reads: Arc<std::sync::atomic::AtomicUsize>,
            cargo_reads: Arc<std::sync::atomic::AtomicUsize>,
        }

        impl Workspace for CountingWorkspace {
            fn list(&self, dir: &Path) -> std::io::Result<Vec<PathBuf>> {
                self.inner.list(dir)
            }

            fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
                if path == Path::new(".taco/tasks.toml") {
                    self.tasks_reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                } else if path == Path::new("Cargo.toml") {
                    self.cargo_reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                self.inner.read(path)
            }

            fn write(&self, path: &Path, contents: &[u8]) -> std::io::Result<()> {
                self.inner.write(path, contents)
            }

            fn is_dir(&self, path: &Path) -> bool {
                self.inner.is_dir(path)
            }
        }

        #[test]
        fn single_folder_workspace_shows_no_folder_label_and_does_not_reload_when_switching_files() {
            use std::sync::atomic::{AtomicUsize, Ordering};

            let project = TempProject::new("single-no-reload");
            std::fs::write(project.0.join("Cargo.toml"), "[package]\nname = \"solo\"\nversion = \"0.1.0\"\n").unwrap();
            std::fs::create_dir_all(project.0.join(".taco")).unwrap();
            std::fs::write(
                project.0.join(".taco/tasks.toml"),
                "[[task]]\nname = \"initial\"\ncommand = \"fake initial\"\n",
            )
            .unwrap();
            std::fs::write(project.0.join("notes.md"), "# Notes\n").unwrap();
            std::fs::write(project.0.join("todo.md"), "# Todo\n").unwrap();

            let local = crate::fs::LocalWorkspace::open(&project.0).unwrap();
            let folder_key = local.name();
            let root = local.root().to_path_buf();
            let tasks_reads = Arc::new(AtomicUsize::new(0));
            let cargo_reads = Arc::new(AtomicUsize::new(0));
            let ws: Rc<dyn Workspace> = Rc::new(CountingWorkspace {
                inner: local,
                tasks_reads: tasks_reads.clone(),
                cargo_reads: cargo_reads.clone(),
            });
            let entry = crate::fs::WorkspaceFolder::from_parts(folder_key.clone(), ws.clone(), Some(root.clone()));
            let spec = WorkspaceSpec { name: folder_key.clone(), ws, root: Some(root), folders: vec![entry] };

            let (mut ui, mut app) = crate::new_app(false, vec![spec], HostPaths::default());
            let mut now = 0.0;
            ui.set_viewport(1000.0, 640.0, 1.0);
            app.handle(&mut ui.cx, crate::app::Msg::TogglePanel(Panel::Tasks));
            frames(&mut ui, &mut app, &mut now, 2);

            assert!(ui.rect_of(Id::new("task-run").with("initial")).is_some());
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {folder_key}")).is_none());
            assert_eq!(tasks_reads.load(Ordering::SeqCst), 1);
            let cargo_before = cargo_reads.load(Ordering::SeqCst);
            assert!(cargo_before >= 1);

            // Change tasks.toml on disk without forcing a reload, then open, switch and close files.
            std::fs::write(
                project.0.join(".taco/tasks.toml"),
                "[[task]]\nname = \"reloaded\"\ncommand = \"fake reloaded\"\n",
            )
            .unwrap();
            app.open_file(&mut ui.cx, "notes.md");
            frames(&mut ui, &mut app, &mut now, 2);
            app.open_file(&mut ui.cx, "todo.md");
            frames(&mut ui, &mut app, &mut now, 2);
            app.activate_tab(&mut ui.cx, "notes.md");
            frames(&mut ui, &mut app, &mut now, 2);
            app.close_tab(&mut ui.cx, "editor", "notes.md");
            app.close_tab(&mut ui.cx, "editor", "todo.md");
            frames(&mut ui, &mut app, &mut now, 2);

            assert_eq!(tasks_reads.load(Ordering::SeqCst), 1, "no tasks.toml reload on switching files");
            assert_eq!(cargo_reads.load(Ordering::SeqCst), cargo_before, "no Cargo.toml reload on switching files");
            assert!(app.task_defs().iter().any(|d| d.name == "initial"));
            assert!(!app.task_defs().iter().any(|d| d.name == "reloaded"));
            assert!(ui.accessibility().find(taco_ui::Role::Label, &format!("Tasks of folder {folder_key}")).is_none());
        }
    }
}
