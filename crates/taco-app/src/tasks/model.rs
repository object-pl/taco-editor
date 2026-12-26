//! The results of the test explorer: every test the project has (found in the sources, reported
//! by a run or imported from JUnit XML) with its status, duration, output and source link, and
//! the tree they are shown in.

use std::collections::{BTreeMap, HashMap};

use taco_exec::testevents::{TestEvent, TestStatus};
use taco_ui::icons::{Icon, IconTone};
use taco_ui::widgets::TreeNode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    NotRun,
    Running,
    Passed,
    Failed,
    Ignored,
}

impl Status {
    pub fn word(self) -> &'static str {
        match self {
            Status::NotRun => "not run",
            Status::Running => "running",
            Status::Passed => "passed",
            Status::Failed => "FAILED",
            Status::Ignored => "ignored",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Rust,
    Scenario,
}

/// One step of a scenario, with how it went in the last run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRow {
    /// The keyword and the text, as printed.
    pub text: String,
    /// Its line in the feature file, counting from 1.
    pub line: usize,
    pub status: Status,
}

/// A line in a file of the project; `line` and `column` count from 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub path: String,
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Debug)]
pub struct Case {
    /// What a run is asked for: a libtest name, or a scenario's name.
    pub id: String,
    pub kind: Kind,
    /// The folders above the test in the tree, and its own label.
    pub path: Vec<String>,
    pub leaf: String,
    pub status: Status,
    pub seconds: Option<f64>,
    /// The failure message and the output the test captured.
    pub output: String,
    /// Where the test is defined.
    pub defined: Option<Location>,
    /// Where it failed (the panic location), when it did.
    pub failed_at: Option<Location>,
    /// The node that ran it.
    pub place: Option<String>,
    /// The steps of a scenario.
    pub steps: Vec<StepRow>,
    /// The run that made this test running, so settling one run leaves the others alone.
    running_in: Option<u64>,
}

impl Case {
    /// Where to take the user when the test is opened: the failure first.
    pub fn target(&self) -> Option<&Location> {
        self.failed_at.as_ref().or(self.defined.as_ref())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub passed: usize,
    pub failed: usize,
    pub ignored: usize,
    pub not_run: usize,
    pub running: usize,
}

impl Counts {
    pub fn add(&mut self, status: Status) {
        match status {
            Status::Passed => self.passed += 1,
            Status::Failed => self.failed += 1,
            Status::Ignored => self.ignored += 1,
            Status::NotRun => self.not_run += 1,
            Status::Running => self.running += 1,
        }
    }
}

/// How a run of the Tasks panel stands, for the row that shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunPhase {
    Snapshotting,
    Running,
    Stopping,
    Waiting,
    Passed,
    Failed,
    Stopped,
    NotRun,
}

impl RunPhase {
    pub fn word(self) -> &'static str {
        match self {
            RunPhase::Snapshotting => "taking a snapshot",
            RunPhase::Running => "running",
            RunPhase::Stopping => "stopping",
            RunPhase::Waiting => "waiting",
            RunPhase::Passed => "passed",
            RunPhase::Failed => "FAILED",
            RunPhase::Stopped => "stopped",
            RunPhase::NotRun => "not run",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, RunPhase::Snapshotting | RunPhase::Running | RunPhase::Stopping)
    }
}

/// One run as the results panel shows it: its own name, state, place, time and test counts.
#[derive(Clone, Debug, PartialEq)]
pub struct RunSummary {
    pub id: u64,
    pub name: String,
    pub phase: RunPhase,
    pub elapsed_ms: u64,
    pub place: Option<String>,
    pub counts: Counts,
}

impl RunSummary {
    /// The line of this run alone: status, place, duration and its own counters.
    pub fn line(&self) -> String {
        if self.phase == RunPhase::Waiting {
            return format!("{}: {}", self.name, self.phase.word());
        }
        let place = self.place.as_deref().map(|p| format!(" on {p}")).unwrap_or_default();
        let time = if self.phase.is_active() {
            format!("{} s", self.elapsed_ms / 1000)
        } else {
            format!("{:.1} s", self.elapsed_ms as f64 / 1000.0)
        };
        let n = self.counts;
        let mut s = format!("{}: {}{place}, {time}", self.name, self.phase.word());
        if n.passed + n.failed + n.ignored + n.running > 0 {
            s.push_str(&format!(
                " ({} passed, {} failed, {} ignored, {} running)",
                n.passed, n.failed, n.ignored, n.running
            ));
        }
        s
    }
}

