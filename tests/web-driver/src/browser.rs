//! A headless browser and one page in it. Chromium is driven through the Chrome DevTools Protocol,
//! Firefox through WebDriver BiDi (Firefox dropped CDP in version 129); both over the WebSocket of
//! [`Conn`]. [`Browser`] has the same few operations for either: navigate, evaluate a JavaScript
//! expression and get its JSON, click at a point, press a chord, type text, take a screenshot,
//! read the console. The Chromium-only accessibility tree is [`Browser::ax_tree`].

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Value, json};

use crate::conn::Conn;
use crate::keys::{self, Key, Modifier};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Chromium,
    Firefox,
}

impl Kind {
    pub fn parse(name: &str) -> Result<Kind, String> {
        match name {
            "chromium" | "chrome" => Ok(Kind::Chromium),
            "firefox" => Ok(Kind::Firefox),
            other => Err(format!("unknown browser {other} (chromium or firefox)")),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Chromium => "chromium",
            Kind::Firefox => "firefox",
        }
    }
}

/// How to start a browser.
#[derive(Clone, Debug)]
pub struct Launch {
    pub kind: Kind,
    /// Command line arguments after the ones every launch has (Chromium) or Firefox preferences.
    pub args: Vec<String>,
    pub prefs: Vec<(String, Value)>,
    pub env: Vec<(String, String)>,
    pub viewport: (u32, u32),
}

impl Launch {
    /// The browser with its own defaults.
    pub fn plain(kind: Kind) -> Launch {
        Launch { kind, args: Vec::new(), prefs: Vec::new(), env: Vec::new(), viewport: (1280, 800) }
    }

    /// The settings that give the page WebGL on a machine without a GPU, which is what a CI runner
    /// is: SwiftShader for Chromium, the software rasterizer for Firefox.
    pub fn for_taco(kind: Kind) -> Launch {
        let mut launch = Launch::plain(kind);
        match kind {
            Kind::Chromium => {
                launch.args = ["--enable-unsafe-swiftshader", "--use-angle=swiftshader", "--ignore-gpu-blocklist"]
                    .map(String::from)
                    .to_vec();
            }
            Kind::Firefox => {
                // Headless Firefox on a machine without a GPU blocklist-checks WebGL away.
                launch.prefs = vec![
                    ("webgl.force-enabled".into(), json!(true)),
                    ("webgl.disabled".into(), json!(false)),
                    ("webgl.enable-webgl2".into(), json!(true)),
                    ("gfx.webrender.software".into(), json!(true)),
                    ("layers.acceleration.disabled".into(), json!(true)),
                ];
            }
        }
        launch
    }
}

enum Backend {
    Cdp { session: String },
    Bidi { context: String },
}

pub struct Browser {
    kind: Kind,
    child: Child,
    profile: PathBuf,
    conn: Conn,
    backend: Backend,
    console: Vec<String>,
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port()).expect("a free port")
}

/// Where the browser binary is: the variable `TACO_CHROMIUM` or `TACO_FIREFOX`, the `PATH`, then
/// the folder `scripts/fetch-browsers.sh` fills (`TACO_BROWSERS`, default `~/.cache/taco-browsers`).
pub fn find_binary(kind: Kind) -> Result<PathBuf, String> {
    let (var, names): (&str, &[&str]) = match kind {
        Kind::Chromium => {
            ("TACO_CHROMIUM", &["chrome", "chromium", "chromium-browser", "google-chrome", "google-chrome-stable"])
        }
        Kind::Firefox => ("TACO_FIREFOX", &["firefox"]),
    };
    if let Some(path) = std::env::var_os(var).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    let exe = |name: &str| format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let fetched = std::env::var_os("TACO_BROWSERS")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|h| PathBuf::from(h).join(".cache").join("taco-browsers"))
        })
        .unwrap_or_default();
    let candidates: Vec<PathBuf> = match kind {
        Kind::Chromium => {
            vec![
                fetched.join("chromium").join("chrome-linux64").join("chrome"),
                fetched.join("chromium").join("chrome"),
            ]
        }
        Kind::Firefox => vec![fetched.join("firefox").join("firefox").join("firefox")],
    };
    for c in candidates {
        if c.is_file() {
            return Ok(c);
        }
    }
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        for name in names {
            let p = dir.join(exe(name));
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    Err(format!("no {} found: install it, set {var}, or run scripts/fetch-browsers.sh", kind.name()))
}

