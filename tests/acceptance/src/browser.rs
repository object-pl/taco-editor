//! The browser adapter of the Driver port: the web build of Taco in headless Firefox or Chrome,
//! a node that hosts the session and a relay between them (phase 9, alpha criterion 5).
//!
//! [`WebNode`] starts what the page needs: an `iroh-relay` in development mode (plain HTTP on
//! loopback), a `taco-node` with the demo project as its session and the web bundle, and reads
//! the pairing code it writes. [`BrowserDriver`] starts `tests/web/driver.mjs` (Playwright), which
//! opens the page, pairs it and then answers the Driver port's questions: the tree is the ARIA
//! mirror of the page, a click lands where the node's bounds are, keys and text are typed into the
//! page, the screenshot is the browser's own.
//!
//! The browser automation stays in `tests/web`; nothing of it is part of the shipped code. The
//! adapter needs the binaries and the bundle, named by environment variables (see
//! [`WebSettings`]); `scripts/web-smoke.sh` and `docs/testing.md` say how they are made.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Value, json};
use taco_automation::{ActionKind, Target, TreeSnapshot};

use crate::driver::{Driver, DriverError, Profile, Result};

/// What the browser adapter needs from the environment.
#[derive(Clone, Debug)]
pub struct WebSettings {
    /// `firefox` or `chromium` (`TACO_BROWSER`).
    pub browser: String,
    /// The `taco-node` binary (`TACO_WEB_NODE`).
    pub node: PathBuf,
    /// The `iroh-relay` binary (`TACO_WEB_RELAY`), by default the one on the `PATH`.
    pub relay: PathBuf,
    /// The built bundle, `web/dist` (`TACO_WEB_DIST`).
    pub dist: PathBuf,
    /// `tests/web` with its `node_modules` (`TACO_WEB_TOOLS`).
    pub tools: PathBuf,
}

impl WebSettings {
    pub fn from_env() -> WebSettings {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let need = |k: &str| var(k).unwrap_or_else(|| panic!("{k} must be set for TACO_DRIVER=browser"));
        WebSettings {
            browser: var("TACO_BROWSER").unwrap_or_else(|| "firefox".to_owned()),
            node: PathBuf::from(need("TACO_WEB_NODE")),
            relay: PathBuf::from(var("TACO_WEB_RELAY").unwrap_or_else(|| "iroh-relay".to_owned())),
            dist: var("TACO_WEB_DIST").map_or_else(|| repo.join("web").join("dist"), PathBuf::from),
            tools: var("TACO_WEB_TOOLS").map_or_else(|| repo.join("tests").join("web"), PathBuf::from),
        }
    }
}

/// What `cargo test` puts in the environment of a test is not for the node and the language server it
/// starts: rust-analyzer would build the project it serves into the target directory of this
/// workspace. Only `CARGO_HOME` stays, so cargo still finds its registry.
fn without_cargo_env(command: &mut Command) -> &mut Command {
    for (name, _) in std::env::vars_os() {
        let name_text = name.to_string_lossy();
        if name_text.starts_with("CARGO") && name_text != "CARGO_HOME" || name_text == "RUSTFLAGS" {
            command.env_remove(&name);
        }
    }
    command
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port()).expect("a free port")
}