#[derive(Default)]
pub struct Model {
    cases: Vec<Case>,
    index: HashMap<String, usize>,
    /// Each run's own case statuses, so a later run taking a case over leaves earlier runs' counts intact.
    runs: HashMap<u64, HashMap<String, Status>>,
    /// The group of the tests the run is in now (from cargo's `Running` lines).
    suite: String,
    /// Where the last run executed.
    pub place: Option<String>,
    /// Wall time of the last run, in milliseconds.
    pub elapsed_ms: Option<u64>,
    /// Bumped on every change, so a view can tell.
    pub version: u64,
}

/// The tree path and label of a Rust test name in a suite.
fn rust_path(suite: &str, id: &str) -> (Vec<String>, String) {
    let mut parts: Vec<&str> = id.split("::").collect();
    let leaf = parts.pop().unwrap_or(id).to_owned();
    let mut path = vec![if suite.is_empty() { "tests".to_owned() } else { suite.to_owned() }];
    path.extend(parts.into_iter().map(str::to_owned));
    (path, leaf)
}

/// nextest names a test `package::binary$test`. The group and the name of the test as the text of
/// cargo's runner gives them: `unit tests` for the library and the binaries of the package,
/// `tests/name.rs` for an integration test. A name without a binary is not nextest's.
fn nextest_name(name: &str) -> Option<(String, &str)> {
    let (binary, test) = name.split_once('$')?;
    let (package, target) = binary.split_once("::").unwrap_or((binary, binary));
    let suite = if target == package || target.starts_with("bin/") {
        "unit tests".to_owned()
    } else {
        format!("tests/{target}.rs")
    };
    Some((suite, test))
}

/// The case id of a Rust test name from libtest or nextest, shared between foreground and
/// background run counters.
fn rust_case_id<'a>(suite: &'a str, name: &'a str) -> (String, &'a str) {
    nextest_name(name).unwrap_or_else(|| (suite.to_owned(), name))
}

fn scenario_run_key(feature: &str, scenario: &str) -> String {
    format!("scenario:{feature}::{scenario}")
}

fn case_run_key(c: &Case) -> String {
    match c.kind {
        Kind::Rust => c.id.clone(),
        Kind::Scenario => {
            // The tree shows "Title (file.feature)"; the output of a run names only the title.
            let group = c.path.first().map_or("", String::as_str);
            scenario_run_key(group.rsplit_once(" (").map_or(group, |(title, _)| title), &c.leaf)
        }
    }
}

/// The panic location in the output of a failed test: `panicked at src/lib.rs:12:5:`.
pub fn panic_location(output: &str) -> Option<Location> {
    let rest = &output[output.find("panicked at ")? + "panicked at ".len()..];
    let line = rest.lines().next()?.trim().trim_end_matches(':');
    let (head, column) = line.rsplit_once(':')?;
    let (path, line_no) = head.rsplit_once(':')?;
    Some(Location { path: path.replace('\\', "/"), line: line_no.parse().ok()?, column: column.parse().ok()? })
}

impl Model {
    pub fn cases(&self) -> &[Case] {
        &self.cases
    }

    pub fn case(&self, i: usize) -> Option<&Case> {
        self.cases.get(i)
    }

    pub fn find(&self, id: &str) -> Option<&Case> {
        self.index.get(id).map(|&i| &self.cases[i])
    }

    pub fn is_empty(&self) -> bool {
        self.cases.is_empty()
    }

    /// Clears the test cases and summary of the previous workspace while keeping per-run counts.
    pub(crate) fn clear_project(&mut self) {
        self.cases.clear();
        self.index.clear();
        self.suite.clear();
        self.place = None;
        self.elapsed_ms = None;
        self.touch();
    }

    /// Records a test event for a background workspace's run so its row counter stays accurate
    /// without adding its tests to the active workspace's Test explorer.
    pub(crate) fn apply_for_background_run(&mut self, run_id: u64, event: &TestEvent) {
        match event {
            TestEvent::Started { name } => {
                let (_, id) = rust_case_id("", name);
                self.runs.entry(run_id).or_default().insert(id.to_owned(), Status::Running);
            }
            TestEvent::Finished { name, status, .. } => {
                let (_, id) = rust_case_id("", name);
                let st = match status {
                    TestStatus::Passed => Status::Passed,
                    TestStatus::Failed => Status::Failed,
                    TestStatus::Ignored => Status::Ignored,
                };
                self.runs.entry(run_id).or_default().insert(id.to_owned(), st);
            }
            TestEvent::SuiteStarted { .. } | TestEvent::SuiteFinished { .. } => {}
        }
    }

