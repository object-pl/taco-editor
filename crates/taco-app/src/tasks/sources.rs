//! What the test explorer reads from the sources before anything runs: the Rust tests of a file
//! (`#[test]` functions with the modules around them), the scenarios of a Gherkin feature, and
//! the step definition a step belongs to.

use regex::Regex;

/// A `#[test]` function found in a source file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RustTest {
    /// The name libtest gives it: modules and function, joined with `::`.
    pub id: String,
    /// The group it is shown in: `unit tests` for crate sources, the file for `tests/`.
    pub suite: String,
    pub line: usize,
}

/// The modules a file adds to the path of its tests, and the group the tests are shown in.
fn file_scope(path: &str) -> (Vec<String>, String) {
    let parts: Vec<&str> = path.split('/').collect();
    if let Some(i) = parts.iter().position(|p| *p == "src") {
        let mut modules: Vec<String> = parts[i + 1..].iter().map(|p| p.trim_end_matches(".rs").to_owned()).collect();
        let last = modules.pop().unwrap_or_default();
        // `lib.rs`, `main.rs` and `mod.rs` are the module they sit in.
        let is_root = matches!(last.as_str(), "lib" | "main" | "mod");
        if !is_root {
            modules.push(last);
        }
        // `src/bin/tool.rs` is the root of another crate.
        if modules.first().is_some_and(|m| m == "bin") {
            modules.remove(0);
            modules.clear();
        }
        return (modules, "unit tests".into());
    }
    if let Some(i) = parts.iter().position(|p| *p == "tests") {
        return (Vec::new(), parts[i..].join("/"));
    }
    (Vec::new(), "unit tests".into())
}

