//! The tools the model may call: read a file, list a directory, search text, edit a file, create a
//! file and run a command. Nothing here opens a network connection.
//!
//! What asks and what does not:
//!
//! - Reading, listing and searching inside the worktree happen without a question. A file that
//!   holds secrets by its name (`.env*`, `*.pem`, `*.key`, `id_rsa*`, `id_ed25519*`) and anything
//!   outside the worktree is asked for first (kind `read`).
//! - An edit or a new file is announced to the client with its diff (kind `edit`) and written only
//!   after the client allows it. Writing outside the worktree is refused without a question.
//! - A command is announced (kind `execute`) and started only after the client allows it.
//!
//! The client decides through [`Approver`]; in the agent that is the ACP request
//! `session/request_permission`, which goes through the node's `[agents]` policy and the approvals
//! inbox before it reaches a person.

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use grep_regex::RegexMatcherBuilder;
use grep_searcher::sinks::Lossy;
use grep_searcher::{BinaryDetection, SearcherBuilder};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use serde_json::{Value, json};

use crate::provider::ToolDef;

const READ_LINES: usize = 2000;
const READ_CHARS: usize = 60_000;
const LIST_ENTRIES: usize = 300;
const SEARCH_MATCHES: usize = 100;
const SEARCH_LINE_CHARS: usize = 240;
const OUTPUT_HEAD: usize = 4_000;
const OUTPUT_TAIL: usize = 8_000;
const OUTPUT_KEPT: usize = 1 << 20;
/// A file bigger than this is shown to the client as the replaced and the new snippet, not whole.
const WHOLE_DIFF_CHARS: usize = 200_000;

pub enum Approval {
    Allowed,
    /// The client said no; the text goes back to the model.
    Rejected(String),
    /// The turn was cancelled while the question waited.
    Cancelled,
}

pub struct Ask<'a> {
    pub call_id: &'a str,
    /// An ACP tool kind: `read`, `edit` or `execute`.
    pub kind: &'static str,
    pub title: String,
    /// Absolute paths the call touches.
    pub paths: Vec<String>,
    /// ACP content blocks (`diff`, or text for a command).
    pub content: Vec<Value>,
    /// ACP `rawInput` of the call: `{"command": ...}` for a command, so that the client can
    /// read the command itself rather than the title.
    pub raw_input: Option<Value>,
}

pub trait Approver: Sync {
    fn ask(&self, ask: Ask<'_>) -> Approval;
}

pub struct ToolCtx<'a> {
    /// The worktree, as the client named it.
    pub root: &'a Path,
    pub approver: &'a dyn Approver,
    pub cancel: &'a AtomicBool,
    pub command_timeout: Duration,
    /// Environment variables a command does not inherit (the model key).
    pub hidden_env: &'a [String],
    /// Optional loopback MCP URL for display-only presentation tools.
    pub present_mcp_url: Option<&'a str>,
}

pub struct ToolResult {
    pub ok: bool,
    pub text: String,
    pub cancelled: bool,
}

impl ToolResult {
    fn ok(text: impl Into<String>) -> Self {
        ToolResult { ok: true, text: text.into(), cancelled: false }
    }
    fn err(text: impl Into<String>) -> Self {
        ToolResult { ok: false, text: text.into(), cancelled: false }
    }
}

pub struct Described {
    pub kind: &'static str,
    pub title: String,
    pub paths: Vec<String>,
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required})
}

pub fn definitions() -> Vec<ToolDef> {
    definitions_with_present(false)
}

pub fn definitions_with_present(include_present: bool) -> Vec<ToolDef> {
    let mut defs = vec![
        ToolDef {
            name: "read_file",
            description: "Read a text file. The result has a line number before each line (do not copy the numbers into edits). \
                          Long files come in parts: use offset and limit.",
            parameters: schema(
                json!({
                    "path": {"type": "string", "description": "File path, relative to the project folder"},
                    "offset": {"type": "integer", "description": "First line to read, starting at 1"},
                    "limit": {"type": "integer", "description": "Number of lines, at most 2000"}
                }),
                &["path"],
            ),
        },
        ToolDef {
            name: "list_dir",
            description: "List the entries of a directory. Directories end with a slash.",
            parameters: schema(
                json!({"path": {"type": "string", "description": "Directory, default is the project folder"}}),
                &[],
            ),
        },
        ToolDef {
            name: "search_text",
            description: "Search file contents with a regular expression (Rust regex syntax). Files that .gitignore excludes are skipped. \
                          Each match is path:line: text.",
            parameters: schema(
                json!({
                    "pattern": {"type": "string", "description": "Regular expression"},
                    "path": {"type": "string", "description": "Directory or file to search, default is the project folder"},
                    "glob": {"type": "string", "description": "Only files that match this glob, for example *.rs"},
                    "ignore_case": {"type": "boolean"}
                }),
                &["pattern"],
            ),
        },
        ToolDef {
            name: "edit_file",
            description: "Replace an exact piece of text in an existing file. old_string has to match the file exactly, including \
                          indentation, and has to occur once unless replace_all is true. Add surrounding lines to old_string to make it unique. \
                          The user reviews the change before it is written.",
            parameters: schema(
                json!({
                    "path": {"type": "string"},
                    "old_string": {"type": "string", "description": "The text to replace, not empty"},
                    "new_string": {"type": "string", "description": "The replacement"},
                    "replace_all": {"type": "boolean", "description": "Replace every occurrence"}
                }),
                &["path", "old_string", "new_string"],
            ),
        },
        ToolDef {
            name: "create_file",
            description: "Create a new file with the given content. Fails when the file exists; use edit_file for that. \
                          The user reviews the file before it is written.",
            parameters: schema(
                json!({"path": {"type": "string"}, "content": {"type": "string"}}),
                &["path", "content"],
            ),
        },
        ToolDef {
            name: "run_command",
            description: "Run a shell command in the project folder and return its output and exit code. The user has to allow \
                          each command. Use it for builds and tests, not to read or edit files.",
            parameters: schema(
                json!({
                    "command": {"type": "string"},
                    "timeout_secs": {"type": "integer", "description": "Stop the command after this many seconds"}
                }),
                &["command"],
            ),
        },
    ];
    if include_present {
        defs.extend(present_definitions());
    }
    defs
}

