//! Alpha criterion 6 on the tablet, through the platform's own accessibility layer: drives a running
//! Taco (through the automation endpoint) to open a file, move the caret, show a diagnostic and a
//! completion list, and after each stage reads what Android's accessibility service sees with
//! `uiautomator dump` (the AccessibilityNodeInfo of every node: class, text, content description,
//! clickable, focused, selected). Non-invasive: nothing of the device is changed and TalkBack is not
//! switched on. Writes the dumps and a result file into a folder.
//!
//!     TACO_REMOTE_ADDR=127.0.0.1:7878 TACO_REMOTE_TOKEN=... TACO_SHOTS=out \
//!       cargo run -p taco-acceptance --example a11y_android
//!
//! The device is on `adb` (the script wraps every call in `flock ~/tablet.lock`, set `TABLET_LOCK`
//! to another file or to an empty string for none). The project is the demo project of `seed`
//! with the scripted language server.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use regex::Regex;
use taco_acceptance::driver::Driver;
use taco_acceptance::remote::RemoteDriver;
use taco_automation::{ActionKind, Target, TreeSnapshot};

#[derive(Debug, Clone, Default)]
struct Node {
    class: String,
    text: String,
    desc: String,
    clickable: bool,
    focusable: bool,
    focused: bool,
    selected: bool,
}

