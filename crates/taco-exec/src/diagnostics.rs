//! Compiler diagnostics from `cargo --message-format=json`, with paths rewritten from the
//! executing node's worktree to workspace paths (spec 8). The UI that asked for the task never
//! sees the path of a directory on another machine.

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Error,
    Warning,
    Note,
    Help,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// Relative to the workspace root, with `/` separators. When `external` is set the file
    /// is outside the worktree (a dependency in the registry, the standard library) and the
    /// path is kept as the compiler printed it.
    pub path: String,
    pub external: bool,
    pub line_start: u32,
    pub column_start: u32,
    pub line_end: u32,
    pub column_end: u32,
    pub primary: bool,
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub level: Level,
    pub message: String,
    pub code: Option<String>,
    pub spans: Vec<Span>,
    /// The text rustc would print, with the worktree root removed from paths in it.
    pub rendered: Option<String>,
}

/// Rewrites paths under the executing node's worktree root to workspace-relative ones.
#[derive(Clone, Debug)]
pub struct PathRewriter {
    root: String,
}

fn normalize(path: &str) -> String {
    let p = path.replace('\\', "/");
    p.strip_prefix("//?/").map(str::to_owned).unwrap_or(p)
}

fn is_absolute(p: &str) -> bool {
    p.starts_with('/') || p.as_bytes().get(1) == Some(&b':')
}

impl PathRewriter {
    pub fn new(worktree_root: &str) -> Self {
        PathRewriter { root: normalize(worktree_root).trim_end_matches('/').to_owned() }
    }

    /// A rewriter for a reader that does not know where the node's worktree is: relative paths
    /// are tidied, absolute ones are reported as outside the workspace.
    pub fn unrooted() -> Self {
        PathRewriter { root: String::new() }
    }

    /// The workspace path of `path`, and whether it lies outside the worktree.
    pub fn rewrite(&self, path: &str) -> (String, bool) {
        let p = normalize(path);
        if !is_absolute(&p) {
            return (p.trim_start_matches("./").to_owned(), false);
        }
        match self.strip_root(&p) {
            Some(rel) => (rel.to_owned(), false),
            None => (p, true),
        }
    }

    fn strip_root<'a>(&self, p: &'a str) -> Option<&'a str> {
        // A drive letter is case-insensitive; the rest of a Windows path is too on NTFS, and
        // folding both is harmless for the one worktree a task runs in.
        if self.root.is_empty() {
            return None;
        }
        let windows = self.root.as_bytes().get(1) == Some(&b':');
        if p.len() < self.root.len() || !p.is_char_boundary(self.root.len()) {
            return None;
        }
        let (head, rest) = p.split_at(self.root.len());
        let same = if windows { head.eq_ignore_ascii_case(&self.root) } else { head == self.root };
        if same && (rest.is_empty() || rest.starts_with('/')) { Some(rest.trim_start_matches('/')) } else { None }
    }

    /// Removes the worktree root from free text such as rustc's rendered output.
    pub fn rewrite_text(&self, text: &str) -> String {
        if self.root.is_empty() {
            return text.to_owned();
        }
        let mut out = text.to_owned();
        let variants = [self.root.clone(), self.root.replace('/', "\\")];
        for v in variants {
            for sep in ["/", "\\"] {
                out = out.replace(&format!("{v}{sep}"), "");
            }
        }
        out
    }
}

