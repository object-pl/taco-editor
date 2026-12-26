//! What can be run: the built-in cargo tasks, the tasks of `.taco/tasks.toml`, and how the
//! test explorer starts the project's tests.
//!
//! ```toml
//! [[task]]
//! name = "Build release"
//! kind = "build"                      # build, test or format; build when left out
//! command = "cargo build --release"   # split on spaces, double quotes keep words together
//! cwd = "crates/app"                  # relative to the project root
//! env = { RUST_LOG = "debug" }
//! pin = "desk"                        # run only on the node of this name
//!
//! [tests]
//! runner = "cargo"                    # or "nextest"
//! rust = "cargo test --workspace --exclude slow --no-fail-fast"  # everything before `--`
//! gherkin = "cargo test --test acceptance --"                    # features run by cucumber
//! features = "tests/features"
//! ```

use taco_exec::{Command, WorkKind};

/// One runnable task of the Tasks panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskDef {
    pub name: String,
    pub kind: WorkKind,
    pub command: Command,
    pub pin: Option<String>,
    /// Compiler messages of this task go to the Problems panel.
    pub diagnostics: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Runner {
    #[default]
    Cargo,
    Nextest,
}

/// How the test explorer starts tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestConfig {
    pub runner: Runner,
    /// The program and arguments before the arguments of the test binaries.
    pub rust: Vec<String>,
    /// The program and arguments of the Gherkin runner, to which `--name` and `--input` are added.
    pub gherkin: Option<Vec<String>>,
    /// The folder of the `.feature` files, relative to the project root.
    pub features: String,
}

impl Default for TestConfig {
    fn default() -> Self {
        Self { runner: Runner::Cargo, rust: Vec::new(), gherkin: None, features: "tests/features".into() }
    }
}

impl TestConfig {
    /// The program and its arguments for the Rust tests, with `filters` selecting tests by name
    /// (exactly, when `exact`). The structured output is switched on here: libtest's JSON format
    /// is still unstable, and `RUSTC_BOOTSTRAP` lets a stable toolchain write it.
    pub fn rust_command(&self, filters: &[String], exact: bool) -> Command {
        let mut words = if self.rust.is_empty() { self.default_rust() } else { self.rust.clone() };
        let program = words.remove(0);
        let mut command = Command { program, args: words, cwd: String::new(), env: Vec::new() };
        match self.runner {
            Runner::Cargo => {
                command.args.push("--".into());
                command.args.extend(filters.iter().cloned());
                if exact && !filters.is_empty() {
                    command.args.push("--exact".into());
                }
                command.args.extend(["-Z", "unstable-options", "--format", "json", "--report-time"].map(String::from));
                command.env.push(("RUSTC_BOOTSTRAP".into(), "1".into()));
            }
            Runner::Nextest => {
                command.args.extend(["--message-format".to_owned(), "libtest-json".to_owned()]);
                if exact && !filters.is_empty() {
                    // A filterset: nextest's positional filters match substrings.
                    let names: Vec<String> = filters.iter().map(|f| format!("test(={f})")).collect();
                    command.args.extend(["-E".to_owned(), names.join(" | ")]);
                } else {
                    command.args.extend(filters.iter().cloned());
                }
                command.env.push(("NEXTEST_EXPERIMENTAL_LIBTEST_JSON".into(), "1".into()));
            }
        }
        command
    }

    fn default_rust(&self) -> Vec<String> {
        let words: &[&str] = match self.runner {
            Runner::Cargo => &["cargo", "test", "--workspace", "--tests", "--no-fail-fast"],
            Runner::Nextest => &["cargo", "nextest", "run", "--workspace", "--no-fail-fast"],
        };
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    /// The command that runs Gherkin scenarios selected by `name` (a regular expression) or
    /// `input` (a feature file), or all of them when neither is given.
    pub fn gherkin_command(&self, name: Option<&str>, input: Option<&str>) -> Option<Command> {
        let mut words = self.gherkin.clone()?;
        if words.is_empty() {
            return None;
        }
        let program = words.remove(0);
        let mut command = Command { program, args: words, cwd: String::new(), env: Vec::new() };
        command.args.extend(["--color", "never"].map(String::from));
        if let Some(name) = name {
            command.args.extend(["--name".to_owned(), name.to_owned()]);
        }
        if let Some(input) = input {
            command.args.extend(["--input".to_owned(), input.to_owned()]);
        }
        Some(command)
    }
}

/// Everything the project's `.taco/tasks.toml` says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tasks {
    pub defs: Vec<TaskDef>,
    pub tests: TestConfig,
}