    pub(crate) fn apply_background_scenario_for_run(&mut self, run_id: u64, feature: &str, name: &str, status: Status) {
        self.runs.entry(run_id).or_default().insert(scenario_run_key(feature, name), status);
    }

    fn other_running_owner(&self, except_run: Option<u64>, key: &str) -> Option<u64> {
        self.runs
            .iter()
            .find_map(|(&r, m)| (Some(r) != except_run && m.get(key) == Some(&Status::Running)).then_some(r))
    }

    fn touch(&mut self) {
        self.version += 1;
    }

    /// The case with this id, added when new.
    fn ensure(&mut self, id: &str, kind: Kind, path: Vec<String>, leaf: String) -> usize {
        if let Some(&i) = self.index.get(id) {
            return i;
        }
        let i = self.cases.len();
        self.cases.push(Case {
            id: id.to_owned(),
            kind,
            path,
            leaf,
            status: Status::NotRun,
            seconds: None,
            output: String::new(),
            defined: None,
            failed_at: None,
            place: None,
            steps: Vec::new(),
            running_in: None,
        });
        self.index.insert(id.to_owned(), i);
        self.touch();
        i
    }

    /// A Rust test found in the sources. It stays "not run" until a run reports it.
    pub fn add_defined(&mut self, id: &str, suite: &str, at: Location) {
        let (path, leaf) = rust_path(suite, id);
        let i = self.ensure(id, Kind::Rust, path, leaf);
        self.cases[i].defined = Some(at);
        self.touch();
    }

    /// A scenario found in a feature file.
    pub fn add_scenario(&mut self, feature: &str, scenario: &str, at: Location, steps: Vec<StepRow>) {
        let id = format!("{}::{scenario}", at.path);
        let i = self.ensure(&id, Kind::Scenario, vec![feature.to_owned()], scenario.to_owned());
        self.cases[i].defined = Some(at);
        self.cases[i].steps = steps;
        self.touch();
    }

    /// The id of the scenario case `scenario` of the feature at `path`.
    pub fn scenario_id(path: &str, scenario: &str) -> String {
        format!("{path}::{scenario}")
    }

    /// Starts a plan of one run. Tests another run is executing keep their running status.
    pub(crate) fn begin_for_run(
        &mut self,
        run_id: u64,
        ids: Option<&[String]>,
        kind: Option<Kind>,
        place: Option<&str>,
    ) {
        let run_cases = self.runs.entry(run_id).or_default();
        for c in &mut self.cases {
            let selected = match ids {
                Some(ids) => ids.iter().any(|i| i == &c.id),
                None => kind.is_none_or(|k| k == c.kind),
            };
            if !selected || c.status == Status::Running && c.running_in.is_some_and(|owner| owner != run_id) {
                continue;
            }
            c.status = Status::NotRun;
            c.seconds = None;
            c.output.clear();
            for s in &mut c.steps {
                s.status = Status::NotRun;
            }
            c.failed_at = None;
            c.place = None;
            c.running_in = None;
            run_cases.insert(case_run_key(c), Status::NotRun);
        }
        self.place = place.map(str::to_owned);
        self.touch();
    }

    /// The group named by a `Running ...` line of cargo, if the line is one.
    pub fn suite_of_line(line: &str) -> Option<String> {
        let line = strip_escapes(line);
        let rest = line.trim().strip_prefix("Running ")?;
        let target = rest.split(" (").next().unwrap_or(rest).trim();
        let target = target.strip_prefix("tests ").unwrap_or(target);
        Some(match target.strip_prefix("unittests") {
            Some(_) => "unit tests".to_owned(),
            None => target.to_owned(),
        })
    }

    /// A line of the run's text: the `Running ...` lines of cargo name the group of the tests
    /// that follow.
    pub fn note_text(&mut self, line: &str) {
        if let Some(suite) = Self::suite_of_line(line) {
            self.suite = suite;
        }
    }