fn present_definitions() -> Vec<ToolDef> {
    let range = json!({
        "type": "object",
        "properties": {
            "start_line": {"type": "integer", "minimum": 1},
            "end_line": {"type": "integer", "minimum": 1},
            "start_column": {"type": "integer", "minimum": 1},
            "end_column": {"type": "integer", "minimum": 1}
        },
        "required": ["start_line", "end_line"]
    });
    vec![
        ToolDef {
            name: "taco_ui_state",
            description: "Inspect what the user currently sees in Taco: open tabs, active file, visible lines, cursor, visible panels and markable elements.",
            parameters: schema(json!({}), &[]),
        },
        ToolDef {
            name: "taco_open_file",
            description: "Show the person a file and move the cursor to a 1-based line and column. A path relative to your worktree opens your version in a read-only tab marked as this session's; an absolute path inside the editor's open workspace opens the workspace's file. Display only.",
            parameters: schema(
                json!({
                    "path": {"type": "string"},
                    "line": {"type": "integer", "minimum": 1},
                    "column": {"type": "integer", "minimum": 1}
                }),
                &["path"],
            ),
        },
        ToolDef {
            name: "taco_highlight",
            description: "Highlight text ranges in a file with anchored decorations that move with edits. Display only.",
            parameters: schema(
                json!({
                    "path": {"type": "string"},
                    "ranges": {"type": "array", "items": range},
                    "style": {"type": "string", "enum": ["underline", "background", "box"]},
                    "tone": {"type": "string", "enum": ["note", "cue", "warning"]},
                    "label": {"type": "string"}
                }),
                &["path", "ranges", "style", "tone"],
            ),
        },
        ToolDef {
            name: "taco_mark",
            description: "Draw a labeled rectangle around a text range or a named UI element (panel, tab, tree item, button). Never pass pixels. Display only.",
            parameters: schema(
                json!({
                    "target": {"description": "Text range object or named element"},
                    "tone": {"type": "string", "enum": ["note", "cue", "warning"]},
                    "label": {"type": "string"}
                }),
                &["target"],
            ),
        },
        ToolDef {
            name: "taco_show_diff",
            description: "Open the read-only diff view for a file of this branch. Display only.",
            parameters: schema(
                json!({
                    "path": {"type": "string"},
                    "base": {"type": "string"},
                    "old_text": {"type": "string"},
                    "new_text": {"type": "string"}
                }),
                &["path"],
            ),
        },
        ToolDef {
            name: "taco_propose_url",
            description: "Propose an http:// or https:// web page or video for the user to inspect in Taco's Web panel. Display only.",
            parameters: schema(
                json!({
                    "url": {"type": "string"},
                    "title": {"type": "string"},
                    "reason": {"type": "string"}
                }),
                &["url"],
            ),
        },
        ToolDef {
            name: "taco_clear",
            description: "Clear one highlight/mark/diff by id, or all presentation items when id is omitted.",
            parameters: schema(json!({"id": {"type": "string"}}), &[]),
        },
        ToolDef {
            name: "taco_list_commands",
            description: "List every command known to Taco's command palette (id, title, args, enabled, destructive). Read-only.",
            parameters: schema(
                json!({
                    "query": {"type": "string"},
                    "category": {"type": "string"}
                }),
                &[],
            ),
        },
        ToolDef {
            name: "taco_run_command",
            description: "Run a Taco command palette command (panels, layout presets, splits, tabs, themes, toggles). Governed by agents.ui_control.",
            parameters: schema(
                json!({
                    "id": {"type": "string"},
                    "args": {"type": "object"}
                }),
                &["id"],
            ),
        },
        ToolDef {
            name: "taco_get_setting",
            description: "Read one Taco setting by key or all settings and non-default overrides. Read-only.",
            parameters: schema(json!({"key": {"type": "string"}}), &[]),
        },
        ToolDef {
            name: "taco_set_setting",
            description: "Set a Taco setting in machine, group, or project settings. Governed by agents.ui_control; security/group settings always ask.",
            parameters: schema(
                json!({
                    "key": {"type": "string"},
                    "value": {},
                    "layer": {"type": "string", "enum": ["machine", "group", "project"]}
                }),
                &["key", "value"],
            ),
        },
        ToolDef {
            name: "taco_edit_file",
            description: "Edit a file inside the editor's open workspace (NOT the agent's git worktree) inside Taco's open editor tab with full Undo support; leaves the buffer unsaved (exempt from auto-save) until saved. Governed by agents.ui_control.",
            parameters: schema(
                json!({
                    "path": {"type": "string"},
                    "edits": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "range": range,
                                "old_text": {"type": "string"},
                                "new_text": {"type": "string"}
                            },
                            "required": ["new_text"]
                        }
                    }
                }),
                &["path", "edits"],
            ),
        },
        ToolDef {
            name: "taco_save_file",
            description: "Save an open editor buffer to disk in the editor's open workspace (NOT the agent's git worktree) through Taco's save path. Governed by agents.ui_control.",
            parameters: schema(json!({"path": {"type": "string"}}), &[]),
        },
        ToolDef {
            name: "taco_create_file",
            description: "Create a new file in the editor's open workspace (NOT the agent's git worktree) and open it in an editor tab. Governed by agents.ui_control.",
            parameters: schema(
                json!({
                    "path": {"type": "string"},
                    "content": {"type": "string"}
                }),
                &["path"],
            ),
        },
        ToolDef {
            name: "taco_rename_path",
            description: "Rename a file or folder inside the editor's open workspace (NOT the agent's git worktree), updating open tabs. Governed by agents.ui_control.",
            parameters: schema(
                json!({
                    "from": {"type": "string"},
                    "to": {"type": "string"}
                }),
                &["from", "to"],
            ),
        },
        ToolDef {
            name: "taco_delete_path",
            description: "Delete a file or folder inside the editor's open workspace (NOT the agent's git worktree) through Explorer's trash/delete flow. Always asks.",
            parameters: schema(json!({"path": {"type": "string"}}), &["path"]),
        },
        ToolDef {
            name: "taco_ui_events",
            description: "Inspect recent user actions in Taco so the agent can follow what the user does. Read-only.",
            parameters: schema(
                json!({
                    "since": {"type": "integer", "minimum": 0},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200}
                }),
                &[],
            ),
        },
        ToolDef {
            name: "taco_read_buffer",
            description: "Read a file. A path relative to your worktree reads your worktree's file; an absolute path inside the editor's open workspace reads the editor's in-memory buffer, including unsaved edits. Without start_line/end_line, returns at most 200 lines plus total_lines. Read-only (DisplayOnly).",
            parameters: schema(
                json!({
                    "path": {"type": "string"},
                    "start_line": {"type": "integer", "minimum": 1},
                    "end_line": {"type": "integer", "minimum": 1}
                }),
                &["path"],
            ),
        },
    ]
}