/// Removes comments and the content of string literals from a line, so braces and attributes in
/// them are not counted. Block comments are not tracked across lines.
fn code_of(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            match c {
                '\\' => {
                    chars.next();
                }
                '"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '/' if chars.peek() == Some(&'/') => break,
            '\'' => {
                // A char literal such as '{' (a lifetime has no closing quote soon after).
                let rest: String = chars.clone().take(3).collect();
                if rest.starts_with("\\") && rest.ends_with('\'') || rest.chars().nth(1) == Some('\'') {
                    let n = if rest.starts_with('\\') { 3 } else { 2 };
                    for _ in 0..n {
                        chars.next();
                    }
                } else {
                    out.push(c);
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn is_test_attribute(code: &str) -> bool {
    let t = code.trim();
    let Some(inner) = t.strip_prefix("#[").and_then(|r| r.strip_suffix(']')) else { return false };
    let name = inner.split('(').next().unwrap_or(inner).trim();
    name == "test" || name.ends_with("::test")
}

fn word_after<'a>(code: &'a str, keyword: &str) -> Option<&'a str> {
    let at = code.find(&format!("{keyword} "))?;
    // The keyword must start a word.
    if at > 0 && code.as_bytes()[at - 1].is_ascii_alphanumeric() {
        return None;
    }
    let rest = code[at + keyword.len()..].trim_start();
    let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

/// The tests of one Rust source file, in file order.
pub fn scan_rust(path: &str, text: &str) -> Vec<RustTest> {
    let (file_modules, suite) = file_scope(path);
    let mut out = Vec::new();
    // Modules opened with `mod name {`, with the brace depth before their opening brace.
    let mut stack: Vec<(String, i64)> = Vec::new();
    let mut depth = 0i64;
    let mut pending = false;
    for (n, line) in text.lines().enumerate() {
        let code = code_of(line);
        let trimmed = code.trim();
        if is_test_attribute(trimmed) {
            pending = true;
        } else if pending && trimmed.starts_with("#[") {
            // Another attribute of the same function.
        } else if pending && !trimmed.is_empty() {
            if let Some(name) = word_after(trimmed, "fn") {
                let mut parts = file_modules.clone();
                parts.extend(stack.iter().map(|(m, _)| m.clone()));
                parts.push(name.to_owned());
                out.push(RustTest { id: parts.join("::"), suite: suite.clone(), line: n + 1 });
            }
            pending = false;
        }
        let before = depth;
        let opens = code.matches('{').count() as i64;
        let closes = code.matches('}').count() as i64;
        let opens_module = trimmed.contains('{')
            && (trimmed.starts_with("mod ")
                || trimmed.starts_with("pub mod ")
                || trimmed.starts_with("pub(crate) mod "));
        if opens_module && let Some(name) = word_after(trimmed, "mod") {
            stack.push((name.to_owned(), before));
        }
        depth += opens - closes;
        while stack.last().is_some_and(|(_, d)| *d >= depth) {
            stack.pop();
        }
    }
    out
}

/// A step of a scenario.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub keyword: String,
    pub text: String,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scenario {
    pub name: String,
    pub line: usize,
    pub tags: Vec<String>,
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feature {
    pub name: String,
    pub line: usize,
    pub tags: Vec<String>,
    pub scenarios: Vec<Scenario>,
}

/// Reads a `.feature` file. Backgrounds, tables, doc strings and comments are skipped.
pub fn parse_feature(text: &str) -> Option<Feature> {
    let mut feature: Option<Feature> = None;
    let mut tags: Vec<String> = Vec::new();
    let mut in_scenario = false;
    let mut in_doc = false;
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.starts_with("\"\"\"") || line.starts_with("```") {
            in_doc = !in_doc;
            continue;
        }
        if in_doc || line.is_empty() || line.starts_with('#') || line.starts_with('|') {
            continue;
        }
        if line.starts_with('@') {
            tags.extend(line.split_whitespace().map(|t| t.trim_start_matches('@').to_owned()));
            continue;
        }
        if let Some(name) = line.strip_prefix("Feature:") {
            feature = Some(Feature {
                name: name.trim().to_owned(),
                line: n + 1,
                tags: std::mem::take(&mut tags),
                scenarios: Vec::new(),
            });
            in_scenario = false;
            continue;
        }
        let Some(f) = feature.as_mut() else { continue };
        let scenario_name = ["Scenario Outline:", "Scenario Template:", "Scenario:", "Example:"]
            .iter()
            .find_map(|k| line.strip_prefix(k));
        if let Some(name) = scenario_name {
            f.scenarios.push(Scenario {
                name: name.trim().to_owned(),
                line: n + 1,
                tags: std::mem::take(&mut tags),
                steps: Vec::new(),
            });
            in_scenario = true;
            continue;
        }
        if line.starts_with("Background:") || line.starts_with("Rule:") || line.starts_with("Examples:") {
            in_scenario = line.starts_with("Examples:") && in_scenario;
            tags.clear();
            if !line.starts_with("Examples:") {
                in_scenario = false;
            }
            continue;
        }
        if in_scenario
            && let Some(s) = f.scenarios.last_mut()
            && let Some((keyword, rest)) = ["Given", "When", "Then", "And", "But", "*"]
                .iter()
                .find_map(|k| line.strip_prefix(k).filter(|r| r.starts_with(' ')).map(|r| (*k, r)))
        {
            s.steps.push(Step { keyword: keyword.to_owned(), text: rest.trim().to_owned(), line: n + 1 });
        }
    }
    feature
}

/// The string literals of a line of Rust that start with `^`: the regular expressions that
/// register steps of a Gherkin runner are anchored.
fn anchored_literals(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'r' && matches!(b.get(i + 1), Some(b'#') | Some(b'"')) {
            let mut j = i + 1;
            let mut hashes = 0;
            while b.get(j) == Some(&b'#') {
                hashes += 1;
                j += 1;
            }
            if b.get(j) == Some(&b'"') {
                let close = format!("\"{}", "#".repeat(hashes));
                if let Some(end) = line[j + 1..].find(&close) {
                    out.push(line[j + 1..j + 1 + end].to_owned());
                    i = j + 1 + end + close.len();
                    continue;
                }
            }
        }
        if b[i] == b'"' {
            let mut s = String::new();
            let mut j = i + 1;
            let mut closed = false;
            while j < b.len() {
                match b[j] {
                    b'\\' if j + 1 < b.len() => {
                        match b[j + 1] {
                            b'n' => s.push('\n'),
                            b't' => s.push('\t'),
                            c => s.push(c as char),
                        }
                        j += 2;
                    }
                    b'"' => {
                        closed = true;
                        break;
                    }
                    _ => {
                        let ch = line[j..].chars().next().unwrap_or(' ');
                        s.push(ch);
                        j += ch.len_utf8();
                    }
                }
            }
            if closed {
                out.push(s);
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out.into_iter().filter(|s| s.starts_with('^')).collect()
}

/// The line of Rust text that defines the step `step`: the first anchored regular expression
/// literal that matches it.
pub fn find_step_definition(step: &str, source: &str) -> Option<usize> {
    for (n, line) in source.lines().enumerate() {
        for literal in anchored_literals(line) {
            if Regex::new(&literal).is_ok_and(|re| re.is_match(step)) {
                return Some(n + 1);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_are_found_with_their_modules_and_lines() {
        let src = r##"
pub fn helper() { let _ = "#[test] fn fake() {"; }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds() {}

    #[test]
    #[should_panic]
    fn panics() {}

    mod nested {
        #[tokio::test]
        async fn deep() {}
    }

    fn not_a_test() {}
}
"##;
        let found = scan_rust("crates/demo/src/math.rs", src);
        let ids: Vec<&str> = found.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["math::tests::adds", "math::tests::panics", "math::tests::nested::deep"]);
        assert_eq!(found[0].line, 9);
        assert!(found.iter().all(|t| t.suite == "unit tests"));
        let top = scan_rust("src/lib.rs", "#[test]\nfn at_the_top() {}\n");
        assert_eq!(top[0].id, "at_the_top");
        let integration = scan_rust("crates/demo/tests/flow.rs", "#[test]\nfn works() {}\n");
        assert_eq!((integration[0].id.as_str(), integration[0].suite.as_str()), ("works", "tests/flow.rs"));
        assert_eq!(scan_rust("src/a/mod.rs", "#[test] fn x() {}\n#[test]\nfn y() {}\n")[0].id, "a::y");
    }

    #[test]
    fn a_feature_gives_scenarios_with_tags_and_steps() {
        let text = "@wip\nFeature: Open files\n  Background:\n    Given a thing\n\n  @fast @files\n  Scenario: Open one\n    Given the demo project is open\n    When I open \"a.rs\" from the file tree\n    # a comment\n    Then the tab \"a.rs\" is shown\n    And the status line contains \"ok\"\n\n  Scenario Outline: Many\n    Given <x>\n    Examples:\n      | x |\n      | 1 |\n";
        let f = parse_feature(text).expect("a feature");
        assert_eq!((f.name.as_str(), f.line, f.tags.as_slice()), ("Open files", 2, ["wip".to_owned()].as_slice()));
        assert_eq!(f.scenarios.len(), 2);
        let s = &f.scenarios[0];
        assert_eq!((s.name.as_str(), s.line, s.steps.len()), ("Open one", 7, 4));
        assert_eq!(s.tags, ["fast", "files"]);
        assert_eq!(
            (s.steps[1].keyword.as_str(), s.steps[1].text.as_str(), s.steps[1].line),
            ("When", "I open \"a.rs\" from the file tree", 9)
        );
        assert_eq!(f.scenarios[1].steps.len(), 1, "the examples table adds no step");
        assert!(parse_feature("nothing").is_none());
    }

    #[test]
    fn a_step_finds_its_definition_among_anchored_regexes() {
        let src = "fn a() {}\n  .given(None, re(r#\"^the demo project is open$\"#), open as Run)\n(r#\"^I open \"((?:[^\"\\\\]|\\\\.)*)\" from the file tree$\"#, open_from_tree),\nlet n = \"^plain \\\\d+$\";\n";
        assert_eq!(find_step_definition("the demo project is open", src), Some(2));
        assert_eq!(find_step_definition("I open \"src/main.rs\" from the file tree", src), Some(3));
        assert_eq!(find_step_definition("plain 42", src), Some(4));
        assert_eq!(find_step_definition("no such step", src), None);
    }
}