    pub fn apply(&mut self, event: &TestEvent, place: Option<&str>) {
        let suite = self.suite.clone();
        self.apply_with_suite(event, place, &suite, None);
    }

    /// Applies an event of a run whose cargo suite lives with the run, not with the model, so
    /// two runs of different binaries can overlap. `run_id` owns the running status.
    pub(crate) fn apply_for_run(&mut self, run_id: u64, event: &TestEvent, place: Option<&str>, suite: &str) {
        self.apply_with_suite(event, place, suite, Some(run_id));
    }

    fn apply_with_suite(&mut self, event: &TestEvent, place: Option<&str>, suite: &str, run_id: Option<u64>) {
        if let Some(p) = place {
            self.place = Some(p.to_owned());
        }
        match event {
            TestEvent::Started { name } => {
                let (suite, name) = rust_case_id(suite, name);
                let (path, leaf) = rust_path(&suite, name);
                let i = self.ensure_rust(name, path, leaf);
                self.cases[i].status = Status::Running;
                self.cases[i].running_in = run_id;
                if let Some(r) = run_id {
                    self.runs.entry(r).or_default().insert(self.cases[i].id.clone(), Status::Running);
                }
                self.cases[i].place = place.map(str::to_owned);
            }
            TestEvent::Finished { name, status, seconds, detail } => {
                let (suite, name) = rust_case_id(suite, name);
                let (path, leaf) = rust_path(&suite, name);
                let i = self.ensure_rust(name, path, leaf);
                let st = match status {
                    TestStatus::Passed => Status::Passed,
                    TestStatus::Failed => Status::Failed,
                    TestStatus::Ignored => Status::Ignored,
                };
                let key = self.cases[i].id.clone();
                if let Some(r) = run_id {
                    self.runs.entry(r).or_default().insert(key.clone(), st);
                }
                let other_owner = self.other_running_owner(run_id, &key);
                let c = &mut self.cases[i];
                if let Some(owner) = other_owner {
                    c.status = Status::Running;
                    c.running_in = Some(owner);
                } else {
                    c.status = st;
                    c.running_in = None;
                }
                c.seconds = *seconds;
                c.place = place.map(str::to_owned);
                if let Some(d) = detail {
                    c.output.clone_from(d);
                    if *status == TestStatus::Failed {
                        c.failed_at = panic_location(d);
                    }
                }
            }
            TestEvent::SuiteStarted { .. } | TestEvent::SuiteFinished { .. } => {}
        }
        self.touch();
    }

    /// A test reported by a run: the case of the same name when there is one, so the tree has
    /// one place per test.
    fn ensure_rust(&mut self, id: &str, path: Vec<String>, leaf: String) -> usize {
        self.ensure(id, Kind::Rust, path, leaf)
    }

    pub(crate) fn apply_scenario_for_run(
        &mut self,
        run_id: u64,
        id: &str,
        status: Status,
        output: &str,
        place: Option<&str>,
        steps: &[(String, Status)],
    ) {
        let Some(&i) = self.index.get(id) else { return };
        let c = &mut self.cases[i];
        let key = case_run_key(c);
        c.status = status;
        c.output = output.to_owned();
        c.place = place.map(str::to_owned);
        c.running_in = None;
        self.runs.entry(run_id).or_default().insert(key, status);
        for (row, (_, st)) in c.steps.iter_mut().zip(steps) {
            row.status = *st;
        }
        self.touch();
    }

    /// Imports the events of a JUnit file as if they had been run.
    pub fn import(&mut self, events: &[TestEvent], suite: &str) {
        let keep = std::mem::replace(&mut self.suite, suite.to_owned());
        for e in events {
            self.apply(e, None);
        }
        self.suite = keep;
    }

    /// One run ended: only the tests that run still had running are settled; tests another
    /// run has in flight stay running.
    pub fn settle_running_for(&mut self, run_id: u64) {
        if let Some(run_cases) = self.runs.get_mut(&run_id) {
            for st in run_cases.values_mut() {
                if *st == Status::Running {
                    *st = Status::NotRun;
                }
            }
        }
        let mut updates: Vec<(usize, Option<u64>)> = Vec::new();
        for (i, c) in self.cases.iter().enumerate() {
            if c.status == Status::Running && c.running_in == Some(run_id) {
                updates.push((i, self.other_running_owner(Some(run_id), &case_run_key(c))));
            }
        }
        for (i, owner) in updates {
            match owner {
                Some(other) => self.cases[i].running_in = Some(other),
                None => {
                    self.cases[i].status = Status::NotRun;
                    self.cases[i].running_in = None;
                }
            }
        }
        self.touch();
    }