/// Parses one line of `cargo --message-format=json` output. Only `compiler-message` lines give
/// a diagnostic; everything else (artifacts, build scripts, plain text) gives `None`.
pub fn parse_cargo_message_line(line: &str, rewriter: &PathRewriter) -> Option<Diagnostic> {
    let line = line.trim();
    let start = line.find('{')?;
    let value: Value = serde_json::from_str(&line[start..]).ok()?;
    if value.get("reason")?.as_str()? != "compiler-message" {
        return None;
    }
    let m = value.get("message")?;
    let level = match m.get("level")?.as_str()? {
        "error" | "error: internal compiler error" => Level::Error,
        "warning" => Level::Warning,
        "note" => Level::Note,
        "help" => Level::Help,
        _ => return None,
    };
    let spans = m
        .get("spans")
        .and_then(Value::as_array)
        .map(|spans| {
            spans
                .iter()
                .filter_map(|s| {
                    let (path, external) = rewriter.rewrite(s.get("file_name")?.as_str()?);
                    let n = |k: &str| s.get(k).and_then(Value::as_u64).unwrap_or(0) as u32;
                    Some(Span {
                        path,
                        external,
                        line_start: n("line_start"),
                        column_start: n("column_start"),
                        line_end: n("line_end"),
                        column_end: n("column_end"),
                        primary: s.get("is_primary").and_then(Value::as_bool).unwrap_or(false),
                        label: s.get("label").and_then(Value::as_str).map(str::to_owned),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Diagnostic {
        level,
        message: m.get("message")?.as_str()?.to_owned(),
        code: m.get("code").and_then(|c| c.get("code")).and_then(Value::as_str).map(str::to_owned),
        spans,
        rendered: m.get("rendered").and_then(Value::as_str).map(|r| rewriter.rewrite_text(r)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/cargo-build.jsonl");

    #[test]
    fn unix_worktree_paths_become_workspace_paths() {
        let r = PathRewriter::new("/home/u/.taco/wt/abc/");
        assert_eq!(r.rewrite("/home/u/.taco/wt/abc/src/lib.rs"), ("src/lib.rs".into(), false));
        assert_eq!(r.rewrite("src/lib.rs"), ("src/lib.rs".into(), false));
        assert_eq!(r.rewrite("./src/lib.rs"), ("src/lib.rs".into(), false));
        // Sibling directory with the same prefix is not inside the root.
        assert_eq!(r.rewrite("/home/u/.taco/wt/abcd/src/lib.rs"), ("/home/u/.taco/wt/abcd/src/lib.rs".into(), true));
        assert!(r.rewrite("/rustc/1234/library/core/src/option.rs").1);
    }

    #[test]
    fn windows_worktree_paths_are_folded() {
        let r = PathRewriter::new(r"C:\Users\u\taco\wt\abc");
        assert_eq!(r.rewrite(r"c:\Users\u\taco\wt\abc\crates\x\src\lib.rs").0, "crates/x/src/lib.rs");
        assert_eq!(r.rewrite(r"\\?\C:\Users\u\taco\wt\abc\src\main.rs").0, "src/main.rs");
        assert_eq!(r.rewrite(r"crates\x\src\lib.rs"), ("crates/x/src/lib.rs".into(), false));
        assert!(r.rewrite(r"C:\Users\u\.cargo\registry\src\dep\lib.rs").1);
    }

    #[test]
    fn fixture_gives_error_and_warning_with_rewritten_paths() {
        let r = PathRewriter::new("/home/u/.taco/wt/abc");
        let all: Vec<_> = FIXTURE.lines().filter_map(|l| parse_cargo_message_line(l, &r)).collect();
        assert_eq!(all.len(), 2, "artifact and build-finished lines are skipped");

        let err = &all[0];
        assert_eq!(err.level, Level::Error);
        assert_eq!(err.code.as_deref(), Some("E0425"));
        assert_eq!(err.message, "cannot find value `y` in this scope");
        let span = &err.spans[0];
        assert_eq!(span.path, "crates/demo/src/lib.rs");
        assert!(span.primary && !span.external);
        assert_eq!((span.line_start, span.column_start, span.column_end), (3, 5, 6));
        assert!(err.rendered.as_ref().unwrap().contains("--> crates/demo/src/lib.rs:3:5"));
        assert!(!err.rendered.as_ref().unwrap().contains("/home/u"));

        let warn = &all[1];
        assert_eq!(warn.level, Level::Warning);
        assert_eq!(warn.spans[0].path, "src/main.rs");
    }
}
