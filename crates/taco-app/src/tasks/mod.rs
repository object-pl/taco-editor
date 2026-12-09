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
use std::collections::VecDeque;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use taco_exec::diagnostics::{Diagnostic, Level, PathRewriter};
use taco_exec::stream::{Item, StructuredStream};
use taco_exec::testevents::parse_junit;
use taco_exec::{Command, WorkKind};
use taco_node::launch::{LaunchEvent, LaunchHandle, LaunchSpec, LocalLauncher, RunReport, Snapshot, TaskLauncher};
use taco_session::GroupCrypto as _;
use taco_term::Terminal;
use taco_ui::widgets::{InputState, TreeState};
use taco_ui::{Cx, Entity};

use crate::app::{App, Problem};
use crate::panels::Panel;
use crate::session::Command as SessionCommand;
use config::{TaskDef, Tasks};
use cucumber::CucumberParser;
use model::{Kind, Location, Model, Status, StepRow};
use web_time::Instant;

/// Columns of the output grid: the width of the terminal a node gives a task.
const GRID_COLS: usize = 200;
const GRID_ROWS: usize = 40;

/// What a widget or a command asks of the tasks.
#[derive(Clone, Debug, PartialEq)]
pub enum TaskMsg {
    /// Run the task with this index in the list the panel offers.
    Run(usize),
    /// Ctrl+C for the task that runs.
    Stop,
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

/// A run in flight.
struct ActiveRun {
    planned: Planned,
    /// Set once the snapshot is known and the launcher has the task.
    handle: Option<LaunchHandle>,
    /// Waiting for the session's snapshot before the launch.
    snapshotting: bool,
    launcher: Arc<dyn TaskLauncher>,
    stream: StructuredStream,
    cucumber: CucumberParser,
    /// The unfinished line of text, for the readers that work on lines.
    line: Vec<u8>,
    started: Instant,
    place: Option<String>,
    why_here: String,
    stop_asked: bool,
    /// Compiler diagnostics of this run, replacing the ones of the last.
    problems: Vec<Problem>,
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
    /// The slot the file and the sources were read for.
    pub loaded_for: Option<usize>,
    pub has_cargo: bool,
    pub launcher: Option<Arc<dyn TaskLauncher>>,
    run: Option<ActiveRun>,
    pub last: Option<Outcome>,
    /// Why the last run was placed where it was.
    pub last_why: String,
    pub grid: Rc<RefCell<Terminal>>,
    /// Lines the view is scrolled back from the end.
    pub back: Rc<Cell<usize>>,
    pub why_open: bool,
    /// Compiler diagnostics shown in the Problems panel.
    pub diagnostics: Vec<Problem>,
    pub model: Model,
    queue: VecDeque<Planned>,
    pub tree: Entity<TreeState>,
    pub filter: Entity<InputState>,
    pub junit: Entity<InputState>,
    /// The filter the tree was last built with.
    pub filter_seen: String,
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
            run: None,
            last: None,
            last_why: String::new(),
            grid: Rc::new(RefCell::new(Terminal::new(GRID_COLS, GRID_ROWS))),
            back: Rc::new(Cell::new(0)),
            why_open: true,
            diagnostics: Vec::new(),
            model: Model::default(),
            queue: VecDeque::new(),
            tree: cx.new_entity(TreeState::default()),
            filter: cx.new_entity(InputState::new("")),
            junit: cx.new_entity(InputState::new("")),
            filter_seen: String::new(),
            notice: None,
        }
    }

    pub(crate) fn running(&self) -> bool {
        self.run.is_some()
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
    /// The launcher the host gave: a node of the group. Without one a desktop runs tasks itself.
    pub fn set_task_launcher(&mut self, launcher: Arc<dyn TaskLauncher>) {
        self.tasks.launcher = Some(launcher);
    }

    /// The launcher for this run: the group's, else this device's when it can run programs.
    fn pick_launcher(&mut self) -> Option<Arc<dyn TaskLauncher>> {
        if let Some(l) = &self.tasks.launcher {
            return Some(l.clone());
        }
        if cfg!(any(target_os = "android", target_arch = "wasm32")) {
            return None;
        }
        let local: Arc<dyn TaskLauncher> = Arc::new(LocalLauncher::new("local"));
        Some(local)
    }

    /// Reads `.taco/tasks.toml` and looks for the project's files when the active workspace
    /// changed.
    pub(crate) fn tasks_load(&mut self, force: bool) {
        if !force && self.tasks.loaded_for == Some(self.active) {
            return;
        }
        let Some(slot) = self.slots.get(self.active) else { return };
        let ws = slot.primary_ws();
        let text = ws.read(Path::new(".taco/tasks.toml")).ok().map(|b| String::from_utf8_lossy(&b).into_owned());
        let (file, problems) = text.as_deref().map(config::parse).unwrap_or_default();
        self.tasks.has_cargo = ws.read(Path::new("Cargo.toml")).is_ok();
        self.tasks.file = file;
        self.tasks.file_problems = problems;
        self.tasks.loaded_for = Some(self.active);
    }

    /// The tasks the panel offers.
    pub(crate) fn task_defs(&self) -> Vec<TaskDef> {
        config::offered(&self.tasks.file, self.tasks.has_cargo)
    }

    pub(crate) fn handle_tasks(&mut self, cx: &mut Cx, msg: TaskMsg) {
        self.tasks_load(false);
        match msg {
            TaskMsg::Run(i) => {
                let Some(def) = self.task_defs().get(i).cloned() else { return };
                self.tasks.model.elapsed_ms = None;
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
                self.begin_run(cx, planned);
            }
            TaskMsg::Stop => self.stop_run(cx),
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

    fn begin_plan(&mut self, cx: &mut Cx, mut plan: Vec<Planned>) {
        self.show_panel(cx, Panel::Tests);
        self.tasks.model.elapsed_ms = None;
        if plan.is_empty() {
            return;
        }
        let first = plan.remove(0);
        self.tasks.queue = plan.into();
        if !self.begin_run(cx, first) {
            self.tasks.queue.clear();
        }
    }

    // ---- the run ----

    /// Starts `planned`. False when something is running already or nothing can run it.
    fn begin_run(&mut self, cx: &mut Cx, planned: Planned) -> bool {
        self.tasks_load(false);
        self.tasks.notice = None;
        if self.tasks.run.is_some() {
            self.tasks.notice = Some("A task is running. Stop it first, or wait for it to end.".into());
            return false;
        }
        let active_file = self.active_buffer_id(cx);
        let Some(root) = self.slots.get(self.active).and_then(|s| s.root_for_path(active_file.as_deref())) else {
            self.tasks.notice =
                Some("This workspace is not a folder on this device, so no task can start from it.".into());
            return false;
        };
        let Some(launcher) = self.pick_launcher() else {
            self.tasks.notice = Some(
                "This device cannot run tasks itself and has no node of a group to run them. Join a group with \
                 a node (Device: Join a group), then run the task again."
                    .into(),
            );
            return false;
        };
        let dirty = self.dirty_count(cx);
        // Fresh output and fresh results for what runs now.
        *self.tasks.grid.borrow_mut() = Terminal::new(GRID_COLS, GRID_ROWS);
        self.tasks.back.set(0);
        match &planned.what {
            What::Task => {}
            What::Rust(ids) => self.tasks.model.begin(ids.as_deref(), Some(Kind::Rust), None),
            What::Scenarios(ids) => self.tasks.model.begin(ids.as_deref(), Some(Kind::Scenario), None),
        }
        if planned.diagnostics {
            self.tasks.diagnostics.clear();
            self.refresh_problems(cx);
        }
        let mut run = ActiveRun {
            planned: planned.clone(),
            handle: None,
            snapshotting: false,
            launcher: launcher.clone(),
            stream: StructuredStream::new(PathRewriter::unrooted()),
            cucumber: CucumberParser::default(),
            line: Vec::new(),
            started: Instant::now(),
            place: None,
            why_here: String::new(),
            stop_asked: false,
            problems: Vec::new(),
        };
        let note = if launcher.needs_snapshot() {
            format!("{} on {}, announced with the session's snapshot\r\n", planned.name, launcher.place())
        } else if dirty > 0 {
            format!("{} on {}; {dirty} unsaved files are not part of this run\r\n", planned.name, launcher.place())
        } else {
            format!("{} on {}\r\n", planned.name, launcher.place())
        };
        self.tasks.grid.borrow_mut().feed(note.as_bytes());
        let snapshot_wanted = launcher.needs_snapshot();
        let session_open = self.session().is_some_and(|s| s.writable());
        if snapshot_wanted && session_open {
            // The coordinator pushes the working state, unsaved buffers included, and answers
            // with the commit; the task is launched then (`tasks_snapshot`).
            run.snapshotting = true;
            if let Some(slot) = self.slots.get_mut(self.active).and_then(|s| s.session.as_mut()) {
                slot.client.send(SessionCommand::SnapshotNow);
            }
            self.tasks.run = Some(run);
        } else {
            self.tasks.run = Some(run);
            if snapshot_wanted {
                self.tasks.grid.borrow_mut().feed(
                    b"No session is open on this device: the task runs on HEAD of the project, not on unsaved work\r\n",
                );
            }
            self.launch(cx, root, Snapshot::Head);
        }
        cx.request_frame_at(cx.now() + 0.05);
        true
    }

    /// The session answered `SnapshotNow`: launch the waiting task on that commit.
    pub(crate) fn tasks_snapshot(&mut self, cx: &mut Cx, result: Result<Option<taco_session::SnapshotInfo>, String>) {
        let waiting = self.tasks.run.as_ref().is_some_and(|r| r.snapshotting);
        if !waiting {
            if let Err(e) = result {
                self.say(format!("Snapshot failed: {e}"));
            }
            return;
        }
        let Some(root) = self.slots.get(self.active).and_then(|s| s.root.clone()) else { return };
        let group = self.identity.as_ref().map(|i| i.crypto().group().to_owned());
        let head = taco_session::local::LocalRepo::open(&root).ok().and_then(|r| r.head().ok());
        let branch = head.as_ref().and_then(|h| h.branch.clone()).unwrap_or_else(|| "detached".into());
        let wip = group.map(|g| format!("refs/taco/{g}/wip/{branch}"));
        let last = self.session().and_then(|s| s.status.as_ref()).and_then(|s| s.last_snapshot);
        let snapshot = match result {
            Ok(Some(info)) => Snapshot::Commit { id: info.commit.to_string(), refname: wip },
            // Nothing changed since the last snapshot: that one is the working state.
            Ok(None) => match (last, head.as_ref().and_then(|h| h.commit)) {
                (Some(last), _) => Snapshot::Commit { id: last.to_string(), refname: wip },
                (None, Some(commit)) => Snapshot::Commit { id: commit.to_string(), refname: None },
                (None, None) => Snapshot::Head,
            },
            Err(e) => {
                self.tasks
                    .grid
                    .borrow_mut()
                    .feed(format!("Snapshot failed ({e}): the task runs on HEAD\r\n").as_bytes());
                Snapshot::Head
            }
        };
        if let Some(run) = self.tasks.run.as_mut() {
            run.snapshotting = false;
        }
        self.launch(cx, root, snapshot);
    }

    fn launch(&mut self, cx: &mut Cx, root: std::path::PathBuf, snapshot: Snapshot) {
        let Some(run) = self.tasks.run.as_ref() else { return };
        let name = self.slots.get(self.active).map(|s| s.name.clone()).unwrap_or_default();
        let token = self.settings.session_token();
        let spec = LaunchSpec {
            project: name,
            kind: run.planned.kind,
            command: run.planned.command.clone(),
            root,
            snapshot,
            remote: self.settings.session_remote.clone(),
            token,
            pin: run.planned.pin.clone(),
        };
        let launcher = run.launcher.clone();
        match launcher.launch(spec) {
            Ok(handle) => {
                if let Some(run) = self.tasks.run.as_mut() {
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
                self.finish_run(cx, report);
            }
        }
    }

    fn stop_run(&mut self, cx: &mut Cx) {
        let Some(run) = self.tasks.run.as_mut() else { return };
        run.stop_asked = true;
        let started = run.handle.is_some();
        if let Some(h) = &run.handle {
            h.cancel();
        }
        self.tasks.queue.clear();
        if started {
            self.tasks.grid.borrow_mut().feed(b"^C\r\n");
        } else {
            // Still waiting for the snapshot: nothing started yet.
            let report = RunReport {
                exit_code: 130,
                cancelled: true,
                elapsed_ms: 0,
                node: None,
                why_here: String::new(),
                error: None,
            };
            self.finish_run(cx, report);
        }
    }

    /// Reads what the launcher sent since the last frame, and keeps the tree open for a filter.
    /// Called every frame.
    pub(crate) fn pump_tasks(&mut self, cx: &mut Cx) {
        let filter = cx.read(&self.tasks.filter, |i| i.text.clone());
        if filter != self.tasks.filter_seen {
            self.tasks.filter_seen.clone_from(&filter);
            if !filter.is_empty() {
                let ids = Model::folder_ids(&self.tasks.model.tree(&filter));
                cx.update(&self.tasks.tree, |t, _| t.expanded.extend(ids));
            }
            cx.notify();
        }
        let events: Vec<LaunchEvent> = match self.tasks.run.as_ref() {
            None => return,
            Some(run) => match &run.handle {
                Some(h) => h.events.try_iter().collect(),
                None => {
                    cx.request_frame_at(cx.now() + 0.1);
                    return;
                }
            },
        };
        let mut done = None;
        for event in events {
            match event {
                LaunchEvent::Placed { node, why_here } => {
                    if let Some(run) = self.tasks.run.as_mut() {
                        run.place.clone_from(&node);
                        run.why_here = why_here;
                    }
                    self.tasks.model.place = node;
                }
                LaunchEvent::Output(bytes) => self.on_output(&bytes),
                LaunchEvent::Done(report) => {
                    done = Some(report);
                    break;
                }
            }
        }
        // Asking the group may have to dial a device that slept: the status bar says so once.
        if self.tasks.run.as_ref().is_some_and(|r| r.place.is_none()) {
            self.say_connecting_once("task");
        }
        match done {
            Some(report) => self.finish_run(cx, report),
            None => cx.request_frame_at(cx.now() + 0.05),
        }
        cx.notify();
    }

    fn on_output(&mut self, bytes: &[u8]) {
        let Some(run) = self.tasks.run.as_mut() else { return };
        let items = run.stream.push(bytes);
        self.on_items(items);
    }

    fn on_items(&mut self, items: Vec<Item>) {
        let Some(run) = self.tasks.run.as_mut() else { return };
        let place = run.place.clone();
        for item in items {
            match item {
                Item::Text(bytes) => {
                    self.tasks.grid.borrow_mut().feed(&bytes);
                    run.line.extend_from_slice(&bytes);
                    while let Some(end) = run.line.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = run.line.drain(..=end).collect();
                        let line = String::from_utf8_lossy(&line).into_owned();
                        match run.planned.what {
                            What::Rust(_) => self.tasks.model.note_text(&line),
                            What::Scenarios(_) => {
                                if let Some(s) = run.cucumber.push_line(&line) {
                                    apply_scenario(&mut self.tasks.model, &s, place.as_deref());
                                }
                            }
                            What::Task => {}
                        }
                    }
                }
                Item::Test(event) => {
                    if matches!(run.planned.what, What::Rust(_)) {
                        self.tasks.model.apply(&event, place.as_deref());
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

    fn finish_run(&mut self, cx: &mut Cx, report: RunReport) {
        self.connecting_over("task");
        // Whatever the stream still held, and the last scenario.
        let rest = self.tasks.run.as_mut().map(|r| r.stream.finish()).unwrap_or_default();
        self.on_items(rest);
        let Some(mut run) = self.tasks.run.take() else { return };
        if let Some(s) = run.cucumber.finish() {
            apply_scenario(&mut self.tasks.model, &s, run.place.as_deref());
        }
        let node = report.node.clone().or_else(|| run.place.clone());
        let before = self.tasks.model.elapsed_ms.unwrap_or(0);
        self.tasks.model.elapsed_ms = Some(before + report.elapsed_ms);
        if node.is_some() {
            self.tasks.model.place.clone_from(&node);
        }
        if !report.why_here.is_empty() {
            run.why_here.clone_from(&report.why_here);
        }
        self.tasks.last_why = std::mem::take(&mut run.why_here);
        // Tests that were running when the run ended did not finish.
        self.tasks.model.settle_running();
        if run.planned.diagnostics {
            self.tasks.diagnostics = std::mem::take(&mut run.problems);
            self.refresh_problems(cx);
        }
        let outcome = Outcome {
            name: run.planned.name.clone(),
            exit_code: report.exit_code,
            cancelled: report.cancelled || run.stop_asked,
            elapsed_ms: report.elapsed_ms,
            node,
            error: report.error.clone(),
        };
        let line = outcome.describe();
        self.tasks.grid.borrow_mut().feed(format!("\r\n[{line}]\r\n").as_bytes());
        self.say(line);
        self.open_folders(cx);
        let ok = outcome.error.is_none() && !outcome.cancelled;
        self.tasks.last = Some(outcome);
        // The next part of a plan runs after a part that ended, failing tests included.
        if ok && let Some(next) = self.tasks.queue.pop_front() {
            self.begin_run(cx, next);
        } else {
            self.tasks.queue.clear();
        }
        cx.notify();
    }

    // ---- the test explorer ----

    /// Finds the tests and scenarios of the project in its files. Results already known stay.
    pub(crate) fn tests_discover(&mut self, cx: &mut Cx) {
        self.tasks_load(false);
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

fn apply_scenario(model: &mut Model, s: &cucumber::ScenarioResult, place: Option<&str>) {
    // The case whose scenario name matches; the feature file is not in the output.
    let id = model
        .cases()
        .iter()
        .find(|c| {
            c.kind == Kind::Scenario && c.leaf == s.name && c.path.first().is_some_and(|p| p.starts_with(&s.feature))
        })
        .map(|c| c.id.clone());
    if let Some(id) = id {
        model.apply_scenario(&id, s.status, &s.output, place, &s.steps);
    }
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
}
