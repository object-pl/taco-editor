// Reads the ARIA mirror pages that `cargo test -p taco-app --test screen_reader` writes
// (TACO_ARIA_HTML_DIR) with the accessibility tree of a real browser, for alpha criterion 6 on the
// web: what a browser screen reader is given for "open a file, move through it, accept a
// completion". Prints the ARIA snapshot of each page, writes it and the full Chromium
// accessibility tree (names, roles, descriptions, live regions) next to the page, and exits with 1
// when an expectation fails. The pages are the mirror `taco-platform-web` builds in the DOM, as
// text (`aria::html_of`); the WebAssembly module itself is not run here. Chromium's full accessibility tree has the
// lines as text nodes; Firefox's snapshot treats the children of a textbox as presentational and shows none.
//
//   node tests/web/aria-snapshot.mjs <dir with the .html files> [--browser chromium|firefox]
import fs from "node:fs";
import path from "node:path";
import { chromium, firefox } from "playwright";

const dir = process.argv[2];
if (!dir) {
  console.error("usage: node aria-snapshot.mjs <dir> [--browser chromium|firefox]");
  process.exit(2);
}
const browserName = process.argv.includes("--browser") ? process.argv[process.argv.indexOf("--browser") + 1] : "chromium";
const failures = [];
const expect = (what, ok) => {
  console.log(`${ok ? "ok  " : "FAIL"} ${what}`);
  if (!ok) failures.push(what);
};

const browser = await (browserName === "firefox" ? firefox : chromium).launch();
const context = await browser.newContext();

for (const file of fs.readdirSync(dir).filter((f) => f.endsWith(".html")).sort()) {
  const name = file.replace(/\.html$/, "");
  const page = await context.newPage();
  await page.goto("file://" + path.resolve(dir, file));
  const snapshot = await page.locator("body").ariaSnapshot();
  fs.writeFileSync(path.join(dir, `${name}.aria.yaml`), snapshot + "\n");
  console.log(`\n== ${name} (${browserName}) ==\n${snapshot}\n`);
  if (browserName === "chromium") {
    const cdp = await context.newCDPSession(page);
    const { nodes } = await cdp.send("Accessibility.getFullAXTree");
    const rows = nodes
      .filter((n) => !n.ignored)
      .map((n) => {
        const props = Object.fromEntries((n.properties ?? []).map((p) => [p.name, p.value?.value]));
        return {
          role: n.role?.value,
          name: n.name?.value,
          description: n.description?.value,
          value: n.value?.value,
          live: props.live,
          selected: props.selected,
          expanded: props.expanded,
          multiline: props.multiline,
          activedescendant: props.activedescendant,
        };
      });
    fs.writeFileSync(path.join(dir, `${name}.ax.json`), JSON.stringify(rows, null, 1) + "\n");
    if (name === "file-open") {
      const box = rows.find((r) => r.role === "textbox" && r.name === "src/main.rs");
      expect("file-open: a textbox named src/main.rs is in the accessibility tree", !!box);
      expect("file-open: it is multi-line", box?.multiline === true);
      expect("file-open: it describes the caret position", (box?.description ?? "").startsWith("Line 2 of 4, column 1."));
      expect("file-open: the lines are text in the tree", rows.some((r) => (r.name ?? "").includes('println!("hello");')));
      expect("file-open: the tab and the tree are named", rows.some((r) => r.role === "tab" && r.name === "main.rs") && rows.some((r) => r.role === "tree"));
    }
    if (name === "completion") {
      expect("completion: a listbox named Completions", rows.some((r) => r.role === "listbox" && r.name === "Completions"));
      const options = rows.filter((r) => r.role === "option");
      expect("completion: several named options", options.length >= 2 && options.every((o) => !!o.name));
      expect("completion: one option is selected", options.some((o) => o.selected === true));
    }
  } else {
    if (name === "file-open") {
      expect("file-open: a textbox named src/main.rs", /textbox "src\/main.rs"/.test(snapshot));
    }
    if (name === "completion") {
      expect("completion: a listbox and options", /listbox "Completions"/.test(snapshot) && /option "println!, macro"/.test(snapshot));
    }
  }
  if (name === "file-open") {
    expect("file-open (snapshot): a textbox named src/main.rs", /textbox "src\/main.rs"/.test(snapshot));
  }
  if (name === "completion") {
    expect("completion (snapshot): a selected option println!", /option "println!, macro" \[selected\]/.test(snapshot));
  }
  await page.close();
}
await browser.close();
if (failures.length) {
  console.error(`\n${failures.length} expectation(s) failed`);
  process.exit(1);
}
console.log("\nall expectations hold");
