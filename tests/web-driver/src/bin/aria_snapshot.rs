//! Reads the ARIA mirror pages that `cargo test -p taco-app --test screen_reader` writes
//! (`TACO_ARIA_HTML_DIR`) with the accessibility tree of a real browser, for alpha criterion 6 on
//! the web: what a browser screen reader is given for "open a file, move through it, accept a
//! completion". Prints the tree of each page as `role "name"` lines, writes the full Chromium
//! accessibility tree (names, roles, descriptions, live regions) next to the page as
//! `<name>.ax.json`, and exits with 1 when an expectation fails. The pages are the mirror
//! `taco-platform-web` builds in the DOM, as text (`aria::html_of`); the WebAssembly module itself
//! is not run here.
//!
//! ```text
//! taco-aria-snapshot <dir with the .html files> [--browser chromium|firefox]
//! ```
//!
//! Chromium is read through `Accessibility.getFullAXTree`, which has the lines as text nodes.
//! Firefox has no protocol call for its accessibility tree, so its checks read the roles, names
//! and states from the DOM of the mirror.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::{Value, json};
use taco_web_driver::{Browser, Kind, Launch};

struct Check {
    failures: Vec<String>,
}

impl Check {
    fn expect(&mut self, what: &str, ok: bool) {
        println!("{} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            self.failures.push(what.to_owned());
        }
    }
}

/// One row of the accessibility tree: what the checks read.
fn rows_of(nodes: &[Value]) -> Vec<Value> {
    nodes
        .iter()
        .filter(|n| n["ignored"] != true)
        .map(|n| {
            let props: std::collections::HashMap<&str, &Value> = n["properties"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| Some((p["name"].as_str()?, &p["value"]["value"])))
                .collect();
            let prop = |k: &str| props.get(k).map_or(Value::Null, |v| (*v).clone());
            json!({
                "role": n["role"]["value"],
                "name": n["name"]["value"],
                "description": n["description"]["value"],
                "value": n["value"]["value"],
                "live": prop("live"),
                "selected": prop("selected"),
                "expanded": prop("expanded"),
                "multiline": prop("multiline"),
                "activedescendant": prop("activedescendant"),
            })
        })
        .collect()
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or("")
}

/// The mirror's roles and names from the DOM, for Firefox.
const DOM_ROWS: &str = r#"(() => [...document.querySelectorAll("[role]")].map((el) => ({
  role: el.getAttribute("role"),
  name: el.getAttribute("aria-label") ?? el.textContent.trim(),
  selected: el.getAttribute("aria-selected") === "true",
  multiline: el.getAttribute("aria-multiline") === "true",
})))()"#;

fn check_page(browser: &mut Browser, kind: Kind, dir: &Path, file: &Path, check: &mut Check) -> Result<(), String> {
    let name = file.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_owned();
    let absolute = std::fs::canonicalize(file).map_err(|e| e.to_string())?;
    let url = format!("file://{}", absolute.display().to_string().trim_start_matches(r"\\?\").replace('\\', "/"));
    let url = if url.starts_with("file:///") { url } else { url.replacen("file://", "file:///", 1) };
    browser.goto(&url)?;
    println!("\n== {name} ({}) ==", kind.name());
    let rows = if kind == Kind::Chromium {
        let rows = rows_of(&browser.ax_tree()?);
        let json = serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?;
        std::fs::write(dir.join(format!("{name}.ax.json")), json + "\n").map_err(|e| e.to_string())?;
        rows
    } else {
        browser.eval(DOM_ROWS)?.as_array().cloned().unwrap_or_default()
    };
    for r in &rows {
        if !text(r, "role").is_empty() && !matches!(text(r, "role"), "none" | "generic" | "InlineTextBox") {
            let selected = if r["selected"] == true { " [selected]" } else { "" };
            println!("- {} \"{}\"{selected}", text(r, "role"), text(r, "name"));
        }
    }
    let has = |role: &str, name: &str| rows.iter().any(|r| text(r, "role") == role && text(r, "name") == name);
    if name == "file-open" {
        let textbox = rows.iter().find(|r| text(r, "role") == "textbox" && text(r, "name") == "src/main.rs");
        check.expect("file-open: a textbox named src/main.rs is in the accessibility tree", textbox.is_some());
        check.expect("file-open: it is multi-line", textbox.is_some_and(|t| t["multiline"] == true));
        if kind == Kind::Chromium {
            check.expect(
                "file-open: it describes the caret position",
                textbox.is_some_and(|t| text(t, "description").starts_with("Line 2 of 4, column 1.")),
            );
            check.expect(
                "file-open: the lines are text in the tree",
                rows.iter().any(|r| text(r, "name").contains("println!(\"hello\");")),
            );
            check.expect(
                "file-open: the tab and the tree are named",
                has("tab", "main.rs") && rows.iter().any(|r| text(r, "role") == "tree"),
            );
        }
    }
    if name == "completion" {
        check.expect("completion: a listbox named Completions", has("listbox", "Completions"));
        let options: Vec<&Value> = rows.iter().filter(|r| text(r, "role") == "option").collect();
        check.expect(
            "completion: several named options",
            options.len() >= 2 && options.iter().all(|o| !text(o, "name").is_empty()),
        );
        check.expect("completion: one option is selected", options.iter().any(|o| o["selected"] == true));
        check.expect(
            "completion (selection): the selected option is println!",
            options.iter().any(|o| o["selected"] == true && text(o, "name").starts_with("println!")),
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(dir) = args.first().filter(|a| !a.starts_with("--")).map(PathBuf::from) else {
        eprintln!("usage: taco-aria-snapshot <dir> [--browser chromium|firefox]");
        return ExitCode::from(2);
    };
    let browser_name =
        args.iter().position(|a| a == "--browser").and_then(|i| args.get(i + 1)).map_or("chromium", String::as_str);
    let kind = match Kind::parse(browser_name) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let mut files: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(rd) => {
            rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "html")).collect()
        }
        Err(e) => {
            eprintln!("cannot read {}: {e}", dir.display());
            return ExitCode::from(2);
        }
    };
    files.sort();
    let mut browser = match Browser::launch(&Launch::plain(kind)) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut check = Check { failures: Vec::new() };
    for file in &files {
        if let Err(e) = check_page(&mut browser, kind, &dir, file, &mut check) {
            check.expect(&format!("{}: {e}", file.display()), false);
        }
    }
    browser.close();
    if !check.failures.is_empty() {
        eprintln!("\n{} expectation(s) failed", check.failures.len());
        return ExitCode::FAILURE;
    }
    println!("\nall expectations hold");
    ExitCode::SUCCESS
}
