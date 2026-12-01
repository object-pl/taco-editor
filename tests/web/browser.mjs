// The browser side of the web tests: launch a headless Firefox or Chrome, pair the page, read the
// accessibility mirror as the tree of the other platforms, click, type, take screenshots.
// Playwright is a test tool here (Apache-2.0); nothing of it ships.
import { chromium, firefox } from "playwright";

const KEYS = {
  enter: "Enter", escape: "Escape", esc: "Escape", tab: "Tab", backspace: "Backspace", delete: "Delete",
  space: "Space", " ": "Space", arrowup: "ArrowUp", arrowdown: "ArrowDown", arrowleft: "ArrowLeft",
  arrowright: "ArrowRight", up: "ArrowUp", down: "ArrowDown", left: "ArrowLeft", right: "ArrowRight",
  home: "Home", end: "End", pageup: "PageUp", pagedown: "PageDown", insert: "Insert",
};
const MODS = { ctrl: "Control", mod: "Control", shift: "Shift", alt: "Alt", meta: "Meta" };

/** "ctrl-shift-p" in the keymap's notation as Playwright's "Control+Shift+P". */
export function chord(keys) {
  if (keys === "-") return "Minus";
  const parts = keys.split("-").filter((p) => p.length > 0);
  const key = parts.pop();
  const mods = parts.map((m) => MODS[m.toLowerCase()] ?? m);
  const name = KEYS[key.toLowerCase()] ?? (key.length === 1 && mods.includes("Shift") ? key.toUpperCase() : key);
  return [...mods, name].join("+");
}

export async function launch(kind) {
  if (kind === "firefox") {
    // Headless Firefox on a machine without a GPU blocklist-checks WebGL away; the software rasterizer is
    // what a CI runner has, so ask for it.
    return firefox.launch({
      headless: true,
      firefoxUserPrefs: {
        "webgl.force-enabled": true,
        "webgl.disabled": false,
        "webgl.enable-webgl2": true,
        "gfx.webrender.software": true,
        "layers.acceleration.disabled": true,
      },
    });
  }
  if (kind === "chromium" || kind === "chrome") {
    return chromium.launch({
      headless: true,
      args: ["--enable-unsafe-swiftshader", "--use-angle=swiftshader", "--ignore-gpu-blocklist"],
    });
  }
  throw new Error(`unknown browser ${kind}`);
}

/** The mirror as NodeInfo rows (taco-automation's protocol), in reading order. */
const readTree = () => {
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
};

const readFacts = () => {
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
};

export class Session {
  constructor(browser, page) {
    this.browser = browser;
    this.page = page;
    this.console = [];
    page.on("console", (m) => this.console.push(`${m.type()}: ${m.text()}`));
    page.on("pageerror", (e) => this.console.push(`pageerror: ${e.message}`));
  }

  static async open({ browser: kind, url, code, viewport = [1280, 800], touch = false }) {
    const browser = await launch(kind);
    const context = await browser.newContext({
      viewport: { width: viewport[0], height: viewport[1] },
      deviceScaleFactor: 1,
      hasTouch: touch,
    });
    const page = await context.newPage();
    const session = new Session(browser, page);
    await page.goto(url);
    if (code) await session.pair(code);
    return session;
  }

  facts() {
    return this.page.evaluate(readFacts);
  }

  async waitFor(predicate, what, ms = 60000) {
    const end = Date.now() + ms;
    for (;;) {
      const facts = await this.facts();
      if (predicate(facts)) return facts;
      if (facts["page-error"] || facts.phase === "failed") {
        throw new Error(`${what}: the page failed: ${facts["page-error"] || facts.note}\n${this.console.slice(-12).join("\n")}`);
      }
      if (Date.now() > end) {
        throw new Error(`${what}: timed out after ${ms} ms, facts ${JSON.stringify(facts)}\n${this.console.slice(-12).join("\n")}`);
      }
      await this.page.waitForTimeout(150);
    }
  }

  /** Waits for the pairing form, pairs with `code`, waits until the session is open. */
  async pair(code) {
    await this.waitFor((f) => f.phase === "pairing" || f.phase === "ready", "the pairing form");
    if ((await this.facts()).phase === "pairing") {
      await this.page.fill("#taco-pair-code", code);
      await this.page.click("#taco-pair-submit");
    }
    return this.waitFor((f) => f.phase === "ready", "the session to open", 90000);
  }

  tree() {
    return this.page.evaluate(readTree);
  }

  async click(x, y) {
    await this.page.mouse.click(x, y);
  }

  async key(keys) {
    await this.page.keyboard.press(chord(keys));
  }

  async text(text) {
    for (const part of text.split(/(\n)/)) {
      if (part === "\n") await this.page.keyboard.press("Enter");
      else if (part) await this.page.keyboard.type(part);
    }
  }

  async screenshot() {
    return this.page.screenshot({ type: "png" });
  }

  async close() {
    await this.browser.close();
  }
}