    pub(crate) fn forget_run(&mut self, run_id: u64) {
        self.runs.remove(&run_id);
    }

    pub fn counts(&self) -> Counts {
        let mut n = Counts::default();
        for c in &self.cases {
            n.add(c.status);
        }
        n
    }

    /// The counts of the cases the run `run_id` touched, kept with that run even after a later run
    /// takes any of those cases over.
    pub fn counts_for_run(&self, run_id: u64) -> Counts {
        let mut n = Counts::default();
        if let Some(run_cases) = self.runs.get(&run_id) {
            for &status in run_cases.values() {
                n.add(status);
            }
        }
        n
    }

    pub fn failed_ids(&self, kind: Kind) -> Vec<String> {
        self.cases.iter().filter(|c| c.kind == kind && c.status == Status::Failed).map(|c| c.id.clone()).collect()
    }

    /// The summary line: counts, place and time.
    pub fn summary(&self) -> String {
        let n = self.counts();
        let mut s = format!("{} passed, {} failed, {} ignored, {} not run", n.passed, n.failed, n.ignored, n.not_run);
        if n.running > 0 {
            s.push_str(&format!(", {} running", n.running));
        }
        if let Some(p) = &self.place {
            s.push_str(&format!(", on {p}"));
        }
        if let Some(ms) = self.elapsed_ms {
            s.push_str(&format!(", {:.1} s", ms as f64 / 1000.0));
        }
        s
    }

    fn matches(c: &Case, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let q = query.to_lowercase();
        c.id.to_lowercase().contains(&q) || c.status.word().to_lowercase() == q
    }

    /// The tree of folders (suites and modules) and tests that match `filter`. Node ids are
    /// `d:` and the folder's path for folders, `t:` and the case's index for tests.
    pub fn tree(&self, filter: &str) -> Vec<TreeNode> {
        #[derive(Default)]
        struct Dir {
            dirs: BTreeMap<String, Dir>,
            cases: Vec<usize>,
        }
        let mut root = Dir::default();
        for (i, c) in self.cases.iter().enumerate() {
            if !Self::matches(c, filter) {
                continue;
            }
            let mut dir = &mut root;
            for part in &c.path {
                dir = dir.dirs.entry(part.clone()).or_default();
            }
            dir.cases.push(i);
        }
        fn count(dir: &Dir, cases: &[Case]) -> (usize, usize) {
            let mut total = dir.cases.len();
            let mut failed = dir.cases.iter().filter(|&&i| cases[i].status == Status::Failed).count();
            for d in dir.dirs.values() {
                let (t, f) = count(d, cases);
                total += t;
                failed += f;
            }
            (total, failed)
        }
        fn build(dir: &Dir, prefix: &str, cases: &[Case]) -> Vec<TreeNode> {
            let mut out = Vec::new();
            for (name, d) in &dir.dirs {
                let id = format!("{prefix}{name}");
                let (total, failed) = count(d, cases);
                let label = if failed > 0 {
                    format!("{name}  ({total} tests, {failed} failed)")
                } else {
                    format!("{name}  ({total} tests)")
                };
                out.push(TreeNode::folder(&format!("d:{id}"), &label, build(d, &format!("{id}\u{1}"), cases)));
            }
            for &i in &dir.cases {
                let c = &cases[i];
                let time = c.seconds.map(|s| format!("  {s:.2} s")).unwrap_or_default();
                let label = format!("{}  {}{time}", c.status.word(), c.leaf);
                let (icon, tone) = status_icon(c.status);
                if c.steps.is_empty() {
                    out.push(TreeNode::file(&format!("t:{i}"), &label).with_icon_tone(icon, tone));
                } else {
                    let steps = c
                        .steps
                        .iter()
                        .enumerate()
                        .map(|(k, s)| {
                            let (si, st) = status_icon(s.status);
                            TreeNode::file(&format!("s:{i}:{k}"), &format!("{}  {}", s.status.word(), s.text))
                                .with_icon_tone(si, st)
                        })
                        .collect();
                    out.push(TreeNode::folder(&format!("t:{i}"), &label, steps).with_icon_tone(icon, tone));
                }
            }
            out
        }
        build(&root, "", &self.cases)
    }

