// Serves one browser session on stdin and stdout, one JSON object per line each way, so the Rust
// acceptance harness (tests/acceptance/src/browser.rs) can drive a page the way it drives the other
// platforms: {"id":1,"op":"open","browser":"firefox","url":"http://127.0.0.1:8080/","code":"taco-pair:1:..."}
// answers {"id":1,"ok":true,"result":{...}}. Ops: open, facts, tree, click, key, text, screenshot
// (base64 PNG), console, wait, close.
import readline from "node:readline";
import { Session } from "./browser.mjs";

let session = null;
const rl = readline.createInterface({ input: process.stdin });

async function handle(req) {
  switch (req.op) {
    case "open":
      session = await Session.open(req);
      return await session.facts();
    case "facts":
      return await session.facts();
    case "tree":
      return await session.tree();
    case "click":
      await session.click(req.x, req.y);
      return {};
    case "key":
      await session.key(req.keys);
      return {};
    case "text":
      await session.text(req.text);
      return {};
    case "screenshot":
      return { png: (await session.screenshot()).toString("base64") };
    case "console":
      return { lines: session.console };
    case "wait":
      await session.page.waitForTimeout(req.ms);
      return {};
    case "close":
      if (session) await session.close();
      session = null;
      return {};
    default:
      throw new Error(`unknown op ${req.op}`);
  }
}

// One request at a time: a step waits for its answer.
let chain = Promise.resolve();
rl.on("line", (line) => {
  chain = chain.then(async () => {
    let req;
    try {
      req = JSON.parse(line);
      const result = await handle(req);
      process.stdout.write(JSON.stringify({ id: req.id, ok: true, result }) + "\n");
    } catch (e) {
      process.stdout.write(JSON.stringify({ id: req?.id ?? 0, ok: false, error: String(e?.message ?? e) }) + "\n");
    }
  });
});
rl.on("close", async () => {
  await chain;
  if (session) await session.close();
  process.exit(0);
});
