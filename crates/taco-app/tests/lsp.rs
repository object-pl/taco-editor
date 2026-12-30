//! The language server client against a scripted server on in-process pipes: a file opened in
//! the editor is opened on the server, and what the server publishes lands in the problems panel.

use std::io::BufReader;
use std::sync::{Arc, Mutex};

use rustaco_lsp::{Connection, LspClient, read_message, write_message};
use serde_json::json;
use taco_app::{HostPaths, LspHandle, Msg, WorkspaceSpec, new_app};
use taco_node::lsp::{LspConnector, LspStream, LspTarget, NodeChoice};
use taco_ui::{Role, Ui};

fn frames(ui: &mut Ui, app: &mut taco_app::App, now: &mut f64, n: usize) {
    let mut platform = taco_platform::headless::HeadlessPlatform::default();
    for _ in 0..n {
        *now += 0.05;
        ui.set_time(*now);
        app.service(&mut ui.cx, &mut platform);
        ui.frame(*now, &mut |cx| app.view(cx));
    }
}

#[test]
fn published_diagnostics_become_problems_and_open_in_the_editor() {
    let dir = std::env::temp_dir().join(format!("taco-lsp-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/main.rs"), "fn main() {\n    let x = 1;\n}\n").unwrap();
    std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"m\"\n").unwrap();
    // No real server for this workspace.
    std::fs::create_dir_all(dir.join(".taco")).unwrap();
    std::fs::write(dir.join(".taco/settings.toml"), "auto_save = false\n[lsp]\nrust = \"off\"\n").unwrap();

    let (client_in, to_client) = std::io::pipe().unwrap();
    let (server_in, client_out) = std::io::pipe().unwrap();
    let server = std::thread::spawn(move || {
        let mut input = BufReader::new(server_in);
        let mut out = to_client;
        while let Ok(Some(msg)) = read_message(&mut input) {
            if msg["method"] == "textDocument/didOpen" {
                let uri = msg["params"]["textDocument"]["uri"].clone();
                let published = json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": { "uri": uri, "diagnostics": [
                        { "range": { "start": { "line": 1, "character": 8 }, "end": { "line": 1, "character": 9 } },
                          "severity": 2, "message": "unused variable: `x`\nlong explanation" }
                    ] }
                });
                write_message(&mut out, &published).unwrap();
            }
        }
    });
    let client = LspClient::new(Connection::new(client_in, client_out));

    let (mut ui, mut app) = new_app(false, vec![WorkspaceSpec::local(&dir).unwrap()], HostPaths::default());
    ui.set_viewport(1280.0, 800.0, 1.0);
    let mut now = 0.0;
    frames(&mut ui, &mut app, &mut now, 3);
    app.handle(&mut ui.cx, Msg::Open("src/main.rs".into()));
    frames(&mut ui, &mut app, &mut now, 3);
    app.set_language_server(&mut ui.cx, LspHandle::attach(client, "rust", &dir));
    let mut seen = false;
    for _ in 0..100 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        frames(&mut ui, &mut app, &mut now, 1);
        if !app.live().unwrap().problems.is_empty() {
            seen = true;
            break;
        }
    }
    assert!(seen, "the diagnostics arrived");
    let p = &app.live().unwrap().problems[0];
    assert_eq!((p.path.as_str(), p.line, p.column, p.error), ("src/main.rs", 1, 8, false));
    assert_eq!(p.message, "unused variable: `x`");

    // The problems panel lists it, and activating the row puts the caret on its line.
    app.handle(&mut ui.cx, Msg::TogglePanel(taco_app::Panel::Problems));
    frames(&mut ui, &mut app, &mut now, 3);
    let t = ui.accessibility();
    let option = t.expect(Role::ListBoxOption, "warning: unused variable: `x`, src/main.rs line 2");
    assert_eq!(option.position_in_set(), Some(1));
    app.handle(&mut ui.cx, Msg::OpenProblem(0));
    frames(&mut ui, &mut app, &mut now, 3);
    let editor = ui.accessibility().expect(Role::MultilineTextInput, "src/main.rs").caret_line();
    assert_eq!(editor.as_deref(), Some("    let x = 1;"));
    drop(app);
    drop(server);
    let _ = std::fs::remove_dir_all(dir);
}

/// The second implementation of the connector next to the one over iroh: a scripted server in
/// this process that publishes one warning per opened document, and remembers what it was
/// asked for.
struct Scripted {
    asked: Mutex<Vec<LspTarget>>,
}

impl LspConnector for Scripted {
    fn connect(&self, target: &LspTarget) -> std::io::Result<LspStream> {
        self.asked.lock().unwrap().push(target.clone());
        let (client_in, to_client) = std::io::pipe()?;
        let (server_in, client_out) = std::io::pipe()?;
        std::thread::spawn(move || {
            let mut input = BufReader::new(server_in);
            let mut out = to_client;
            while let Ok(Some(msg)) = read_message(&mut input) {
                if msg["method"] == "initialize" {
                    let reply = json!({ "jsonrpc": "2.0", "id": msg["id"], "result": { "capabilities": {} } });
                    write_message(&mut out, &reply).unwrap();
                }
                if msg["method"] == "textDocument/didOpen" {
                    let uri = msg["params"]["textDocument"]["uri"].clone();
                    let published = json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": { "uri": uri, "diagnostics": [
                            { "range": { "start": { "line": 0, "character": 3 }, "end": { "line": 0, "character": 7 } },
                              "severity": 1, "message": "from the node" }
                        ] }
                    });
                    write_message(&mut out, &published).unwrap();
                }
            }
        });
        Ok(LspStream { reader: Box::new(client_in), writer: Box::new(client_out), node: "desk".into() })
    }
}