fn is_present_tool(name: &str) -> bool {
    taco_agents::classify_present_tool_name(name).is_some()
}

fn arg_str<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str)
}

/// The path `raw` names, with `.` and `..` resolved without looking at the disk.
fn lexical(root: &Path, raw: &str) -> PathBuf {
    let mut out = PathBuf::new();
    // A verbatim Windows path (with the prefix `\\?\`) does not read `/` as a separator, so the model's
    // `src/a.rs` is made to use a backslash.
    let raw = if cfg!(windows) { raw.replace('/', "\\") } else { raw.to_owned() };
    for part in root.join(raw).components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonical_prefix(path: &Path) -> Option<PathBuf> {
    let mut probe = path.to_path_buf();
    loop {
        if let Ok(c) = probe.canonicalize() {
            return Some(c);
        }
        if !probe.pop() {
            return None;
        }
    }
}

/// Whether `full` is inside the worktree, also after symlinks are followed.
fn inside(root: &Path, full: &Path) -> bool {
    if !full.starts_with(root) {
        return false;
    }
    match (root.canonicalize(), canonical_prefix(full)) {
        (Ok(r), Some(f)) => f.starts_with(r),
        _ => false,
    }
}

fn sensitive(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    name.starts_with(".env")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
}

fn show(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn relative(root: &Path, full: &Path) -> String {
    full.strip_prefix(root).map_or_else(|_| show(full), |p| p.to_string_lossy().replace('\\', "/"))
}

fn clip(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// What the client is told before the tool runs.
pub fn describe(root: &Path, name: &str, args: &Value) -> Described {
    let path = |key: &str| arg_str(args, key).map(|p| show(&lexical(root, p)));
    match name {
        "read_file" => {
            let p = path("path").unwrap_or_default();
            Described { kind: "read", title: format!("Read {}", arg_str(args, "path").unwrap_or("")), paths: vec![p] }
        }
        "list_dir" => Described {
            kind: "read",
            title: format!("List {}", arg_str(args, "path").unwrap_or(".")),
            paths: vec![path("path").unwrap_or_else(|| show(root))],
        },
        "search_text" => Described {
            kind: "search",
            title: format!("Search for {}", clip(arg_str(args, "pattern").unwrap_or(""), 80)),
            paths: vec![path("path").unwrap_or_else(|| show(root))],
        },
        "edit_file" => Described {
            kind: "edit",
            title: format!("Edit {}", arg_str(args, "path").unwrap_or("")),
            paths: path("path").into_iter().collect(),
        },
        "create_file" => Described {
            kind: "edit",
            title: format!("Create {}", arg_str(args, "path").unwrap_or("")),
            paths: path("path").into_iter().collect(),
        },
        "run_command" => Described {
            kind: "execute",
            title: format!("Run {}", clip(arg_str(args, "command").unwrap_or(""), 120)),
            paths: Vec::new(),
        },
        other => Described { kind: "other", title: other.to_owned(), paths: Vec::new() },
    }
}

pub fn execute(call_id: &str, name: &str, args: &Value, ctx: &ToolCtx<'_>) -> ToolResult {
    match name {
        "read_file" => read_file(call_id, args, ctx),
        "list_dir" => list_dir(call_id, args, ctx),
        "search_text" => search_text(call_id, args, ctx),
        "edit_file" => edit_file(call_id, args, ctx),
        "create_file" => create_file(call_id, args, ctx),
        "run_command" => run_command(call_id, args, ctx),
        name if is_present_tool(name) => call_present(name, args, ctx),
        other => ToolResult::err(format!(
            "there is no tool named {other}; the tools are read_file, list_dir, search_text, edit_file, create_file and run_command"
        )),
    }
}

fn call_present(name: &str, args: &Value, ctx: &ToolCtx<'_>) -> ToolResult {
    let Some(url) = ctx.present_mcp_url else {
        return ToolResult::err("presentation tools are not enabled in this session");
    };
    match taco_agents::present_mcp::call_local_mcp(url, name, args) {
        Ok((text, false)) => ToolResult::ok(text),
        Ok((text, true)) => ToolResult::err(text),
        Err(e) => ToolResult::err(format!("presentation server could not be reached: {e}")),
    }
}

fn need<'a>(args: &'a Value, name: &str) -> Result<&'a str, ToolResult> {
    arg_str(args, name).ok_or_else(|| ToolResult::err(format!("the argument {name} is missing or is not a string")))
}

/// A read outside the worktree, or of a file that holds secrets by its name, asks first.
fn gate_read(call_id: &str, full: &Path, ctx: &ToolCtx<'_>) -> Result<(), ToolResult> {
    let outside = !inside(ctx.root, full);
    if !outside && !sensitive(full) {
        return Ok(());
    }
    let why = if outside { "outside the project folder" } else { "a file that may hold secrets" };
    let ask = Ask {
        call_id,
        kind: "read",
        title: format!("Read {} ({why})", show(full)),
        paths: vec![show(full)],
        content: Vec::new(),
        raw_input: None,
    };
    match ctx.approver.ask(ask) {
        Approval::Allowed => Ok(()),
        Approval::Rejected(why) => Err(ToolResult::err(why)),
        Approval::Cancelled => Err(ToolResult { ok: false, text: "cancelled".into(), cancelled: true }),
    }
}

fn read_file(call_id: &str, args: &Value, ctx: &ToolCtx<'_>) -> ToolResult {
    let raw = match need(args, "path") {
        Ok(p) => p,
        Err(e) => return e,
    };
    let full = lexical(ctx.root, raw);
    if let Err(e) = gate_read(call_id, &full, ctx) {
        return e;
    }
    let bytes = match std::fs::read(&full) {
        Ok(b) => b,
        Err(e) => return ToolResult::err(format!("cannot read {raw}: {e}")),
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return ToolResult::err(format!("{raw} is not a UTF-8 text file"));
    };
    let lines: Vec<&str> = text.lines().collect();
    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(1).max(1) as usize;
    let limit = (args.get("limit").and_then(Value::as_u64).unwrap_or(READ_LINES as u64) as usize).clamp(1, READ_LINES);
    if lines.is_empty() {
        return ToolResult::ok(format!("{raw} is empty"));
    }
    if offset > lines.len() {
        return ToolResult::err(format!("{raw} has {} lines; offset {offset} is past the end", lines.len()));
    }
    let mut out = String::new();
    let mut last = offset - 1;
    for (i, line) in lines.iter().enumerate().skip(offset - 1).take(limit) {
        let numbered = format!("{}\t{}\n", i + 1, line);
        if out.len() + numbered.len() > READ_CHARS {
            break;
        }
        out.push_str(&numbered);
        last = i + 1;
    }
    if last < lines.len() {
        out.push_str(&format!("[lines {offset}-{last} of {}; read again with offset={}]\n", lines.len(), last + 1));
    }
    ToolResult::ok(out)
}

fn list_dir(call_id: &str, args: &Value, ctx: &ToolCtx<'_>) -> ToolResult {
    let raw = arg_str(args, "path").unwrap_or(".");
    let full = lexical(ctx.root, raw);
    if let Err(e) = gate_read(call_id, &full, ctx) {
        return e;
    }
    let entries = match std::fs::read_dir(&full) {
        Ok(e) => e,
        Err(e) => return ToolResult::err(format!("cannot list {raw}: {e}")),
    };
    let mut names: Vec<(bool, String)> = entries
        .filter_map(Result::ok)
        .map(|e| (e.path().is_dir(), e.file_name().to_string_lossy().into_owned()))
        .filter(|(_, n)| n != ".git")
        .collect();
    names.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let total = names.len();
    let mut out: String = names
        .into_iter()
        .take(LIST_ENTRIES)
        .map(|(dir, n)| if dir { format!("{n}/\n") } else { format!("{n}\n") })
        .collect();
    if total > LIST_ENTRIES {
        out.push_str(&format!("[{} more entries not shown]\n", total - LIST_ENTRIES));
    }
    if out.is_empty() {
        out = format!("{raw} is empty\n");
    }
    ToolResult::ok(out)
}

fn search_text(call_id: &str, args: &Value, ctx: &ToolCtx<'_>) -> ToolResult {
    let pattern = match need(args, "pattern") {
        Ok(p) => p,
        Err(e) => return e,
    };
    let base = lexical(ctx.root, arg_str(args, "path").unwrap_or("."));
    if let Err(e) = gate_read(call_id, &base, ctx) {
        return e;
    }
    let matcher = match RegexMatcherBuilder::new()
        .case_insensitive(args.get("ignore_case").and_then(Value::as_bool).unwrap_or(false))
        .build(pattern)
    {
        Ok(m) => m,
        Err(e) => return ToolResult::err(format!("the pattern is not a valid regular expression: {e}")),
    };
    let mut walk = WalkBuilder::new(&base);
    walk.hidden(false).require_git(false).filter_entry(|e| e.file_name() != ".git").sort_by_file_path(|a, b| a.cmp(b));
    if let Some(glob) = arg_str(args, "glob").filter(|g| !g.is_empty()) {
        let dir =
            if base.is_dir() { base.clone() } else { base.parent().map_or_else(|| base.clone(), Path::to_path_buf) };
        let mut overrides = OverrideBuilder::new(dir);
        if let Err(e) = overrides.add(glob) {
            return ToolResult::err(format!("the glob is not valid: {e}"));
        }
        match overrides.build() {
            Ok(o) => {
                walk.overrides(o);
            }
            Err(e) => return ToolResult::err(format!("the glob is not valid: {e}")),
        }
    }
    let mut searcher = SearcherBuilder::new().line_number(true).binary_detection(BinaryDetection::quit(0)).build();
    let mut out = String::new();
    let mut found = 0usize;
    let mut stopped = false;
    'files: for entry in walk.build().filter_map(Result::ok) {
        if ctx.cancel.load(Ordering::Relaxed) {
            return ToolResult { ok: false, text: "cancelled".into(), cancelled: true };
        }
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path().to_path_buf();
        let shown = relative(ctx.root, &path);
        let result = searcher.search_path(
            &matcher,
            &path,
            Lossy(|line_number, line| {
                let text = clip(line.trim_end(), SEARCH_LINE_CHARS);
                out.push_str(&format!("{shown}:{line_number}: {text}\n"));
                found += 1;
                if found >= SEARCH_MATCHES {
                    stopped = true;
                }
                Ok(!stopped)
            }),
        );
        // An unreadable file is skipped; the search goes on.
        let _ = result;
        if stopped {
            break 'files;
        }
    }
    if found == 0 {
        return ToolResult::ok("no matches");
    }
    if stopped {
        out.push_str(&format!("[stopped after {SEARCH_MATCHES} matches; narrow the pattern or the path]\n"));
    }
    ToolResult::ok(out)
}

