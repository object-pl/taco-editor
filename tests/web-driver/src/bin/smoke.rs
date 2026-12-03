//! A manual run of the browser criterion (alpha criterion 5) in one browser: pair, open a file,
//! type, see a diagnostic from the node's rust-analyzer, save, and compare the file on the node.
//!
//! ```text
//! taco-web-smoke --browser firefox --url http://127.0.0.1:8099/ \
//!     --code-file ~/browser-taco/run/group/pair.code --project ~/browser-taco/run/project --out shots/
//! ```
//!
//! With `--project-ssh HOST` the project folder (`--project`) is on that machine, read over ssh: the
//! node runs on a remote machine and the browser reaches it through a relay
//! (`scripts/internet-check.sh`). Prints one line per step and writes screenshots to `--out`.
//! The exit code is 1 when a step fails.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use serde_json::Value;
use taco_web_driver::{Kind, Session, SessionOptions, find_node};

fn until<T>(what: &str, ms: u64, mut f: impl FnMut() -> Result<Option<T>, String>) -> Result<T, String> {
    let end = Instant::now() + Duration::from_millis(ms);
    loop {
        if let Some(v) = f()? {
            return Ok(v);
        }
        if Instant::now() > end {
            return Err(format!("timed out waiting for {what}"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn save(out: &Path, name: &str, bytes: &[u8]) {
    if let Err(e) = std::fs::write(out.join(name), bytes) {
        eprintln!("cannot write {name}: {e}");
    }
}

fn steps(
    session: &mut Session,
    kind: &str,
    args: &HashMap<String, String>,
    out: &Path,
    say: &dyn Fn(&str),
) -> Result<(), String> {
    let facts = session.facts()?;
    let fact = |k: &str| facts[k].as_str().unwrap_or("none").to_owned();
    say(&format!(
        "ready: backend={} project={} fonts={} lsp={}",
        fact("backend"),
        fact("project"),
        fact("fonts"),
        fact("lsp")
    ));
    save(out, &format!("{kind}-1-open.png"), &session.screenshot()?);

    let tree = session.tree()?;
    let nodes = tree["nodes"].as_array().cloned().unwrap_or_default();
    let mut roles: Vec<&str> = nodes.iter().filter_map(|n| n["role"].as_str()).collect();
    roles.dedup();
    roles.sort_unstable();
    roles.dedup();
    say(&format!("tree has {} nodes; roles: {}", nodes.len(), roles.join(", ")));
    let src =
        until("the folder src in the tree", 30_000, || Ok(find_node(&session.tree()?, "tree item", "src", false)))?;
    session.click_node(&src)?;
    let main = until("main.rs in the tree", 30_000, || Ok(find_node(&session.tree()?, "tree item", "main.rs", false)))?;
    session.click_node(&main)?;
    until("the tab main.rs", 30_000, || Ok(find_node(&session.tree()?, "tab", "main.rs", false)))?;
    say("main.rs is open in a tab");
    save(out, &format!("{kind}-2-file.png"), &session.screenshot()?);

    // The editor has the focus after opening a file; replace the first line.
    session.key("ctrl-a")?;
    let marker = format!("// typed in {kind}");
    session.text(&format!("{marker}\nfn main() {{\n    let x: u32 = \"no\";\n    println!(\"{{x}}\");\n}}\n"))?;
    say("typed into the editor");
    until("the unsaved mark in the status", 30_000, || {
        let tree = session.tree()?;
        let status = tree["nodes"].as_array().and_then(|n| n.iter().find(|n| n["role"] == "Status")).cloned();
        Ok(status.filter(|s| !s["label"].as_str().or(s["value"].as_str()).unwrap_or("").is_empty()))
    })?;
    session.key("ctrl-s")?;
    let project = args.get("project").ok_or("--project is required")?;
    let file = format!("{}/src/main.rs", project.trim_end_matches('/'));
    let on_node = || -> Result<String, String> {
        match args.get("project-ssh") {
            Some(host) => {
                let o = Command::new("ssh").args([host.as_str(), "cat", &file]).output().map_err(|e| e.to_string())?;
                Ok(String::from_utf8_lossy(&o.stdout).into_owned())
            }
            None => Ok(std::fs::read_to_string(&file).unwrap_or_default()),
        }
    };
    until("the saved file on the node", 30_000, || Ok(on_node()?.contains(&marker).then_some(())))?;
    say("saved: the file on the node has the typed text");
    let problem = until("a diagnostic from rust-analyzer", 120_000, || {
        let f = session.facts()?;
        let n: u64 = f["problems"].as_str().and_then(|p| p.parse().ok()).unwrap_or(0);
        Ok((n > 0).then_some(f))
    })?;
    say(&format!(
        "rust-analyzer reported {} problem(s), lsp={}",
        problem["problems"].as_str().unwrap_or("?"),
        problem["lsp"].as_str().unwrap_or("?")
    ));
    let rail = find_node(&session.tree()?, "button", "Problems", false).ok_or("no Problems button")?;
    session.click_node(&rail)?;
    let rows: Vec<Value> = until("the problems list", 30_000, || {
        let t = session.tree()?;
        let all = t["nodes"].as_array().cloned().unwrap_or_default();
        let has_list = all.iter().any(|n| {
            let role = n["role"].as_str().unwrap_or("").to_lowercase();
            (role.contains("listbox") || role.contains("list"))
                && n["label"].as_str().unwrap_or("").to_lowercase().contains("problem")
        });
        if !has_list {
            return Ok(None);
        }
        let rows: Vec<Value> = all
            .into_iter()
            .filter(|n| {
                let role = n["role"].as_str().unwrap_or("").to_lowercase();
                (role.contains("option") || role.contains("listitem"))
                    && n["label"].as_str().unwrap_or("").contains("main.rs")
            })
            .collect();
        Ok((!rows.is_empty()).then_some(rows))
    })?;
    let labels: Vec<&str> = rows.iter().filter_map(|n| n["label"].as_str()).collect();
    say(&format!("the problems panel lists: {}", labels.join(" | ")));
    save(out, &format!("{kind}-4-problems.png"), &session.screenshot()?);
    save(
        out,
        &format!("{kind}-4-tree.json"),
        serde_json::to_string_pretty(&session.tree()?).unwrap_or_default().as_bytes(),
    );
    Ok(())
}

fn main() -> ExitCode {
    let mut args: HashMap<String, String> = HashMap::new();
    let raw: Vec<String> = std::env::args().skip(1).collect();
    for pair in raw.windows(2) {
        if let Some(name) = pair[0].strip_prefix("--") {
            args.insert(name.to_owned(), pair[1].clone());
        }
    }
    let kind_name = args.get("browser").cloned().unwrap_or_else(|| "firefox".into());
    let kind = match Kind::parse(&kind_name) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let out = PathBuf::from(args.get("out").cloned().unwrap_or_else(|| ".".into()));
    let _ = std::fs::create_dir_all(&out);
    let say = |m: &str| println!("[{kind_name}] {m}");
    let (Some(url), Some(code_file)) = (args.get("url"), args.get("code-file")) else {
        eprintln!(
            "usage: taco-web-smoke --browser firefox|chromium --url URL --code-file FILE --project DIR [--project-ssh HOST] [--out DIR]"
        );
        return ExitCode::from(2);
    };
    let code = std::fs::read_to_string(code_file).unwrap_or_default().trim().to_owned();
    let mut session =
        match Session::open(SessionOptions { kind, url: url.clone(), code: Some(code), viewport: (1280, 800) }) {
            Ok(s) => s,
            Err(e) => {
                say(&format!("FAILED: {e}"));
                return ExitCode::FAILURE;
            }
        };
    let result = steps(&mut session, &kind_name, &args, &out, &say);
    let failed = result.is_err();
    if let Err(e) = result {
        say(&format!("FAILED: {e}"));
        if let Ok(facts) = session.facts() {
            say(&format!("facts at the failure: {facts}"));
        }
        if let Ok(png) = session.screenshot() {
            save(&out, &format!("{kind_name}-failed.png"), &png);
        }
        save(&out, &format!("{kind_name}-console.txt"), session.console().join("\n").as_bytes());
        if let Ok(tree) = session.tree() {
            save(
                &out,
                &format!("{kind_name}-tree.json"),
                serde_json::to_string_pretty(&tree).unwrap_or_default().as_bytes(),
            );
        }
    }
    session.close();
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}
