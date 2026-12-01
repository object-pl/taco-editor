//! Asks a node of the group for a language server and prints what it publishes: the check of
//! `taco/lsp/1` without an editor.
//!
//!   cargo run -p taco-node-runner --example lsp_probe -- --group-dir DIR --root PROJECT_DIR \
//!       --file src/main.rs [--node NAME|auto] [--program rust-analyzer] [--seconds 60]
//!
//! DIR is the group directory of this device (`device.key`, `group.state`, `peers.txt`); the
//! probe is a tablet-like node that takes no work. It opens FILE with its text from disk, waits
//! for diagnostics and prints each as `path:line:column: severity: message`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use rustaco_lsp::{Connection, ServerMessage};
use serde_json::json;
use taco_net::RelayChoice;
use taco_net::lsp_proxy::file_uri;
use taco_node::caps::FormFactor;
use taco_node::lsp::{LspTarget, NodeChoice};
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::node::Node;
use taco_node_runner::runner::RunConfig;
use taco_policy::MachineSettings;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get = |name: &str| args.windows(2).find(|w| w[0] == format!("--{name}")).map(|w| w[1].clone());
    let need = |name: &str| get(name).ok_or_else(|| format!("--{name} is required"));
    let group_dir = need("group-dir")?;
    let root = PathBuf::from(need("root")?);
    let file = need("file")?;
    let program = get("program").unwrap_or_else(|| "rust-analyzer".into());
    let seconds: u64 = get("seconds").and_then(|s| s.parse().ok()).unwrap_or(60);
    let choice = match get("node").as_deref() {
        None | Some("auto") => NodeChoice::Auto,
        Some(name) => NodeChoice::Named(name.to_owned()),
    };

    let mut config = RunConfig::new(GroupDir::new(&group_dir), "probe");
    config.form_factor = FormFactor::Tablet;
    config.relay = RelayChoice::None;
    config.machine = MachineSettings::from_toml(
        "[[exclude]]\nkind = \"build\"\n[[exclude]]\nkind = \"test\"\n[[exclude]]\nkind = \"format\"\n\
         [[exclude]]\nkind = \"agent\"\n[[exclude]]\nkind = \"lsp\"\n",
    )
    .map_err(|e| e.to_string())?;
    let node = Node::start(config).map_err(|e| e.to_string())?;

    // Gossip needs a moment before the group is in view.
    let deadline = Instant::now() + Duration::from_secs(30);
    while node.status().peers_online.is_empty() {
        if Instant::now() > deadline {
            return Err("no node of the group answered in 30 s".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    println!("group: {:?}", node.status().peers_online.iter().map(|p| p.name.as_str()).collect::<Vec<_>>());

    let target = LspTarget { choice, program, args: Vec::new(), root: root.clone() };
    let stream = node.lsp_connector().connect(&target).map_err(|e| e.to_string())?;
    println!("server on node {}", stream.node);
    let conn = Connection::new(stream.reader, stream.writer);
    let started = Instant::now();
    let init = conn
        .request(
            "initialize",
            json!({
                "processId": null,
                "rootUri": file_uri(&root),
                "capabilities": { "textDocument": { "publishDiagnostics": {} } },
                "workspaceFolders": [{ "uri": file_uri(&root), "name": "probe" }],
            }),
            Duration::from_secs(120),
        )
        .map_err(|e| e.to_string())?;
    conn.notify("initialized", json!({})).map_err(|e| e.to_string())?;
    println!("initialized in {:?}: {}", started.elapsed(), init["serverInfo"]);
    let text = std::fs::read_to_string(root.join(&file)).map_err(|e| e.to_string())?;
    let uri = format!("{}/{file}", file_uri(&root));
    conn.notify(
        "textDocument/didOpen",
        json!({ "textDocument": { "uri": uri, "languageId": "rust", "version": 1, "text": text } }),
    )
    .map_err(|e| e.to_string())?;

    let end = Instant::now() + Duration::from_secs(seconds);
    let mut seen = 0;
    while Instant::now() < end {
        match conn.messages().recv_timeout(Duration::from_millis(500)) {
            Ok(ServerMessage::Notification { method, params }) if method == "textDocument/publishDiagnostics" => {
                for d in params["diagnostics"].as_array().into_iter().flatten() {
                    seen += 1;
                    println!(
                        "{}:{}:{}: severity {}: {}",
                        params["uri"].as_str().unwrap_or(""),
                        d["range"]["start"]["line"],
                        d["range"]["start"]["character"],
                        d["severity"],
                        d["message"].as_str().unwrap_or("").lines().next().unwrap_or("")
                    );
                }
                if seen > 0 {
                    break;
                }
            }
            Ok(ServerMessage::Request { id, method, .. }) => {
                println!("request from the server: {method}");
                let _ = conn.respond(id, serde_json::Value::Null);
            }
            Ok(ServerMessage::Notification { method, params }) => {
                let text = params["message"].as_str().unwrap_or("");
                println!("notification: {method} {}", text.lines().next().unwrap_or(""));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    drop(conn);
    node.stop().map_err(|e| e.to_string())?;
    if seen == 0 { Err("no diagnostics arrived".into()) } else { Ok(()) }
}
