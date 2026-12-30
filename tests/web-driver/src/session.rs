//! The page of the web build in a [`Browser`]: pairing, the facts the page publishes, the
//! accessibility mirror as the node rows of `taco-automation`'s protocol.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::browser::{Browser, Kind, Launch};

/// The mirror as NodeInfo rows (taco-automation's protocol), in reading order.
const READ_TREE: &str = r#"(() => {
  const root = document.querySelector('[data-taco="a11y"]');
  if (!root) return { nodes: [], focus: "", scale: window.devicePixelRatio };
  const focusId = root.getAttribute("aria-activedescendant") || "";
  const nodes = [];
  const walk = (el, depth) => {
    for (const child of el.children) {
      if (!child.hasAttribute("data-nid")) continue;
      const id = child.getAttribute("data-nid");
      const role = child.getAttribute("data-role") || child.getAttribute("role") || "GenericContainer";
      const hasKids = [...child.children].some((c) => c.hasAttribute("data-nid"));
      const label = child.getAttribute("aria-label") ?? (hasKids ? null : child.textContent || null);
      const bool = (name) => (child.hasAttribute(name) ? child.getAttribute(name) === "true" : undefined);
      const toggled = child.getAttribute("aria-pressed") ?? child.getAttribute("aria-checked") ?? undefined;
      const b = child.getAttribute("data-bounds");
      const row = {
        id,
        depth,
        role,
        label,
        value: child.getAttribute("data-value") ?? undefined,
        focused: focusId === child.id,
        selected: bool("aria-selected"),
        expanded: bool("aria-expanded"),
        toggled,
        disabled: child.getAttribute("aria-disabled") === "true",
        bounds: b ? b.split(",").map(Number) : undefined,
      };
      for (const k of Object.keys(row)) if (row[k] === undefined || row[k] === null) delete row[k];
      nodes.push(row);
      walk(child, depth + 1);
    }
  };
  walk(root, 0);
  const focus = focusId.replace("taco-a-", "");
  return { nodes, focus, scale: window.devicePixelRatio };
})()"#;

/// What the page says about itself: the `data-taco-*` attributes of the document, the canvas, the
/// pairing message and the error box.
const READ_FACTS: &str = r#"(() => {
  const out = {};
  for (const a of document.documentElement.attributes) {
    if (a.name.startsWith("data-taco-")) out[a.name.slice("data-taco-".length)] = a.value;
  }
  const canvas = document.getElementById("taco");
  if (canvas) {
    out.backend = canvas.getAttribute("data-backend") ?? "";
    out.frames = canvas.getAttribute("data-frames") ?? "0";
  }
  const message = document.getElementById("taco-pair-message");
  if (message) out["pair-message"] = message.textContent;
  const error = document.getElementById("taco-error");
  if (error && error.textContent) out["page-error"] = error.textContent;
  return out;
})()"#;

pub struct SessionOptions {
    pub kind: Kind,
    pub url: String,
    /// The pairing code; the session is paired when it is given.
    pub code: Option<String>,
    pub viewport: (u32, u32),
}

pub struct Session {
    browser: Browser,
}

impl Session {
    /// Starts the browser with the settings the web build needs, opens the page and pairs it.
    pub fn open(options: SessionOptions) -> Result<Session, String> {
        let mut launch = Launch::for_taco(options.kind);
        launch.viewport = options.viewport;
        let mut session = Session { browser: Browser::launch(&launch)? };
        session.browser.goto(&options.url)?;
        if let Some(code) = &options.code {
            session.pair(code)?;
        }
        Ok(session)
    }

    pub fn browser(&mut self) -> &mut Browser {
        &mut self.browser
    }

    pub fn facts(&mut self) -> Result<Value, String> {
        self.browser.eval(READ_FACTS)
    }

    pub fn tree(&mut self) -> Result<Value, String> {
        self.browser.eval(READ_TREE)
    }

