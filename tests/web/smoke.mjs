// A manual run of the browser criterion (alpha criterion 5) in one browser: pair, open a file, type,
// see a diagnostic from the node's rust-analyzer, save, and compare the file on the node.
//
//   node tests/web/smoke.mjs --browser firefox --url http://127.0.0.1:8099/ \
//        --code-file ~/browser-taco/run/group/pair.code --project ~/browser-taco/run/project --out shots/
//
// With `--project-ssh HOST` the project folder (--project) is on that machine, read over ssh: the node runs on a
// remote machine and the browser reaches it through a relay (scripts/internet-check.sh).
//
// Prints one line per step and writes screenshots to --out. Exit code 1 when a step fails.
import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { Session } from "./browser.mjs";

const args = Object.fromEntries(
  process.argv.slice(2).reduce((acc, a, i, all) => (a.startsWith("--") ? [...acc, [a.slice(2), all[i + 1]]] : acc), []),
);
const kind = args.browser ?? "firefox";
const out = args.out ?? ".";
fs.mkdirSync(out, { recursive: true });
const say = (m) => console.log(`[${kind}] ${m}`);

function find(tree, role, label, how = "equals") {
  const norm = (s) => s.toLowerCase().replace(/[\s_-]/g, "");
  return tree.nodes.find(
    (n) => norm(n.role) === norm(role) && (how === "equals" ? n.label === label : (n.label ?? "").includes(label)),
  );
}

async function until(what, f, ms = 30000) {
  const end = Date.now() + ms;
  for (;;) {
    const v = await f();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 200));
  }
}

async function clickNode(s, node) {
  const [x0, y0, x1, y1] = node.bounds;
  const { scale } = await s.tree();
  await s.click((x0 + x1) / 2 / scale, (y0 + y1) / 2 / scale);
}

const code = fs.readFileSync(args["code-file"], "utf8").trim();
const session = await Session.open({ browser: kind, url: args.url, code, viewport: [1280, 800] });
let failed = false;
try {
  const facts = await session.facts();
  say(`ready: backend=${facts.backend} project=${facts.project} fonts=${facts.fonts} lsp=${facts.lsp ?? "none"}`);
  fs.writeFileSync(path.join(out, `${kind}-1-open.png`), await session.screenshot());

  let tree = await session.tree();
  say(`tree has ${tree.nodes.length} nodes; roles: ${[...new Set(tree.nodes.map((n) => n.role))].join(", ")}`);
  const src = await until("the folder src in the tree", async () => find(await session.tree(), "tree item", "src"));
  await clickNode(session, src);
  const main = await until("main.rs in the tree", async () => find(await session.tree(), "tree item", "main.rs"));
  await clickNode(session, main);
  await until("the tab main.rs", async () => find(await session.tree(), "tab", "main.rs"));
  say("main.rs is open in a tab");
  fs.writeFileSync(path.join(out, `${kind}-2-file.png`), await session.screenshot());

  // The editor has the focus after opening a file; replace the first line.
  await session.key("ctrl-a");
  const marker = `// typed in ${kind}`;
  await session.text(`${marker}\nfn main() {\n    let x: u32 = "no";\n    println!("{x}");\n}\n`);
  say("typed into the editor");
  await until("the unsaved mark in the status", async () => {
    const status = (await session.tree()).nodes.find((n) => n.role === "Status");
    return status && (status.label ?? status.value ?? "").length > 0;
  });
  await session.key("ctrl-s");
  const file = path.posix.join(args.project, "src", "main.rs");
  const onNode = () =>
    args["project-ssh"]
      ? execFileSync("ssh", [args["project-ssh"], "cat", file]).toString()
      : fs.readFileSync(file, "utf8");
  await until("the saved file on the node", async () => onNode().includes(marker));
  say("saved: the file on the node has the typed text");
  const problem = await until(
    "a diagnostic from rust-analyzer",
    async () => {
      const f = await session.facts();
      return Number(f.problems ?? 0) > 0 ? f : null;
    },
    120000,
  );
  say(`rust-analyzer reported ${problem.problems} problem(s), lsp=${problem.lsp}`);
  const rail = find(await session.tree(), "button", "Problems");
  await clickNode(session, rail);
  const row = await until("the problems list", async () => {
    const t = await session.tree();
    const list = t.nodes.filter((n) => /listbox|list/i.test(n.role) && /problem/i.test(n.label ?? ""));
    if (list.length === 0) return null;
    const rows = t.nodes.filter((n) => /option|listitem/i.test(n.role) && /main.rs/.test(n.label ?? ""));
    return rows.length > 0 ? rows : null;
  });
  say(`the problems panel lists: ${row.map((n) => n.label).join(" | ")}`);
  fs.writeFileSync(path.join(out, `${kind}-4-problems.png`), await session.screenshot());
  fs.writeFileSync(path.join(out, `${kind}-4-tree.json`), JSON.stringify(await session.tree(), null, 1));
} catch (e) {
  failed = true;
  say(`FAILED: ${e.message}`);
  try {
    fs.writeFileSync(path.join(out, `${kind}-failed.png`), await session.screenshot());
    fs.writeFileSync(path.join(out, `${kind}-console.txt`), session.console.join("\n"));
    fs.writeFileSync(path.join(out, `${kind}-tree.json`), JSON.stringify(await session.tree(), null, 1));
  } catch {}
}
await session.close();
process.exit(failed ? 1 : 0);