fn ask_edit(
    call_id: &str,
    title: String,
    full: &Path,
    old: Option<&str>,
    new: &str,
    snippet: Option<(&str, &str)>,
    ctx: &ToolCtx<'_>,
) -> Result<(), ToolResult> {
    let whole = new.len() <= WHOLE_DIFF_CHARS && old.is_none_or(|o| o.len() <= WHOLE_DIFF_CHARS);
    let (old_text, new_text) = match (whole, snippet) {
        (false, Some((o, n))) => (Some(o), n),
        _ => (old, new),
    };
    let ask = Ask {
        call_id,
        kind: "edit",
        title,
        paths: vec![show(full)],
        content: vec![json!({"type": "diff", "path": show(full), "oldText": old_text, "newText": new_text})],
        raw_input: None,
    };
    match ctx.approver.ask(ask) {
        Approval::Allowed => Ok(()),
        Approval::Rejected(_) => Err(ToolResult::err(
            "The user rejected this change, so nothing was written. Do not repeat it; say what you would change instead, or ask what they want.",
        )),
        Approval::Cancelled => Err(ToolResult { ok: false, text: "cancelled".into(), cancelled: true }),
    }
}

fn writable(root: &Path, raw: &str) -> Result<PathBuf, ToolResult> {
    let full = lexical(root, raw);
    if !inside(root, &full) {
        return Err(ToolResult::err(format!("{raw} is outside the project folder; files outside it are not written")));
    }
    if full.starts_with(root.join(".git")) {
        return Err(ToolResult::err("files inside .git are not written"));
    }
    Ok(full)
}