/// Splits a command line into words. Double quotes keep spaces inside a word.
pub fn split_command(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut started = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            c => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

fn cargo_task(name: &str, kind: WorkKind, args: &[&str], diagnostics: bool) -> TaskDef {
    let mut args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    if diagnostics {
        args.push("--message-format=json-diagnostic-rendered-ansi".into());
    }
    TaskDef {
        name: name.to_owned(),
        kind,
        command: Command { program: "cargo".into(), args, cwd: String::new(), env: Vec::new() },
        pin: None,
        diagnostics,
    }
}

/// The tasks every Rust project has. `cargo test` is the test explorer's run of everything.
pub fn builtin(tests: &TestConfig) -> Vec<TaskDef> {
    let test = tests.rust_command(&[], false);
    vec![
        cargo_task("cargo build", WorkKind::Build, &["build"], true),
        cargo_task("cargo check", WorkKind::Build, &["check"], true),
        TaskDef { name: "cargo test".into(), kind: WorkKind::Test, command: test, pin: None, diagnostics: true },
        cargo_task("cargo run", WorkKind::Build, &["run"], false),
    ]
}

/// Parses `.taco/tasks.toml`. Problems are returned with what could be read.
pub fn parse(text: &str) -> (Tasks, Vec<String>) {
    let mut problems = Vec::new();
    let mut tasks = Tasks::default();
    let value: toml::Table = match text.parse() {
        Ok(v) => v,
        Err(e) => return (tasks, vec![format!("tasks.toml: {e}")]),
    };
    if let Some(t) = value.get("tests").and_then(toml::Value::as_table) {
        match t.get("runner").and_then(toml::Value::as_str) {
            None | Some("cargo") => {}
            Some("nextest") => tasks.tests.runner = Runner::Nextest,
            Some(other) => problems.push(format!("tasks.toml: tests.runner `{other}` is not cargo or nextest")),
        }
        if let Some(r) = t.get("rust").and_then(toml::Value::as_str) {
            tasks.tests.rust = split_command(r);
        }
        if let Some(g) = t.get("gherkin").and_then(toml::Value::as_str) {
            tasks.tests.gherkin = Some(split_command(g));
        }
        if let Some(f) = t.get("features").and_then(toml::Value::as_str) {
            tasks.tests.features = f.trim_matches('/').to_owned();
        }
    }
    for (i, t) in value.get("task").and_then(toml::Value::as_array).into_iter().flatten().enumerate() {
        let Some(t) = t.as_table() else { continue };
        let name = t.get("name").and_then(toml::Value::as_str).unwrap_or_default();
        let words = split_command(t.get("command").and_then(toml::Value::as_str).unwrap_or_default());
        if name.is_empty() || words.is_empty() {
            problems.push(format!("tasks.toml: task {} needs a name and a command", i + 1));
            continue;
        }
        if tasks.defs.iter().any(|d| d.name == name) {
            problems.push(format!("tasks.toml: task `{name}` is defined more than once"));
            continue;
        }
        let kind = match t.get("kind").and_then(toml::Value::as_str).map(str::parse::<WorkKind>) {
            None => WorkKind::Build,
            Some(Ok(k @ (WorkKind::Build | WorkKind::Test | WorkKind::Format))) => k,
            Some(_) => {
                problems.push(format!("tasks.toml: task `{name}`: kind must be build, test or format"));
                continue;
            }
        };
        let env = t
            .get("env")
            .and_then(toml::Value::as_table)
            .map(|e| e.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect())
            .unwrap_or_default();
        let command = Command {
            program: words[0].clone(),
            args: words[1..].to_vec(),
            cwd: t.get("cwd").and_then(toml::Value::as_str).unwrap_or_default().to_owned(),
            env,
        };
        let diagnostics = command.args.iter().any(|a| a.starts_with("--message-format"));
        tasks.defs.push(TaskDef {
            name: name.to_owned(),
            kind,
            command,
            pin: t.get("pin").and_then(toml::Value::as_str).map(str::to_owned),
            diagnostics,
        });
    }
    (tasks, problems)
}

/// The tasks to offer: the built-ins when the project has a `Cargo.toml` (without the ones the
/// file redefines), then the file's.
pub fn offered(file: &Tasks, has_cargo: bool) -> Vec<TaskDef> {
    let mut out = Vec::new();
    if has_cargo {
        out.extend(builtin(&file.tests).into_iter().filter(|b| !file.defs.iter().any(|d| d.name == b.name)));
    }
    out.extend(file.defs.iter().cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_line_splits_on_spaces_and_keeps_quoted_words() {
        assert_eq!(split_command("cargo build  --release"), ["cargo", "build", "--release"]);
        assert_eq!(split_command(r#"echo "two words" x"#), ["echo", "two words", "x"]);
        assert_eq!(split_command(r#"a "" b"#), ["a", "", "b"]);
        assert!(split_command("   ").is_empty());
    }

    #[test]
    fn the_file_defines_tasks_and_how_tests_run() {
        let (t, problems) = parse(
            r#"
[[task]]
name = "Build release"
command = "cargo build --release --message-format=json"
env = { A = "1" }
pin = "desk"

[[task]]
name = "Fmt"
kind = "format"
command = "cargo fmt --all"
cwd = "sub"

[[task]]
name = "Broken"

[tests]
runner = "nextest"
rust = "cargo nextest run -p demo"
gherkin = "cargo test --test acceptance --"
features = "spec/"
"#,
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(t.defs.len(), 2);
        assert!(t.defs[0].diagnostics && t.defs[0].pin.as_deref() == Some("desk"));
        assert_eq!(t.defs[0].command.env, [("A".to_owned(), "1".to_owned())]);
        assert_eq!((t.defs[1].kind, t.defs[1].command.cwd.as_str()), (WorkKind::Format, "sub"));
        assert_eq!((t.tests.runner, t.tests.features.as_str()), (Runner::Nextest, "spec"));
        let c = t.tests.rust_command(&["a::b".into()], true);
        assert_eq!(c.args, ["nextest", "run", "-p", "demo", "--message-format", "libtest-json", "-E", "test(=a::b)"]);
        let c = t.tests.rust_command(&["a::b".into()], false);
        assert_eq!(c.args, ["nextest", "run", "-p", "demo", "--message-format", "libtest-json", "a::b"]);
        let g = t.tests.gherkin_command(Some("^Open$"), None).expect("a runner");
        assert_eq!(g.args, ["test", "--test", "acceptance", "--", "--color", "never", "--name", "^Open$"]);
    }

    #[test]
    fn cargo_tests_ask_for_json_and_exact_names() {
        let c = TestConfig::default().rust_command(&["x::y".into(), "z".into()], true);
        assert_eq!(c.program, "cargo");
        let tail: Vec<&str> = c.args.iter().skip_while(|a| *a != "--").map(String::as_str).collect();
        assert_eq!(tail, ["--", "x::y", "z", "--exact", "-Z", "unstable-options", "--format", "json", "--report-time"]);
        assert_eq!(c.env, [("RUSTC_BOOTSTRAP".to_owned(), "1".to_owned())]);
        assert!(TestConfig::default().gherkin_command(None, None).is_none());
    }

    #[test]
    fn a_task_of_the_file_replaces_the_builtin_of_the_same_name() {
        let (file, _) = parse("[[task]]\nname = \"cargo build\"\ncommand = \"make\"\n");
        let all = offered(&file, true);
        assert_eq!(all.iter().filter(|t| t.name == "cargo build").count(), 1);
        assert_eq!(all.iter().find(|t| t.name == "cargo build").unwrap().command.program, "make");
        assert!(offered(&file, false).iter().all(|t| t.name == "cargo build"));
    }

    #[test]
    fn duplicate_task_names_report_a_problem_and_keep_the_first() {
        let (file, problems) = parse(
            "[[task]]\nname = \"deploy\"\ncommand = \"make first\"\n\
             [[task]]\nname = \"deploy\"\ncommand = \"make second\"\n",
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("deploy"), "{problems:?}");
        assert_eq!(file.defs.len(), 1);
        assert_eq!(file.defs[0].command.args, ["first"]);
    }
}