    /// Ids of every folder in a tree built with `filter`, to open them all.
    pub fn folder_ids(nodes: &[TreeNode]) -> Vec<String> {
        let mut out = Vec::new();
        for n in nodes {
            if n.folder {
                out.push(n.id.clone());
                out.extend(Self::folder_ids(&n.children));
            }
        }
        out
    }
}

fn status_icon(status: Status) -> (Icon, IconTone) {
    match status {
        Status::Passed => (Icon::Check, IconTone::Cue),
        Status::Failed => (Icon::Close, IconTone::Note),
        Status::Running => (Icon::Connecting, IconTone::Cue),
        Status::Ignored => (Icon::Paused, IconTone::Disabled),
        Status::NotRun => (Icon::Minimize, IconTone::Disabled),
    }
}

/// Removes terminal escape sequences from a line of text.
pub fn strip_escapes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for n in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&n) {
                        break;
                    }
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finished(name: &str, status: TestStatus, detail: Option<&str>) -> TestEvent {
        TestEvent::Finished { name: name.into(), status, seconds: Some(0.25), detail: detail.map(str::to_owned) }
    }

    #[test]
    fn the_panic_location_is_read_from_the_output() {
        let out = "thread 'tests::adds' (4242) panicked at src/lib.rs:12:5:\nassertion failed\n";
        assert_eq!(panic_location(out), Some(Location { path: "src/lib.rs".into(), line: 12, column: 5 }));
        let win = "thread 'x' panicked at C:\\work\\p\\src\\a.rs:3:9:\nboom";
        assert_eq!(panic_location(win).unwrap().line, 3);
        assert!(panic_location("nothing here").is_none());
    }

    #[test]
    fn a_run_fills_the_model_and_the_tree_shows_status_and_failures() {
        let mut m = Model::default();
        m.note_text("\u{1b}[1m     Running\u{1b}[0m unittests src/lib.rs (target/debug/deps/demo-abc)");
        m.note_text("     Running unittests src/lib.rs (target/debug/deps/demo-abc)");
        m.apply(&TestEvent::Started { name: "math::adds".into() }, Some("node-a"));
        assert_eq!(m.counts().running, 1);
        m.apply(&finished("math::adds", TestStatus::Passed, None), Some("node-a"));
        m.apply(
            &finished("math::bad", TestStatus::Failed, Some("thread 'math::bad' panicked at src/math.rs:7:9:\nno")),
            Some("node-a"),
        );
        m.apply(&finished("skipped", TestStatus::Ignored, None), Some("node-a"));
        let n = m.counts();
        assert_eq!((n.passed, n.failed, n.ignored), (1, 1, 1));
        let bad = m.find("math::bad").unwrap();
        assert_eq!(bad.target().unwrap().line, 7);
        assert_eq!(bad.place.as_deref(), Some("node-a"));
        let tree = m.tree("");
        assert_eq!(tree[0].label, "unit tests  (3 tests, 1 failed)");
        let math = tree[0].children.iter().find(|n| n.label.starts_with("math")).expect("the math module");
        assert!(math.children.iter().any(|c| c.label.starts_with("FAILED  bad")), "{:?}", math.children);
        assert_eq!(m.failed_ids(Kind::Rust), ["math::bad"]);
        assert!(m.summary().contains("1 failed") && m.summary().contains("node-a"));
    }

    #[test]
    fn nextest_names_land_on_the_tests_found_in_the_sources() {
        // Names as `cargo nextest run --message-format libtest-json` prints them (nextest 0.9.152).
        let mut m = Model::default();
        m.add_defined("tests::adds", "unit tests", Location { path: "src/lib.rs".into(), line: 6, column: 1 });
        m.add_defined("integration_ok", "tests/it.rs", Location { path: "tests/it.rs".into(), line: 1, column: 1 });
        m.apply(&TestEvent::Started { name: "demo::demo$tests::adds".into() }, None);
        m.apply(&finished("demo::demo$tests::adds", TestStatus::Passed, None), None);
        m.apply(
            &finished("demo::demo$tests::fails_on_purpose", TestStatus::Failed, Some("panicked at src/lib.rs:8:29:\n")),
            None,
        );
        m.apply(&finished("demo::it$integration_ok", TestStatus::Passed, None), None);
        assert_eq!(m.cases().len(), 3, "{:?}", m.cases().iter().map(|c| &c.id).collect::<Vec<_>>());
        assert_eq!(m.find("tests::adds").unwrap().status, Status::Passed);
        assert_eq!(m.find("integration_ok").unwrap().status, Status::Passed);
        let failed = m.find("tests::fails_on_purpose").unwrap();
        assert_eq!(failed.path[0], "unit tests");
        assert_eq!(failed.target().unwrap().line, 8);
        assert_eq!(nextest_name("demo::bin/tool$main_works"), Some(("unit tests".to_owned(), "main_works")));
        assert_eq!(nextest_name("tests::adds"), None, "cargo's names have no binary");
    }

    #[test]
    fn the_filter_keeps_matching_tests_and_the_folders_above_them() {
        let mut m = Model::default();
        for (id, ok) in [("a::one", true), ("a::two", false), ("b::three", true)] {
            m.apply(&finished(id, if ok { TestStatus::Passed } else { TestStatus::Failed }, None), None);
        }
        let t = m.tree("three");
        assert_eq!(t.len(), 1);
        let failed = m.tree("failed");
        assert_eq!(Model::folder_ids(&failed).len(), 2, "{failed:?}");
        assert!(m.tree("zzz").is_empty());
    }

    #[test]
    fn a_defined_test_is_not_run_until_a_run_reports_it_and_begin_resets_only_what_runs() {
        let mut m = Model::default();
        m.add_defined("tests::x", "unit tests", Location { path: "src/lib.rs".into(), line: 3, column: 1 });
        m.add_defined("tests::y", "unit tests", Location { path: "src/lib.rs".into(), line: 9, column: 1 });
        assert_eq!(m.counts().not_run, 2);
        m.apply(&finished("tests::x", TestStatus::Passed, None), None);
        m.apply(&finished("tests::y", TestStatus::Failed, Some("panicked at src/lib.rs:10:5:\n")), None);
        assert_eq!(m.cases().len(), 2, "the run did not duplicate the defined tests");
        m.begin_for_run(0, Some(&["tests::y".to_owned()]), None, Some("n"));
        assert_eq!(
            (m.find("tests::x").unwrap().status, m.find("tests::y").unwrap().status),
            (Status::Passed, Status::NotRun)
        );
        assert_eq!(m.find("tests::y").unwrap().target().unwrap().line, 9, "back to the definition");
    }

    #[test]
    fn settling_one_run_leaves_another_runs_tests_running_and_counts_agree() {
        let mut m = Model::default();
        m.apply_for_run(1, &TestEvent::Started { name: "a::one".into() }, None, "unit tests");
        m.apply_for_run(2, &TestEvent::Started { name: "b::two".into() }, None, "unit tests");
        m.apply_for_run(1, &finished("a::done", TestStatus::Passed, None), None, "unit tests");
        assert_eq!(m.counts(), Counts { passed: 1, running: 2, ..Counts::default() });
        m.settle_running_for(1);
        assert_eq!(m.find("a::one").unwrap().status, Status::NotRun);
        assert_eq!(m.find("b::two").unwrap().status, Status::Running);
        assert_eq!(m.counts(), Counts { passed: 1, running: 1, not_run: 1, ..Counts::default() });
        m.settle_running_for(2);
        assert_eq!(m.counts().running, 0);
        assert_eq!(m.counts().not_run, 2);
    }

    #[test]
    fn cargo_running_lines_name_a_suite_per_run() {
        assert_eq!(
            Model::suite_of_line("     Running unittests src/lib.rs (target/debug/deps/demo-abc)"),
            Some("unit tests".to_owned())
        );
        assert_eq!(
            Model::suite_of_line("\u{1b}[1m     Running\u{1b}[0m tests\u{1b}[0m tests/a.rs (target/debug/deps/a-1)"),
            Some("tests/a.rs".to_owned())
        );
    }

    #[test]
    fn junit_events_import_into_a_suite_of_their_own() {
        let mut m = Model::default();
        m.import(&[finished("suite.Class::case", TestStatus::Failed, Some("assertion"))], "junit: report.xml");
        assert_eq!(m.tree("")[0].label, "junit: report.xml  (1 tests, 1 failed)");
    }
}
