// The graphics section of about:support in the headless Firefox of Playwright, for finding out why
// WebGL is off: `node tests/web/firefox-gfx.mjs`.
import { firefox } from "playwright";

const browser = await firefox.launch({
  headless: true,
  firefoxUserPrefs: { "webgl.force-enabled": true, "gfx.webrender.software": true },
});
const page = await browser.newPage();
await page.goto("about:support");
await page.waitForTimeout(1500);
const text = await page.evaluate(() => {
  const rows = [...document.querySelectorAll("tr")].map((r) => r.innerText.replace(/\s+/g, " ").trim());
  return rows.filter((r) => /webgl|renderer|driver|gpu|compositing|failure|blocklist|decision|software|gl /i.test(r)).join("\n");
});
console.log(text.slice(0, 4000));
await browser.close();