fn profile_dir(kind: Kind) -> Result<PathBuf, String> {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos();
    let dir = std::env::temp_dir().join(format!("taco-{}-{}-{n}", kind.name(), std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn log_tail(profile: &Path) -> String {
    let text = std::fs::read_to_string(profile.join("browser.log")).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(15)..].join("\n")
}

impl Browser {
    pub fn launch(launch: &Launch) -> Result<Browser, String> {
        let binary = find_binary(launch.kind)?;
        let profile = profile_dir(launch.kind)?;
        let log = std::fs::File::create(profile.join("browser.log")).map_err(|e| e.to_string())?;
        let mut command = Command::new(&binary);
        command.envs(launch.env.iter().map(|(k, v)| (k, v))).stdin(Stdio::null());
        let kill = |child: &mut Child| {
            let _ = child.kill();
            let _ = child.wait();
        };
        match launch.kind {
            Kind::Chromium => {
                // No sandbox: the page is the test's own bundle on loopback, and a CI container
                // or a root shell has no user namespaces for it.
                command
                    .args([
                        "--headless=new",
                        "--remote-debugging-port=0",
                        "--no-first-run",
                        "--no-default-browser-check",
                    ])
                    .args(["--no-sandbox", "--disable-background-networking", "--disable-dev-shm-usage"])
                    .arg(format!("--user-data-dir={}", profile.join("data").display()))
                    .args(&launch.args)
                    .arg("about:blank");
                std::fs::create_dir_all(profile.join("data")).map_err(|e| e.to_string())?;
                let mut child = command
                    .stdout(log.try_clone().map_err(|e| e.to_string())?)
                    .stderr(log)
                    .spawn()
                    .map_err(|e| format!("cannot start {}: {e}", binary.display()))?;
                let active = profile.join("data").join("DevToolsActivePort");
                let end = Instant::now() + Duration::from_secs(40);
                let (port, path) = loop {
                    if let Ok(text) = std::fs::read_to_string(&active) {
                        let mut lines = text.lines();
                        if let (Some(port), Some(path)) = (lines.next(), lines.next())
                            && let Ok(port) = port.trim().parse::<u16>()
                        {
                            break (port, path.trim().to_owned());
                        }
                    }
                    if child.try_wait().ok().flatten().is_some() || Instant::now() > end {
                        kill(&mut child);
                        return Err(format!(
                            "{} did not open its DevTools port\n{}",
                            binary.display(),
                            log_tail(&profile)
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                };
                let mut conn = match Conn::connect(port, &path) {
                    Ok(c) => c,
                    Err(e) => {
                        kill(&mut child);
                        return Err(e);
                    }
                };
                let session = (|| {
                    let target = conn.call("Target.createTarget", json!({"url": "about:blank"}), None)?;
                    let attached = conn.call(
                        "Target.attachToTarget",
                        json!({"targetId": target["targetId"], "flatten": true}),
                        None,
                    )?;
                    let session = attached["sessionId"].as_str().ok_or("no session id")?.to_owned();
                    for method in ["Page.enable", "Runtime.enable"] {
                        conn.call(method, json!({}), Some(&session))?;
                    }
                    conn.call(
                        "Emulation.setDeviceMetricsOverride",
                        json!({"width": launch.viewport.0, "height": launch.viewport.1, "deviceScaleFactor": 1, "mobile": false}),
                        Some(&session),
                    )?;
                    Ok::<String, String>(session)
                })();
                match session {
                    Ok(session) => Ok(Browser {
                        kind: Kind::Chromium,
                        child,
                        profile,
                        conn,
                        backend: Backend::Cdp { session },
                        console: Vec::new(),
                    }),
                    Err(e) => {
                        kill(&mut child);
                        Err(e)
                    }
                }
            }
            Kind::Firefox => {
                let data = profile.join("data");
                std::fs::create_dir_all(&data).map_err(|e| e.to_string())?;
                let mut prefs = String::new();
                for (name, value) in &launch.prefs {
                    prefs.push_str(&format!("user_pref({}, {});\n", json!(name), value));
                }
                prefs.push_str("user_pref(\"browser.shell.checkDefaultBrowser\", false);\n");
                std::fs::write(data.join("user.js"), prefs).map_err(|e| e.to_string())?;
                let port = free_port();
                let mut child = command
                    .args([
                        "--headless",
                        "--no-remote",
                        "--width",
                        &launch.viewport.0.to_string(),
                        "--height",
                        &launch.viewport.1.to_string(),
                        "--profile",
                    ])
                    .arg(&data)
                    .arg("--remote-debugging-port")
                    .arg(port.to_string())
                    .args(&launch.args)
                    .stdout(log.try_clone().map_err(|e| e.to_string())?)
                    .stderr(log)
                    .spawn()
                    .map_err(|e| format!("cannot start {}: {e}", binary.display()))?;
                let end = Instant::now() + Duration::from_secs(60);
                let mut conn = loop {
                    match Conn::connect(port, "/session") {
                        Ok(c) => break c,
                        Err(e) => {
                            if child.try_wait().ok().flatten().is_some() || Instant::now() > end {
                                kill(&mut child);
                                return Err(format!(
                                    "{} did not open its BiDi port: {e}\n{}",
                                    binary.display(),
                                    log_tail(&profile)
                                ));
                            }
                            std::thread::sleep(Duration::from_millis(200));
                        }
                    }
                };
                let context = (|| {
                    conn.call("session.new", json!({"capabilities": {}}), None)?;
                    conn.call("session.subscribe", json!({"events": ["log.entryAdded"]}), None)?;
                    let tree = conn.call("browsingContext.getTree", json!({}), None)?;
                    let context = tree["contexts"][0]["context"].as_str().ok_or("no browsing context")?.to_owned();
                    // A tab on about:home has the privileged scope, which setViewport refuses.
                    conn.call(
                        "browsingContext.navigate",
                        json!({"context": context, "url": "about:blank", "wait": "complete"}),
                        None,
                    )?;
                    conn.call(
                        "browsingContext.setViewport",
                        json!({"context": context, "viewport": {"width": launch.viewport.0, "height": launch.viewport.1}, "devicePixelRatio": 1.0}),
                        None,
                    )?;
                    Ok::<String, String>(context)
                })();
                match context {
                    Ok(context) => Ok(Browser {
                        kind: Kind::Firefox,
                        child,
                        profile,
                        conn,
                        backend: Backend::Bidi { context },
                        console: Vec::new(),
                    }),
                    Err(e) => {
                        kill(&mut child);
                        Err(format!("{e}\n{}", log_tail(&profile)))
                    }
                }
            }
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    fn cdp(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let Backend::Cdp { session } = &self.backend else { return Err(format!("{method} needs Chromium")) };
        let session = session.clone();
        self.conn.call(method, params, Some(&session))
    }

    fn bidi(&mut self, method: &str, mut params: Value) -> Result<Value, String> {
        let Backend::Bidi { context } = &self.backend else { return Err(format!("{method} needs Firefox")) };
        params["context"] = json!(context);
        self.conn.call(method, params, None)
    }

    pub fn goto(&mut self, url: &str) -> Result<(), String> {
        match &self.backend {
            Backend::Cdp { session } => {
                let session = session.clone();
                let answer = self.cdp("Page.navigate", json!({"url": url}))?;
                if let Some(error) = answer["errorText"].as_str() {
                    return Err(format!("cannot open {url}: {error}"));
                }
                // The load event; a page that never finishes loading is the caller's to find out.
                self.conn.wait_event(Duration::from_secs(60), |e| {
                    (e["method"] == "Page.loadEventFired" && e["sessionId"] == session.as_str()).then_some(())
                });
                Ok(())
            }
            Backend::Bidi { .. } => {
                self.bidi("browsingContext.navigate", json!({"url": url, "wait": "complete"})).map(|_| ())
            }
        }
    }

    /// The JSON of a JavaScript expression, awaited when it is a promise.
    pub fn eval(&mut self, expression: &str) -> Result<Value, String> {
        let wrapped = format!("(async()=>JSON.stringify(await ({expression})))()");
        let text = match &self.backend {
            Backend::Cdp { .. } => {
                let answer = self.cdp(
                    "Runtime.evaluate",
                    json!({"expression": wrapped, "awaitPromise": true, "returnByValue": true}),
                )?;
                if let Some(details) = answer.get("exceptionDetails") {
                    let text = details["exception"]["description"].as_str().or(details["text"].as_str()).unwrap_or("");
                    return Err(format!("the page threw: {text}"));
                }
                answer["result"]["value"].as_str().map(str::to_owned)
            }
            Backend::Bidi { context } => {
                let target = json!({"context": context});
                let answer = self.conn.call(
                    "script.evaluate",
                    json!({"expression": wrapped, "awaitPromise": true, "resultOwnership": "none", "target": target}),
                    None,
                )?;
                if answer["type"] == "exception" {
                    return Err(format!(
                        "the page threw: {}",
                        answer["exceptionDetails"]["text"].as_str().unwrap_or("")
                    ));
                }
                answer["result"]["value"].as_str().map(str::to_owned)
            }
        };
        match text {
            Some(t) => serde_json::from_str(&t).map_err(|e| format!("{e}: {t}")),
            None => Ok(Value::Null),
        }
    }

    pub fn click(&mut self, x: f64, y: f64) -> Result<(), String> {
        match &self.backend {
            Backend::Cdp { .. } => {
                for (kind, buttons) in [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 0)] {
                    self.cdp(
                        "Input.dispatchMouseEvent",
                        json!({"type": kind, "x": x, "y": y, "button": if kind == "mouseMoved" { "none" } else { "left" }, "buttons": buttons, "clickCount": 1}),
                    )?;
                }
                Ok(())
            }
            Backend::Bidi { .. } => self
                .bidi(
                    "input.performActions",
                    json!({"actions": [{"type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"}, "actions": [
                        {"type": "pointerMove", "x": x.round() as i64, "y": y.round() as i64, "origin": "viewport"},
                        {"type": "pointerDown", "button": 0},
                        {"type": "pointerUp", "button": 0},
                    ]}]}),
                )
                .map(|_| ()),
        }
    }

    fn cdp_key(&mut self, kind: &str, key: &Key, modifiers: u32, with_text: bool, location: u32) -> Result<(), String> {
        let mut params = json!({
            "type": kind, "key": key.key, "code": key.code, "windowsVirtualKeyCode": key.vk,
            "nativeVirtualKeyCode": key.vk, "modifiers": modifiers, "location": location,
        });
        if with_text && let Some(text) = &key.text {
            params["text"] = json!(text);
            params["unmodifiedText"] = json!(text);
        }
        self.cdp("Input.dispatchKeyEvent", params).map(|_| ())
    }

    /// Presses a chord in the keymap's notation ("ctrl-shift-p", "enter"): modifiers down, the key
    /// down and up, modifiers up.
    pub fn press(&mut self, chord: &str) -> Result<(), String> {
        let chord = keys::chord(chord);
        match &self.backend {
            Backend::Cdp { .. } => {
                let mut held = 0;
                for m in &chord.mods {
                    held |= m.bit();
                    let key = Key {
                        key: m.name().into(),
                        code: m.code(),
                        vk: m.vk(),
                        text: None,
                        webdriver: m.webdriver().into(),
                    };
                    self.cdp_key("rawKeyDown", &key, held, false, 1)?;
                }
                // A key that carries text types it unless Control, Alt or Meta is held.
                let types = chord.key.text.is_some()
                    && !chord.mods.iter().any(|m| matches!(m, Modifier::Control | Modifier::Alt | Modifier::Meta));
                self.cdp_key(if types { "keyDown" } else { "rawKeyDown" }, &chord.key, held, types, 0)?;
                self.cdp_key("keyUp", &chord.key, held, false, 0)?;
                for m in chord.mods.iter().rev() {
                    let key = Key {
                        key: m.name().into(),
                        code: m.code(),
                        vk: m.vk(),
                        text: None,
                        webdriver: m.webdriver().into(),
                    };
                    held &= !m.bit();
                    self.cdp_key("keyUp", &key, held, false, 1)?;
                }
                Ok(())
            }
            Backend::Bidi { .. } => {
                let mut actions = Vec::new();
                for m in &chord.mods {
                    actions.push(json!({"type": "keyDown", "value": m.webdriver()}));
                }
                actions.push(json!({"type": "keyDown", "value": chord.key.webdriver}));
                actions.push(json!({"type": "keyUp", "value": chord.key.webdriver}));
                for m in chord.mods.iter().rev() {
                    actions.push(json!({"type": "keyUp", "value": m.webdriver()}));
                }
                self.bidi(
                    "input.performActions",
                    json!({"actions": [{"type": "key", "id": "kbd", "actions": actions}]}),
                )
                .map(|_| ())
            }
        }
    }

    /// Types text key by key; a newline is Enter, a character without a key on a US keyboard is
    /// inserted as text.
    pub fn type_text(&mut self, text: &str) -> Result<(), String> {
        let mut run = String::new();
        for c in text.chars() {
            if c == '\n' {
                self.type_run(&run)?;
                run.clear();
                self.press("enter")?;
            } else {
                run.push(c);
            }
        }
        self.type_run(&run)
    }

    fn type_run(&mut self, run: &str) -> Result<(), String> {
        if run.is_empty() {
            return Ok(());
        }
        match &self.backend {
            Backend::Cdp { .. } => {
                for c in run.chars() {
                    match keys::for_char(c, false) {
                        Some(key) => {
                            self.cdp_key("keyDown", &key, 0, true, 0)?;
                            self.cdp_key("keyUp", &key, 0, false, 0)?;
                        }
                        None => {
                            self.cdp("Input.insertText", json!({"text": c.to_string()}))?;
                        }
                    }
                }
                Ok(())
            }
            Backend::Bidi { .. } => {
                let mut actions = Vec::new();
                for c in run.chars() {
                    actions.push(json!({"type": "keyDown", "value": c.to_string()}));
                    actions.push(json!({"type": "keyUp", "value": c.to_string()}));
                }
                self.bidi(
                    "input.performActions",
                    json!({"actions": [{"type": "key", "id": "kbd", "actions": actions}]}),
                )
                .map(|_| ())
            }
        }
    }

    pub fn screenshot(&mut self) -> Result<Vec<u8>, String> {
        let data = match &self.backend {
            Backend::Cdp { .. } => self.cdp("Page.captureScreenshot", json!({"format": "png"}))?["data"].clone(),
            Backend::Bidi { .. } => {
                self.bidi("browsingContext.captureScreenshot", json!({"origin": "viewport"}))?["data"].clone()
            }
        };
        base64::engine::general_purpose::STANDARD.decode(data.as_str().ok_or("no picture")?).map_err(|e| e.to_string())
    }

    /// The accessibility tree of Chromium, every node (`Accessibility.getFullAXTree`).
    pub fn ax_tree(&mut self) -> Result<Vec<Value>, String> {
        let answer = self.cdp("Accessibility.getFullAXTree", json!({}))?;
        Ok(answer["nodes"].as_array().cloned().unwrap_or_default())
    }

    /// What the page wrote to its console and what it threw, as "type: text" lines.
    pub fn console(&mut self) -> Vec<String> {
        self.conn.drain();
        let mut lines = Vec::new();
        let cdp = matches!(self.backend, Backend::Cdp { .. });
        self.conn.events.retain(|e| {
            let method = e["method"].as_str().unwrap_or("");
            let p = &e["params"];
            if cdp && method == "Runtime.consoleAPICalled" {
                let args: Vec<String> = p["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| match &a["value"] {
                        Value::String(s) => s.clone(),
                        Value::Null => a["description"].as_str().unwrap_or("").to_owned(),
                        other => other.to_string(),
                    })
                    .collect();
                lines.push(format!("{}: {}", p["type"].as_str().unwrap_or("log"), args.join(" ")));
                false
            } else if cdp && method == "Runtime.exceptionThrown" {
                let d = &p["exceptionDetails"];
                let text = d["exception"]["description"].as_str().or(d["text"].as_str()).unwrap_or("");
                lines.push(format!("pageerror: {text}"));
                false
            } else if !cdp && method == "log.entryAdded" {
                let text = p["text"].as_str().unwrap_or("");
                if p["type"] == "javascript" {
                    lines.push(format!("pageerror: {text}"));
                } else {
                    lines.push(format!("{}: {text}", p["method"].as_str().or(p["level"].as_str()).unwrap_or("log")));
                }
                false
            } else {
                true
            }
        });
        self.console.extend(lines);
        self.console.clone()
    }

    pub fn close(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for _ in 0..10 {
            if std::fs::remove_dir_all(&self.profile).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.shutdown();
    }
}