#[test]
fn a_node_setting_asks_the_connector_and_its_diagnostics_become_problems() {
    let dir = std::env::temp_dir().join(format!("taco-lsp-node-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src/main.rs"),
        "fn main() {
}
",
    )
    .unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]
name = \"m\"
",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join(".taco")).unwrap();
    std::fs::write(
        dir.join(".taco/settings.toml"),
        "[lsp]
rust = \"node:auto\"
",
    )
    .unwrap();

    let (mut ui, mut app) = new_app(false, vec![WorkspaceSpec::local(&dir).unwrap()], HostPaths::default());
    ui.set_viewport(1280.0, 800.0, 1.0);
    let connector = Arc::new(Scripted { asked: Mutex::new(Vec::new()) });
    // The workspace was opened before the host had a connection; setting it starts the server.
    app.set_lsp_connector(connector.clone());
    let mut now = 0.0;
    frames(&mut ui, &mut app, &mut now, 3);
    app.handle(&mut ui.cx, Msg::Open("src/main.rs".into()));
    let mut seen = false;
    for _ in 0..200 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        frames(&mut ui, &mut app, &mut now, 1);
        if !app.live().unwrap().problems.is_empty() {
            seen = true;
            break;
        }
    }
    assert!(seen, "the diagnostics from the node arrived");
    let asked = connector.asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].choice, NodeChoice::Auto);
    assert_eq!(asked[0].program, "rust-analyzer");
    assert_eq!(std::fs::canonicalize(&asked[0].root).unwrap(), std::fs::canonicalize(&dir).unwrap());
    let p = &app.live().unwrap().problems[0];
    assert_eq!(
        (p.path.as_str(), p.line, p.column, p.error, p.message.as_str()),
        ("src/main.rs", 0, 3, true, "from the node")
    );
    drop(asked);
    drop(app);
    let _ = std::fs::remove_dir_all(dir);
}

/// A connector that waits for the test before it answers: a dial that takes its time.
struct Gated {
    inner: Arc<Scripted>,
    gate: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl LspConnector for Gated {
    fn connect(&self, target: &LspTarget) -> std::io::Result<LspStream> {
        self.gate.lock().unwrap().recv().unwrap();
        self.inner.connect(target)
    }
}

/// A group in which the device `beta` is being dialed.
struct Dialing;

impl taco_node::group::GroupConnector for Dialing {
    fn view(&self) -> taco_node::group::GroupView {
        let mut me = taco_node::group::DeviceView::named("alpha");
        me.this = true;
        me.online = true;
        me.id = "aaaa1111".into();
        let mut beta = taco_node::group::DeviceView::named("beta");
        beta.id = "bbbb2222".into();
        beta.idle = true;
        beta.online = true;
        beta.connecting = true;
        taco_node::group::GroupView { group: "0123abcd".into(), devices: vec![me, beta], notes: Vec::new() }
    }
}

#[test]
fn a_language_server_on_a_device_that_slept_says_connecting_once_and_then_that_it_is_ready() {
    let dir = std::env::temp_dir().join(format!("taco-lsp-connecting-{}", std::process::id()));
    std::fs::create_dir_all(dir.join(".taco")).unwrap();
    std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"m\"\n").unwrap();
    std::fs::write(dir.join(".taco/settings.toml"), "auto_save = false\n[lsp]\nrust = \"node:auto\"\n").unwrap();
    let (mut ui, mut app) = new_app(false, vec![WorkspaceSpec::local(&dir).unwrap()], HostPaths::default());
    ui.set_viewport(1280.0, 800.0, 1.0);
    let (open_gate, gate) = std::sync::mpsc::channel();
    app.set_group_connector(Arc::new(Dialing));
    app.set_lsp_connector(Arc::new(Gated {
        inner: Arc::new(Scripted { asked: Mutex::new(Vec::new()) }),
        gate: Mutex::new(gate),
    }));
    let mut now = 0.0;
    let status = |ui: &Ui| ui.accessibility().expect(Role::Status, "Status").value().unwrap_or("").to_owned();
    frames(&mut ui, &mut app, &mut now, 8);
    let said = status(&ui);
    assert!(said.contains("Connecting to beta..."), "{said}");
    // Looking again does not say it again: the line stays as it is and other lines still replace it.
    frames(&mut ui, &mut app, &mut now, 8);
    assert_eq!(status(&ui), said);
    open_gate.send(()).unwrap();
    let mut ready = false;
    for _ in 0..200 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        frames(&mut ui, &mut app, &mut now, 1);
        if status(&ui).contains("is ready") {
            ready = true;
            break;
        }
    }
    assert!(ready, "{}", status(&ui));
    drop(app);
    let _ = std::fs::remove_dir_all(dir);
}