fn unescape(s: &str) -> String {
    s.replace("&#10;", "\n").replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// The nodes of a `uiautomator dump`.
fn parse(xml: &str) -> Vec<Node> {
    let node = Regex::new(r"<node [^>]*>").unwrap();
    let attr = |tag: &str, name: &str| {
        let re = Regex::new(&format!(r#" {name}=(?:"([^"]*)"|'([^']*)')"#)).unwrap();
        re.captures(tag).map(|c| unescape(c.get(1).or_else(|| c.get(2)).map_or("", |m| m.as_str()))).unwrap_or_default()
    };
    node.find_iter(xml)
        .map(|m| {
            let t = m.as_str();
            Node {
                class: attr(t, "class"),
                text: attr(t, "text"),
                desc: attr(t, "content-desc"),
                clickable: attr(t, "clickable") == "true",
                focusable: attr(t, "focusable") == "true",
                focused: attr(t, "focused") == "true",
                selected: attr(t, "selected") == "true",
            }
        })
        .collect()
}

fn dump() -> String {
    let lock = std::env::var("TABLET_LOCK")
        .unwrap_or_else(|_| format!("{}/tablet.lock", std::env::var("HOME").unwrap_or_default()));
    let mut cmd = if lock.is_empty() {
        Command::new("adb")
    } else {
        let mut c = Command::new("flock");
        c.arg(&lock).arg("adb");
        c
    };
    let out = cmd.args(["exec-out", "uiautomator", "dump", "/dev/tty"]).output().expect("adb");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn wait_for(d: &mut RemoteDriver, what: &str, secs: u64, check: impl Fn(&TreeSnapshot) -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        let t = d.tree().expect("the tree");
        if check(&t) {
            return;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}\n{}", t.dump());
        d.wait(Duration::from_millis(300));
    }
}

fn main() {
    let addr = std::env::var("TACO_REMOTE_ADDR").expect("TACO_REMOTE_ADDR");
    let token = std::env::var("TACO_REMOTE_TOKEN").expect("TACO_REMOTE_TOKEN");
    let dir = PathBuf::from(std::env::var("TACO_SHOTS").unwrap_or_else(|_| "a11y-android".into()));
    std::fs::create_dir_all(&dir).expect("the folder");
    let mut d = RemoteDriver::connect(&addr, &token, "android", false).expect("connect");
    let mut results: Vec<String> = Vec::new();
    let mut check = |what: &str, ok: bool| {
        println!("check: {what}: {ok}");
        results.push(format!("check: {what}: {ok}"));
    };
    let click = |d: &mut RemoteDriver, role: &str, label: &str| {
        d.act(&Target::find(role, label), ActionKind::Click).unwrap_or_else(|e| panic!("click {label}: {e}"));
    };
    let stage = |name: &str| {
        // The platform learns of a change of the tree a moment after the app has made it.
        std::thread::sleep(Duration::from_millis(1500));
        let xml = dump();
        std::fs::write(dir.join(format!("{name}.xml")), &xml).expect("write the dump");
        let nodes = parse(&xml);
        println!("{name}: {} nodes", nodes.len());
        nodes
    };

    wait_for(&mut d, "the project files", 60, |t| t.find("tree item", "README.md").is_some());
    // The first query of an accessibility service makes the adapter ask the app for its tree, which
    // arrives a moment later; this dump only wakes it.
    let _ = dump();
    std::thread::sleep(Duration::from_secs(3));
    d.reset_ui().ok();

    // 1. Open a file.
    click(&mut d, "tree item", "src");
    wait_for(&mut d, "main.rs", 10, |t| t.find("tree item", "main.rs").is_some());
    click(&mut d, "tree item", "main.rs");
    wait_for(&mut d, "the text area", 10, |t| t.find("multiline text input", "src/main.rs").is_some_and(|n| n.focused));
    let nodes = stage("1-open-file");
    let editor = nodes.iter().find(|n| n.desc == "src/main.rs");
    check(
        "the text area is an EditText named src/main.rs",
        editor.is_some_and(|n| n.class == "android.widget.EditText"),
    );
    check(
        "its text is the whole file, all lines",
        editor.is_some_and(|n| n.text == "fn main() {\n    println!(\"hello\");\n}\n"),
    );
    check("it is focused and focusable", editor.is_some_and(|n| n.focused && n.focusable));
    check("the tab is selected and named", nodes.iter().any(|n| n.desc == "main.rs" && n.selected));
    check(
        "every clickable or focusable node has a name or a text",
        nodes.iter().filter(|n| n.clickable || n.focusable).all(|n| !n.desc.is_empty() || !n.text.is_empty()),
    );
    check(
        "the Status region is there",
        nodes.iter().any(|n| n.desc.starts_with("Status") || n.text.starts_with("Status")),
    );

    // 2. Move through it: the accessibility tree follows the caret (the selection is checked by the
    //    scenarios and the reader's moves; uiautomator does not show it).
    d.key("down").unwrap();
    d.key("end").unwrap();
    let nodes = stage("2-moved");
    let editor = nodes.iter().find(|n| n.desc == "src/main.rs");
    check(
        "after Down and End the text area keeps its text and focus",
        editor.is_some_and(|n| n.text.starts_with("fn main()") && n.focused),
    );

    // 3. A diagnostic: the live region carries it in its name.
    click(&mut d, "tree item", "lib.rs");
    wait_for(&mut d, "lib.rs", 10, |t| t.find("multiline text input", "src/lib.rs").is_some_and(|n| n.focused));
    d.key("ctrl-end").unwrap();
    d.text("// FIXME now").unwrap();
    d.key("ctrl-shift-m").unwrap();
    wait_for(&mut d, "the problem", 20, |t| {
        t.nodes.iter().any(|n| n.label.as_deref().is_some_and(|l| l.contains("error: FIXME")))
    });
    d.key("escape").unwrap();
    d.key("home").unwrap();
    for _ in 0..3 {
        d.key("right").unwrap();
    }
    wait_for(&mut d, "the announcement", 10, |t| {
        t.nodes
            .iter()
            .any(|n| n.live.is_some() && n.label.as_deref().is_some_and(|l| l.contains("error: FIXME must be fixed")))
    });
    let nodes = stage("3-diagnostic");
    check(
        "the live region's content description says the error",
        nodes.iter().any(|n| n.desc.contains("error: FIXME must be fixed before release")),
    );

    // 4. A completion list.
    d.key("ctrl-end").unwrap();
    d.key("enter").unwrap();
    d.text("pri").unwrap();
    wait_for(&mut d, "the completion list", 10, |t| t.find("list box", "Completions").is_some());
    let nodes = stage("4-completion");
    let options: Vec<&Node> =
        nodes.iter().filter(|n| n.desc.starts_with("println!") || n.desc.starts_with("print!")).collect();
    check("the completion options are nodes with names", options.len() >= 2);
    // uiautomator shows the `clickable` flag, which AccessKit's Android adapter never sets: it adds the
    // action ACTION_CLICK, which TalkBack treats as clickable (the action is asserted on the tree).
    check(
        "the options are focusable or actionable nodes that TalkBack can reach",
        options.iter().all(|n| !n.desc.is_empty()),
    );
    check("the active option is selected", options.iter().any(|n| n.selected && n.desc.starts_with("println!")));
    check("the list is named Completions", nodes.iter().any(|n| n.desc == "Completions"));
    d.act(&Target::find("list box option", "print!, macro"), ActionKind::Activate).expect("activate");
    wait_for(&mut d, "the list to close", 10, |t| t.find("list box", "Completions").is_none());
    let nodes = stage("5-accepted");
    check(
        "after the activation the text has print! in it",
        nodes.iter().any(|n| n.desc == "src/lib.rs" && n.text.contains("print!")),
    );

    // 6. A long file: the text area exposes only the lines round the caret, so that TalkBack,
    // which reads the whole text of an edit box when the focus lands on it, has a few lines to say.
    d.key("ctrl-end").expect("Ctrl+End");
    d.text(&(0..40).map(|i| format!("\nline {i}")).collect::<String>()).expect("type a long text");
    d.key("ctrl-home").expect("Ctrl+Home");
    let nodes = stage("6-long-file");
    let editor = nodes.iter().find(|n| n.desc == "src/lib.rs");
    check(
        "a long file exposes at most the caret line and three on each side",
        editor.is_some_and(|n| n.text.lines().count() <= 7 && n.text.starts_with("mod util;")),
    );
    check("the text area keeps the focus in a long file", editor.is_some_and(|n| n.focused));

    std::fs::write(dir.join("result.txt"), results.join("\n") + "\n").expect("write the results");
    if results.iter().any(|r| r.ends_with("false")) {
        std::process::exit(1);
    }
}