fn edit_file(call_id: &str, args: &Value, ctx: &ToolCtx<'_>) -> ToolResult {
    let (raw, old, new) = match (need(args, "path"), need(args, "old_string"), need(args, "new_string")) {
        (Ok(p), Ok(o), Ok(n)) => (p, o, n),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => return e,
    };
    let full = match writable(ctx.root, raw) {
        Ok(f) => f,
        Err(e) => return e,
    };
    if old.is_empty() {
        return ToolResult::err("old_string is empty; use create_file to make a new file");
    }
    if old == new {
        return ToolResult::err("old_string and new_string are the same, so there is nothing to change");
    }
    let text = match std::fs::read(&full).map(String::from_utf8) {
        Ok(Ok(t)) => t,
        Ok(Err(_)) => return ToolResult::err(format!("{raw} is not a UTF-8 text file")),
        Err(e) => return ToolResult::err(format!("cannot read {raw}: {e}; use create_file for a new file")),
    };
    let all = args.get("replace_all").and_then(Value::as_bool).unwrap_or(false);
    // A file with Windows line ends is matched with the model's `\n` turned into `\r\n`.
    let crlf = text.contains("\r\n") && !old.contains("\r\n");
    let (old_s, new_s) = if crlf && !text.contains(old) {
        (old.replace('\n', "\r\n"), new.replace('\n', "\r\n"))
    } else {
        (old.to_owned(), new.to_owned())
    };
    let count = text.matches(old_s.as_str()).count();
    if count == 0 {
        return ToolResult::err(format!(
            "old_string was not found in {raw}. It has to match the file exactly, including spaces and line breaks; read the file again and copy the text without the line numbers."
        ));
    }
    if count > 1 && !all {
        return ToolResult::err(format!(
            "old_string occurs {count} times in {raw}. Add the lines around it to make it unique, or set replace_all to true."
        ));
    }
    let updated = if all { text.replace(old_s.as_str(), &new_s) } else { text.replacen(old_s.as_str(), &new_s, 1) };
    if let Err(e) = ask_edit(call_id, format!("Edit {raw}"), &full, Some(&text), &updated, Some((&old_s, &new_s)), ctx)
    {
        return e;
    }
    match taco_fs::save(&full, updated.as_bytes()) {
        Ok(()) => ToolResult::ok(format!("edited {raw}: {count} replacement{}", if count == 1 { "" } else { "s" })),
        Err(e) => ToolResult::err(format!("cannot write {raw}: {e}")),
    }
}

fn create_file(call_id: &str, args: &Value, ctx: &ToolCtx<'_>) -> ToolResult {
    let (raw, content) = match (need(args, "path"), need(args, "content")) {
        (Ok(p), Ok(c)) => (p, c),
        (Err(e), _) | (_, Err(e)) => return e,
    };
    let full = match writable(ctx.root, raw) {
        Ok(f) => f,
        Err(e) => return e,
    };
    if full.exists() || std::fs::symlink_metadata(&full).is_ok() {
        return ToolResult::err(format!("{raw} exists already; use edit_file to change it"));
    }
    if let Err(e) = ask_edit(call_id, format!("Create {raw}"), &full, None, content, None, ctx) {
        return e;
    }
    if let Some(parent) = full.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return ToolResult::err(format!("cannot create the folder of {raw}: {e}"));
    }
    match taco_fs::save_new(&full, content.as_bytes()) {
        Ok(()) => ToolResult::ok(format!("created {raw} ({} bytes)", content.len())),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            ToolResult::err(format!("{raw} exists already; use edit_file to change it"))
        }
        Err(e) => ToolResult::err(format!("cannot write {raw}: {e}")),
    }
}

fn run_command(call_id: &str, args: &Value, ctx: &ToolCtx<'_>) -> ToolResult {
    let command = match need(args, "command") {
        Ok(c) if !c.trim().is_empty() => c,
        Ok(_) => return ToolResult::err("the command is empty"),
        Err(e) => return e,
    };
    let timeout = args
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .map_or(ctx.command_timeout, |s| Duration::from_secs(s.max(1)).min(ctx.command_timeout));
    let ask = Ask {
        call_id,
        kind: "execute",
        title: format!("Run {}", clip(command, 200)),
        paths: Vec::new(),
        content: vec![json!({"type": "content", "content": {"type": "text", "text": command}})],
        raw_input: Some(json!({"command": command})),
    };
    match ctx.approver.ask(ask) {
        Approval::Allowed => {}
        Approval::Rejected(_) => {
            return ToolResult::err(
                "The user did not allow this command, so it was not run. Do not run it another way; say what you wanted to check, or ask.",
            );
        }
        Approval::Cancelled => return ToolResult { ok: false, text: "cancelled".into(), cancelled: true },
    }
    run_shell(command, timeout, ctx)
}

/// Kills `child` and everything it started; on Unix that is its process group, which it leads.
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        // The system call, not the `kill` program: the one in Debian 12 and Ubuntu 24.04 takes `-KILL -1234`
        // for pid -1, which is every process of the user.
        if let Ok(group) = libc::pid_t::try_from(child.id()) {
            // SAFETY: `killpg` only sends a signal; `child` leads its own group and is not reaped yet.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

fn collect(mut pipe: impl Read + Send + 'static, sink: Arc<Mutex<Vec<u8>>>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 {
                break;
            }
            if let Ok(mut out) = sink.lock()
                && out.len() < OUTPUT_KEPT
            {
                out.extend_from_slice(&buf[..n]);
            }
        }
    })
}

fn run_shell(command: &str, timeout: Duration, ctx: &ToolCtx<'_>) -> ToolResult {
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd");
        c.arg("/C").arg(command).creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        use std::os::unix::process::CommandExt;
        let mut c = Command::new("sh");
        c.arg("-c").arg(command).process_group(0);
        c
    };
    cmd.current_dir(ctx.root).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for name in ctx.hidden_env {
        cmd.env_remove(name);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return ToolResult::err(format!("the command could not be started: {e}")),
    };
    let sink = Arc::new(Mutex::new(Vec::new()));
    let readers: Vec<_> =
        [child.stdout.take().map(|p| collect(p, sink.clone())), child.stderr.take().map(|p| collect(p, sink.clone()))]
            .into_iter()
            .flatten()
            .collect();
    let started = Instant::now();
    let (status, timed_out, cancelled) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (Some(status), false, false),
            Ok(None) => {}
            Err(e) => return ToolResult::err(format!("waiting for the command failed: {e}")),
        }
        if ctx.cancel.load(Ordering::Relaxed) {
            kill_tree(&mut child);
            let _ = child.wait();
            break (None, false, true);
        }
        if started.elapsed() >= timeout {
            kill_tree(&mut child);
            let _ = child.wait();
            break (None, true, false);
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    // The readers end with the pipes; a grandchild that keeps a pipe open is not waited for.
    let waited = Instant::now();
    while readers.iter().any(|r| !r.is_finished()) && waited.elapsed() < Duration::from_millis(400) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let bytes = sink.lock().map(|b| b.clone()).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if cancelled {
        return ToolResult { ok: false, text: "cancelled".into(), cancelled: true };
    }
    let output = squeeze(&text);
    if timed_out {
        return ToolResult::err(format!("The command was stopped after {} seconds.\n{output}", timeout.as_secs()));
    }
    let status = status.expect("the command ended");
    let code = status.code().map_or_else(|| "none (ended by a signal)".to_owned(), |c| c.to_string());
    let body = format!("exit code: {code}\n{output}");
    if status.success() { ToolResult::ok(body) } else { ToolResult { ok: false, text: body, cancelled: false } }
}