fn wait_for(what: &str, limit: Duration, mut ready: impl FnMut() -> bool) -> std::result::Result<(), String> {
    let end = Instant::now() + limit;
    while !ready() {
        if Instant::now() >= end {
            return Err(format!("timed out waiting for {what}"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn can_connect(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

/// A relay and a node serving a project folder to a browser. Dropping it stops both.
pub struct WebNode {
    relay: Child,
    node: Child,
    work: PathBuf,
    /// The address of the page.
    pub url: String,
    code_file: PathBuf,
}

impl WebNode {
    /// Starts the relay and the node on loopback ports. `project` is the folder the node serves
    /// as the session; its name in the page is `demo`.
    pub fn start(settings: &WebSettings, project: &Path) -> std::result::Result<WebNode, String> {
        let n =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos();
        let work = std::env::temp_dir().join(format!("taco-web-{}-{n}", std::process::id()));
        let group = work.join("group");
        std::fs::create_dir_all(&group).map_err(|e| e.to_string())?;
        let (relay_port, web_port) = (free_port(), free_port());

        let config = work.join("relay.toml");
        std::fs::write(
            &config,
            format!(
                "enable_relay = true\nhttp_bind_addr = \"127.0.0.1:{relay_port}\"\nenable_quic_addr_discovery = false\nenable_metrics = false\n"
            ),
        )
        .map_err(|e| e.to_string())?;
        let relay_log = std::fs::File::create(work.join("relay.log")).map_err(|e| e.to_string())?;
        let mut relay = Command::new(&settings.relay)
            .args(["--dev", "--config-path"])
            .arg(&config)
            .stdout(relay_log.try_clone().map_err(|e| e.to_string())?)
            .stderr(relay_log)
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", settings.relay.display()))?;
        let relay_addr: SocketAddr =
            format!("127.0.0.1:{relay_port}").parse().map_err(|e: std::net::AddrParseError| e.to_string())?;
        if let Err(e) = wait_for("the relay", Duration::from_secs(20), || can_connect(relay_addr)) {
            let _ = relay.kill();
            return Err(e);
        }

        let init = Command::new(&settings.node)
            .args(["init", "--group-dir"])
            .arg(&group)
            .args(["--name", "test-node"])
            .output()
            .map_err(|e| format!("cannot start {}: {e}", settings.node.display()))?;
        if !init.status.success() {
            let _ = relay.kill();
            return Err(format!("taco-node init: {}", String::from_utf8_lossy(&init.stderr)));
        }
        let node_log = std::fs::File::create(work.join("node.log")).map_err(|e| e.to_string())?;
        let mut node = Command::new(&settings.node);
        without_cargo_env(&mut node);
        let mut node = node
            .args(["run", "--group-dir"])
            .arg(&group)
            .args(["--name", "test-node", "--relay"])
            .arg(format!("http://127.0.0.1:{relay_port}"))
            .arg("--web-workspace")
            .arg(format!("demo={}", project.display()))
            .arg("--web-listen")
            .arg(format!("127.0.0.1:{web_port}"))
            .arg("--web-assets")
            .arg(&settings.dist)
            .args(["--web-pair-secs", "3600"])
            .stdout(node_log.try_clone().map_err(|e| e.to_string())?)
            .stderr(node_log)
            .spawn()
            .map_err(|e| e.to_string())?;
        let code_file = group.join("pair.code");
        if let Err(e) = wait_for("the pairing code", Duration::from_secs(40), || {
            std::fs::read_to_string(&code_file).is_ok_and(|c| !c.trim().is_empty())
        }) {
            let log = std::fs::read_to_string(work.join("node.log")).unwrap_or_default();
            let _ = relay.kill();
            let _ = node.kill();
            return Err(format!("{e}\n{log}"));
        }
        Ok(WebNode { relay, node, work, url: format!("http://127.0.0.1:{web_port}/"), code_file })
    }

    /// The code the node shows now. It works once; the node writes a new one after each join.
    pub fn code(&self) -> String {
        std::fs::read_to_string(&self.code_file).unwrap_or_default().trim().to_owned()
    }

    /// The log of the node, for a failure message.
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.work.join("node.log")).unwrap_or_default()
    }
}

impl Drop for WebNode {
    fn drop(&mut self) {
        let _ = self.node.kill();
        let _ = self.node.wait();
        let _ = self.relay.kill();
        let _ = self.relay.wait();
        if std::env::var_os("TACO_WEB_KEEP").is_some() {
            eprintln!("browser: kept {} (node.log, relay.log)", self.work.display());
        } else {
            let _ = std::fs::remove_dir_all(&self.work);
        }
    }
}

/// A page in a headless browser, driven through `tests/web/driver.mjs`.
pub struct BrowserDriver {
    profile: Profile,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next: u64,
}

impl BrowserDriver {
    /// Opens the node's page in the browser and pairs it with the node's code.
    pub fn open(settings: &WebSettings, node: &WebNode) -> Result<BrowserDriver> {
        let mut child = Command::new("node")
            .arg(settings.tools.join("driver.mjs"))
            .current_dir(&settings.tools)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| DriverError(format!("cannot start node for tests/web/driver.mjs: {e}")))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut driver =
            BrowserDriver { profile: Profile { name: "browser", files: true }, child, stdin, stdout, next: 1 };
        let facts = driver.call(json!({
            "op": "open",
            "browser": settings.browser,
            "url": node.url,
            "code": node.code(),
            "viewport": [1280, 800],
        }));
        match facts {
            Ok(f) => {
                eprintln!("browser: {} opened, backend {}", settings.browser, f["backend"].as_str().unwrap_or("?"));
                Ok(driver)
            }
            Err(e) => Err(DriverError(format!("{e}\nnode log:\n{}", node.log()))),
        }
    }

    fn call(&mut self, mut request: Value) -> Result<Value> {
        let id = self.next;
        self.next += 1;
        request["id"] = json!(id);
        writeln!(self.stdin, "{request}").map_err(|e| DriverError(format!("the browser driver is gone: {e}")))?;
        self.stdin.flush().map_err(|e| DriverError(e.to_string()))?;
        let mut line = String::new();
        self.stdout.read_line(&mut line).map_err(|e| DriverError(e.to_string()))?;
        if line.is_empty() {
            return Err(DriverError("the browser driver ended".into()));
        }
        let answer: Value = serde_json::from_str(&line).map_err(|e| DriverError(format!("{e}: {line}")))?;
        if answer["ok"].as_bool() == Some(true) {
            Ok(answer["result"].clone())
        } else {
            Err(DriverError(answer["error"].as_str().unwrap_or("the browser driver failed").to_owned()))
        }
    }

    /// The lines the page wrote to its console, for a failure message.
    pub fn console(&mut self) -> Vec<String> {
        self.call(json!({"op": "console"}))
            .ok()
            .and_then(|v| {
                v["lines"].as_array().map(|a| a.iter().filter_map(|l| l.as_str().map(str::to_owned)).collect())
            })
            .unwrap_or_default()
    }
}

impl Drop for BrowserDriver {
    fn drop(&mut self) {
        let _ = self.call(json!({"op": "close"}));
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Driver for BrowserDriver {
    fn profile(&self) -> &Profile {
        &self.profile
    }

    fn tree(&mut self) -> Result<TreeSnapshot> {
        let v = self.call(json!({"op": "tree"}))?;
        serde_json::from_value(v).map_err(|e| DriverError(format!("the tree of the page: {e}")))
    }

    fn act(&mut self, target: &Target, kind: ActionKind) -> Result<()> {
        let tree = self.tree()?;
        let node = tree.resolve(target).ok_or_else(|| DriverError(format!("no node for {target:?}")))?;
        let b = node.bounds.ok_or_else(|| DriverError("the node has no bounds".into()))?;
        // The mirror gives physical pixels; the page takes CSS pixels. A focus request is a click on
        // the node as well: the page has no other way to move the application's focus.
        let _ = kind;
        let scale = if tree.scale > 0.0 { tree.scale } else { 1.0 };
        let (x, y) = ((b[0] + b[2]) / 2.0 / scale, (b[1] + b[3]) / 2.0 / scale);
        self.call(json!({"op": "click", "x": x, "y": y})).map(|_| ())
    }

    fn key(&mut self, keys: &str) -> Result<()> {
        self.call(json!({"op": "key", "keys": keys})).map(|_| ())
    }

    fn text(&mut self, text: &str) -> Result<()> {
        self.call(json!({"op": "text", "text": text})).map(|_| ())
    }

    fn screenshot(&mut self) -> Result<Vec<u8>> {
        let v = self.call(json!({"op": "screenshot"}))?;
        let png = v["png"].as_str().ok_or_else(|| DriverError("no picture".into()))?;
        base64::engine::general_purpose::STANDARD.decode(png).map_err(|e| DriverError(e.to_string()))
    }

    fn wait(&mut self, duration: Duration) {
        let _ = self.call(json!({"op": "wait", "ms": duration.as_millis() as u64}));
    }
}