    /// Polls the facts until `ready` holds; fails when the page reports a failure or `ms` pass.
    pub fn wait_for(&mut self, ready: impl Fn(&Value) -> bool, what: &str, ms: u64) -> Result<Value, String> {
        let end = Instant::now() + Duration::from_millis(ms);
        loop {
            let facts = self.facts()?;
            if ready(&facts) {
                return Ok(facts);
            }
            let failed = facts["page-error"].as_str().filter(|e| !e.is_empty());
            if failed.is_some() || facts["phase"] == "failed" {
                let why = failed.or(facts["note"].as_str()).unwrap_or("");
                return Err(format!("{what}: the page failed: {why}\n{}", self.console_tail()));
            }
            if Instant::now() > end {
                return Err(format!("{what}: timed out after {ms} ms, facts {facts}\n{}", self.console_tail()));
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    fn console_tail(&mut self) -> String {
        let lines = self.browser.console();
        lines[lines.len().saturating_sub(12)..].join("\n")
    }

    /// Waits for the pairing form, pairs with `code`, waits until the session is open.
    pub fn pair(&mut self, code: &str) -> Result<Value, String> {
        self.wait_for(|f| f["phase"] == "pairing" || f["phase"] == "ready", "the pairing form", 60_000)?;
        if self.facts()?["phase"] == "pairing" {
            let fill = format!(
                "(() => {{ const e = document.querySelector('#taco-pair-code'); e.focus(); e.value = {}; \
                 e.dispatchEvent(new Event('input', {{ bubbles: true }})); \
                 e.dispatchEvent(new Event('change', {{ bubbles: true }})); }})()",
                json!(code)
            );
            self.browser.eval(&fill)?;
            self.click_selector("#taco-pair-submit")?;
        }
        self.wait_for(|f| f["phase"] == "ready", "the session to open", 90_000)
    }

    /// A mouse click in the middle of the first element that matches `selector`.
    pub fn click_selector(&mut self, selector: &str) -> Result<(), String> {
        let at = self.browser.eval(&format!(
            "(() => {{ const r = document.querySelector({}).getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; }})()",
            json!(selector)
        ))?;
        self.browser.click(at[0].as_f64().unwrap_or(0.0), at[1].as_f64().unwrap_or(0.0))
    }

    /// A click at a point in CSS pixels.
    pub fn click(&mut self, x: f64, y: f64) -> Result<(), String> {
        self.browser.click(x, y)
    }

    /// A click in the middle of a tree row's box (physical pixels in the mirror, CSS pixels for the page).
    pub fn click_node(&mut self, node: &Value) -> Result<(), String> {
        let b: Vec<f64> = node["bounds"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect();
        if b.len() != 4 {
            return Err("the node has no bounds".into());
        }
        let scale = self.tree()?["scale"].as_f64().filter(|s| *s > 0.0).unwrap_or(1.0);
        self.click((b[0] + b[2]) / 2.0 / scale, (b[1] + b[3]) / 2.0 / scale)
    }

    pub fn key(&mut self, keys: &str) -> Result<(), String> {
        self.browser.press(keys)
    }

    pub fn text(&mut self, text: &str) -> Result<(), String> {
        self.browser.type_text(text)
    }

    pub fn screenshot(&mut self) -> Result<Vec<u8>, String> {
        self.browser.screenshot()
    }

    pub fn console(&mut self) -> Vec<String> {
        self.browser.console()
    }

    pub fn close(self) {
        self.browser.close();
    }
}

/// The first row of the tree with this role (spaces, dashes and case ignored) and label, which
/// has to equal `label`, or only contain it when `contains` is set.
pub fn find_node(tree: &Value, role: &str, label: &str, contains: bool) -> Option<Value> {
    let norm = |s: &str| s.to_lowercase().replace([' ', '_', '-'], "");
    tree["nodes"]
        .as_array()?
        .iter()
        .find(|n| {
            let node_label = n["label"].as_str().unwrap_or("");
            norm(n["role"].as_str().unwrap_or("")) == norm(role)
                && if contains { node_label.contains(label) } else { n["label"].as_str() == Some(label) }
        })
        .cloned()
}