/// Keeps the start and the end of a long output, where the cause of a failure usually is.
fn squeeze(text: &str) -> String {
    if text.len() <= OUTPUT_HEAD + OUTPUT_TAIL {
        return text.to_owned();
    }
    let head = clip(text, OUTPUT_HEAD);
    let mut tail_start = text.len() - OUTPUT_TAIL;
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    format!("{head}\n[... {} bytes left out ...]\n{}", tail_start - head.len(), &text[tail_start..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A path without the `\\?\` prefix that `canonicalize` adds on Windows.
    fn plain(p: PathBuf) -> PathBuf {
        match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            Some(rest) => PathBuf::from(rest),
            None => p,
        }
    }

    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Tmp {
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "taco-agent-tools-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Tmp(plain(dir.canonicalize().unwrap()))
        }
        fn file(&self, rel: &str, text: &str) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Answers every question the same way and remembers what was asked.
    struct Scripted {
        answer: fn() -> Approval,
        asked: Mutex<Vec<(String, String)>>,
    }
    impl Scripted {
        fn allow() -> Scripted {
            Scripted { answer: || Approval::Allowed, asked: Mutex::new(Vec::new()) }
        }
        fn reject() -> Scripted {
            Scripted { answer: || Approval::Rejected("no".into()), asked: Mutex::new(Vec::new()) }
        }
        fn kinds(&self) -> Vec<String> {
            self.asked.lock().unwrap().iter().map(|(k, _)| k.clone()).collect()
        }
    }
    impl Approver for Scripted {
        fn ask(&self, ask: Ask<'_>) -> Approval {
            self.asked.lock().unwrap().push((ask.kind.to_owned(), ask.title));
            (self.answer)()
        }
    }

    fn run(tmp: &Tmp, approver: &Scripted, name: &str, args: Value) -> ToolResult {
        run_until(tmp, approver, name, args, &AtomicBool::new(false))
    }

    fn run_until(tmp: &Tmp, approver: &Scripted, name: &str, args: Value, cancel: &AtomicBool) -> ToolResult {
        let ctx = ToolCtx {
            root: &tmp.0,
            approver,
            cancel,
            command_timeout: Duration::from_secs(20),
            hidden_env: &["TACO_AGENT_KEY".to_owned(), "HOME".to_owned(), "USERPROFILE".to_owned()],
            present_mcp_url: None,
        };
        execute("call-1", name, &args, &ctx)
    }

    #[test]
    fn reading_numbers_the_lines_and_asks_nothing_inside_the_folder() {
        let tmp = Tmp::new();
        tmp.file("src/a.rs", "fn a() {}\nfn b() {}\nfn c() {}\n");
        let ok = Scripted::allow();
        let r = run(&tmp, &ok, "read_file", json!({"path": "src/a.rs", "offset": 2, "limit": 1}));
        assert!(r.ok, "{}", r.text);
        assert!(r.text.starts_with("2\tfn b() {}\n"), "{}", r.text);
        assert!(r.text.contains("read again with offset=3"));
        assert!(ok.kinds().is_empty());
        assert!(!run(&tmp, &ok, "read_file", json!({"path": "src/missing.rs"})).ok);
    }

    #[test]
    fn a_read_outside_the_folder_or_of_a_secret_asks_first_and_obeys_the_answer() {
        let tmp = Tmp::new();
        tmp.file(".env", "KEY=fake\n");
        let no = Scripted::reject();
        let r = run(&tmp, &no, "read_file", json!({"path": ".env"}));
        assert!(!r.ok);
        assert_eq!(no.kinds(), ["read"]);
        let yes = Scripted::allow();
        assert!(run(&tmp, &yes, "read_file", json!({"path": ".env"})).ok);
        let r = run(&tmp, &no, "read_file", json!({"path": "../outside.txt"}));
        assert!(!r.ok);
        assert_eq!(no.kinds(), ["read", "read"]);
    }

    #[test]
    fn listing_puts_directories_first_and_hides_git() {
        let tmp = Tmp::new();
        tmp.file("b.txt", "");
        tmp.file("a.txt", "");
        tmp.file("src/x.rs", "");
        tmp.file(".git/HEAD", "");
        let r = run(&tmp, &Scripted::allow(), "list_dir", json!({}));
        assert_eq!(r.text, "src/\na.txt\nb.txt\n");
    }

    #[test]
    fn search_finds_lines_respects_gitignore_and_the_glob() {
        let tmp = Tmp::new();
        tmp.file("src/a.rs", "let needle = 1;\nlet other = 2;\n");
        tmp.file("src/b.txt", "needle in a text file\n");
        tmp.file("target/gen.rs", "needle generated\n");
        tmp.file(".gitignore", "target\n");
        let ok = Scripted::allow();
        let r = run(&tmp, &ok, "search_text", json!({"pattern": "needle"}));
        assert!(r.text.contains("src/a.rs:1: let needle = 1;"), "{}", r.text);
        assert!(r.text.contains("src/b.txt:1:"));
        assert!(!r.text.contains("target"), "{}", r.text);
        let r = run(&tmp, &ok, "search_text", json!({"pattern": "NEEDLE", "glob": "*.rs", "ignore_case": true}));
        assert!(r.text.contains("src/a.rs") && !r.text.contains("b.txt"), "{}", r.text);
        assert_eq!(run(&tmp, &ok, "search_text", json!({"pattern": "absent"})).text, "no matches");
        assert!(!run(&tmp, &ok, "search_text", json!({"pattern": "("})).ok);
        assert!(ok.kinds().is_empty());
    }

    #[test]
    fn an_edit_is_written_only_after_the_client_allows_it() {
        let tmp = Tmp::new();
        tmp.file("src/a.rs", "fn a() -> i32 {\n    1\n}\n");
        let args = json!({"path": "src/a.rs", "old_string": "    1\n", "new_string": "    2\n"});
        let no = Scripted::reject();
        let r = run(&tmp, &no, "edit_file", args.clone());
        assert!(!r.ok && r.text.contains("rejected"), "{}", r.text);
        assert_eq!(std::fs::read_to_string(tmp.0.join("src/a.rs")).unwrap(), "fn a() -> i32 {\n    1\n}\n");
        let yes = Scripted::allow();
        let r = run(&tmp, &yes, "edit_file", args);
        assert!(r.ok, "{}", r.text);
        assert_eq!(std::fs::read_to_string(tmp.0.join("src/a.rs")).unwrap(), "fn a() -> i32 {\n    2\n}\n");
        assert_eq!(yes.kinds(), ["edit"]);
    }

    #[test]
    fn an_edit_that_does_not_match_or_is_ambiguous_is_explained_to_the_model() {
        let tmp = Tmp::new();
        tmp.file("a.txt", "x\nx\n");
        let yes = Scripted::allow();
        let r = run(&tmp, &yes, "edit_file", json!({"path": "a.txt", "old_string": "y", "new_string": "z"}));
        assert!(r.text.contains("not found"), "{}", r.text);
        let r = run(&tmp, &yes, "edit_file", json!({"path": "a.txt", "old_string": "x", "new_string": "z"}));
        assert!(r.text.contains("2 times"), "{}", r.text);
        let r = run(
            &tmp,
            &yes,
            "edit_file",
            json!({"path": "a.txt", "old_string": "x", "new_string": "z", "replace_all": true}),
        );
        assert!(r.ok);
        assert_eq!(std::fs::read_to_string(tmp.0.join("a.txt")).unwrap(), "z\nz\n");
        assert!(
            run(&tmp, &yes, "edit_file", json!({"path": "a.txt", "old_string": "", "new_string": "z"}))
                .text
                .contains("create_file")
        );
    }

    #[test]
    fn a_file_with_windows_line_ends_is_edited_with_unix_line_ends_in_the_request() {
        let tmp = Tmp::new();
        tmp.file("w.txt", "one\r\ntwo\r\nthree\r\n");
        let r = run(
            &tmp,
            &Scripted::allow(),
            "edit_file",
            json!({"path": "w.txt", "old_string": "one\ntwo\n", "new_string": "1\n2\n"}),
        );
        assert!(r.ok, "{}", r.text);
        assert_eq!(std::fs::read_to_string(tmp.0.join("w.txt")).unwrap(), "1\r\n2\r\nthree\r\n");
    }

    #[test]
    fn a_new_file_needs_the_client_and_never_lands_outside_the_folder() {
        let tmp = Tmp::new();
        let no = Scripted::reject();
        assert!(!run(&tmp, &no, "create_file", json!({"path": "src/new.rs", "content": "fn n() {}\n"})).ok);
        assert!(!tmp.0.join("src/new.rs").exists());
        let yes = Scripted::allow();
        assert!(run(&tmp, &yes, "create_file", json!({"path": "src/new.rs", "content": "fn n() {}\n"})).ok);
        assert_eq!(std::fs::read_to_string(tmp.0.join("src/new.rs")).unwrap(), "fn n() {}\n");
        assert!(run(&tmp, &yes, "create_file", json!({"path": "src/new.rs", "content": "x"})).text.contains("exists"));
        let r = run(&tmp, &yes, "create_file", json!({"path": "../escape.txt", "content": "x"}));
        assert!(r.text.contains("outside"), "{}", r.text);
        assert!(!run(&tmp, &yes, "edit_file", json!({"path": ".git/config", "old_string": "a", "new_string": "b"})).ok);
        assert_eq!(yes.kinds(), ["edit"], "the refused writes were not even asked about");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_that_leaves_the_folder_does_not_let_a_write_through() {
        let tmp = Tmp::new();
        let other = Tmp::new();
        std::os::unix::fs::symlink(&other.0, tmp.0.join("link")).unwrap();
        let r = run(&tmp, &Scripted::allow(), "create_file", json!({"path": "link/x.txt", "content": "x"}));
        assert!(!r.ok && r.text.contains("outside"), "{}", r.text);
        assert!(!other.0.join("x.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leads_nowhere_counts_as_an_existing_file_before_the_client_is_asked() {
        let tmp = Tmp::new();
        std::os::unix::fs::symlink("gone.txt", tmp.0.join("link.txt")).unwrap();
        let yes = Scripted::allow();
        let r = run(&tmp, &yes, "create_file", json!({"path": "link.txt", "content": "x"}));
        assert!(!r.ok && r.text.contains("exists already"), "{}", r.text);
        assert!(yes.kinds().is_empty(), "asked about a file that cannot be made");
        assert!(!tmp.0.join("gone.txt").exists());
    }

    #[test]
    fn a_file_that_cannot_be_made_is_not_reported_as_existing() {
        let tmp = Tmp::new();
        let too_long = "a".repeat(300);
        let r = run(&tmp, &Scripted::allow(), "create_file", json!({"path": too_long, "content": "x"}));
        assert!(!r.ok && r.text.contains("cannot write"), "{}", r.text);
    }

    #[test]
    fn create_file_does_not_replace_a_file_that_appears_during_approval() {
        struct RaceApprover(PathBuf);
        impl Approver for RaceApprover {
            fn ask(&self, _ask: Ask<'_>) -> Approval {
                std::fs::write(&self.0, "appeared while waiting\n").unwrap();
                Approval::Allowed
            }
        }

        let tmp = Tmp::new();
        let raced = tmp.0.join("race.txt");
        let approver = RaceApprover(raced.clone());
        let cancel = AtomicBool::new(false);
        let ctx = ToolCtx {
            root: &tmp.0,
            approver: &approver,
            cancel: &cancel,
            command_timeout: Duration::from_secs(20),
            hidden_env: &[],
            present_mcp_url: None,
        };
        let r = execute("call-race", "create_file", &json!({"path": "race.txt", "content": "from agent\n"}), &ctx);
        assert!(!r.ok && r.text.contains("exists already"), "{}", r.text);
        assert_eq!(std::fs::read_to_string(&raced).unwrap(), "appeared while waiting\n");
    }

    #[cfg(unix)]
    #[test]
    fn edit_file_keeps_mode_and_internal_symlink() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let tmp = Tmp::new();
        tmp.file("run.sh", "#!/bin/sh\necho old\n");
        let target = tmp.0.join("run.sh");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink("run.sh", tmp.0.join("alias.sh")).unwrap();

        let r = run(
            &tmp,
            &Scripted::allow(),
            "edit_file",
            json!({"path": "alias.sh", "old_string": "echo old", "new_string": "echo new"}),
        );
        assert!(r.ok, "{}", r.text);
        assert!(std::fs::symlink_metadata(tmp.0.join("alias.sh")).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "#!/bin/sh\necho new\n");
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn a_command_runs_only_after_the_client_allows_it() {
        let tmp = Tmp::new();
        let no = Scripted::reject();
        let r = run(&tmp, &no, "run_command", json!({"command": "echo hello > ran.txt"}));
        assert!(!r.ok);
        assert!(!tmp.0.join("ran.txt").exists());
        let yes = Scripted::allow();
        let r = run(&tmp, &yes, "run_command", json!({"command": "echo hello"}));
        assert!(r.ok, "{}", r.text);
        assert!(r.text.starts_with("exit code: 0\n") && r.text.contains("hello"), "{}", r.text);
        assert_eq!(yes.kinds(), ["execute"]);
    }

    #[test]
    fn a_failing_command_reports_its_exit_code_and_stderr() {
        let tmp = Tmp::new();
        let r = run(&tmp, &Scripted::allow(), "run_command", json!({"command": "echo oops 1>&2 && exit 3"}));
        assert!(!r.ok);
        assert!(r.text.contains("exit code: 3") && r.text.contains("oops"), "{}", r.text);
    }

    #[test]
    fn a_command_does_not_inherit_the_model_key() {
        let tmp = Tmp::new();
        // The helper hides HOME and USERPROFILE the way the agent hides its key variable.
        let (name, value) =
            if cfg!(windows) { ("USERPROFILE", std::env::var("USERPROFILE")) } else { ("HOME", std::env::var("HOME")) };
        let Ok(value) = value else { return };
        let command = if cfg!(windows) { "echo [%USERPROFILE%]" } else { "echo [$HOME]" };
        let r = run(&tmp, &Scripted::allow(), "run_command", json!({"command": command}));
        assert!(r.ok && !r.text.contains(&value), "{name}: {}", r.text);
    }

    #[test]
    fn a_command_that_runs_too_long_is_stopped() {
        let tmp = Tmp::new();
        let command = if cfg!(windows) { "ping -n 30 127.0.0.1" } else { "sleep 30" };
        let started = Instant::now();
        let r = run(&tmp, &Scripted::allow(), "run_command", json!({"command": command, "timeout_secs": 1}));
        assert!(!r.ok && r.text.contains("stopped after 1 seconds"), "{}", r.text);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A process in a group of its own, which stopping another command must leave alone.
    #[cfg(unix)]
    struct Witness(std::process::Child);
    #[cfg(unix)]
    impl Witness {
        fn start() -> Witness {
            use std::os::unix::process::CommandExt;
            let mut sleep = Command::new("sleep");
            sleep.arg("60").process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            Witness(sleep.spawn().unwrap())
        }
        fn alive(&mut self) -> bool {
            self.0.try_wait().unwrap().is_none()
        }
    }
    #[cfg(unix)]
    impl Drop for Witness {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Starts a child in the background, writes its pid to `child.pid` and waits for it.
    #[cfg(unix)]
    const WITH_A_CHILD: &str = "sleep 60 & echo $! > pid.tmp && mv pid.tmp child.pid; wait";

    /// Whether the process runs. A killed one that nobody has reaped, as in a container without an init, does not.
    #[cfg(unix)]
    fn running(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only asks whether the process exists.
        let exists = unsafe { libc::kill(pid, 0) } == 0;
        exists && !std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.contains(") Z "))
    }

    /// Whether the process is gone within five seconds.
    #[cfg(unix)]
    fn ends(pid: libc::pid_t) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while running(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        !running(pid)
    }

    #[cfg(unix)]
    fn child_pid(dir: &Path) -> libc::pid_t {
        let pid =
            std::fs::read_to_string(dir.join("child.pid")).expect("the child was started").trim().parse().unwrap();
        assert!(pid > 1, "{pid}");
        pid
    }

    #[cfg(unix)]
    #[test]
    fn a_command_past_its_time_is_stopped_with_its_children_and_nothing_else() {
        let tmp = Tmp::new();
        let mut witness = Witness::start();
        let r = run(&tmp, &Scripted::allow(), "run_command", json!({"command": WITH_A_CHILD, "timeout_secs": 5}));
        assert!(r.text.contains("stopped after 5 seconds"), "{}", r.text);
        assert!(ends(child_pid(&tmp.0)), "the child of the command is still running");
        assert!(witness.alive(), "a process outside the command was killed");
    }

    #[cfg(unix)]
    #[test]
    fn a_cancelled_command_is_stopped_with_its_children_and_nothing_else() {
        let tmp = Tmp::new();
        let mut witness = Witness::start();
        let cancel = AtomicBool::new(false);
        let r = std::thread::scope(|s| {
            s.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(10);
                while !tmp.0.join("child.pid").exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                cancel.store(true, Ordering::Relaxed);
            });
            run_until(&tmp, &Scripted::allow(), "run_command", json!({"command": WITH_A_CHILD}), &cancel)
        });
        assert!(r.cancelled, "{}", r.text);
        assert!(ends(child_pid(&tmp.0)), "the child of the command is still running");
        assert!(witness.alive(), "a process outside the command was killed");
    }

    #[test]
    fn long_output_keeps_its_start_and_its_end() {
        let text = format!("{}{}{}", "a".repeat(5000), "m".repeat(20000), "z".repeat(9000));
        let out = squeeze(&text);
        assert!(out.starts_with("aaaa") && out.ends_with("zzzz"));
        assert!(out.contains("bytes left out"));
        assert!(out.len() < OUTPUT_HEAD + OUTPUT_TAIL + 100);
    }

    #[test]
    fn describing_a_call_names_its_kind_and_absolute_path() {
        let root = Path::new("/work/demo");
        let d = describe(root, "edit_file", &json!({"path": "src/../src/a.rs"}));
        assert_eq!(d.kind, "edit");
        assert_eq!(d.paths.iter().map(|p| p.replace('\\', "/")).collect::<Vec<_>>(), ["/work/demo/src/a.rs"]);
        assert_eq!(describe(root, "run_command", &json!({"command": "cargo test"})).kind, "execute");
        assert_eq!(describe(root, "search_text", &json!({"pattern": "x"})).kind, "search");
        assert_eq!(describe(root, "nonsense", &json!({})).kind, "other");
    }
}
