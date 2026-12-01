// Which browsers on this machine give a page WebGL2 or WebGPU in headless mode, and with which
// settings. Run it when the web build cannot draw: `node tests/web/webgl-probe.mjs firefox`.
import { chromium, firefox } from "playwright";

const kind = process.argv[2] ?? "firefox";
const variants = {
  firefox: [
    { name: "default", options: {} },
    { name: "force-enabled", options: { firefoxUserPrefs: { "webgl.force-enabled": true } } },
    {
      name: "software webrender",
      options: {
        firefoxUserPrefs: {
          "webgl.force-enabled": true,
          "gfx.webrender.software": true,
          "gfx.webrender.software.opengl": true,
          "webgl.disable-angle": false,
        },
      },
    },
    {
      name: "env MOZ_WEBRENDER=0 with force",
      options: { env: { ...process.env, MOZ_WEBRENDER: "0", LIBGL_ALWAYS_SOFTWARE: "1" }, firefoxUserPrefs: { "webgl.force-enabled": true } },
    },
    {
      name: "software GL (llvmpipe)",
      options: { env: { ...process.env, LIBGL_ALWAYS_SOFTWARE: "1" }, firefoxUserPrefs: { "webgl.force-enabled": true, "webgl.out-of-process": false } },
    },
  ],
  chromium: [
    { name: "default", options: {} },
    { name: "swiftshader", options: { args: ["--enable-unsafe-swiftshader", "--use-angle=swiftshader", "--ignore-gpu-blocklist"] } },
    { name: "gl", options: { args: ["--use-gl=angle", "--use-angle=gl", "--ignore-gpu-blocklist", "--enable-unsafe-swiftshader"] } },
  ],
};
const type = kind === "firefox" ? firefox : chromium;
for (const v of variants[kind]) {
  let line;
  try {
    const browser = await type.launch({ headless: true, ...v.options });
    const page = await browser.newPage();
    await page.goto("about:blank");
    line = await page.evaluate(() => {
      const c = document.createElement("canvas");
      const gl2 = c.getContext("webgl2");
      const c1 = document.createElement("canvas");
      const gl1 = c1.getContext("webgl");
      return `webgl2=${!!gl2} webgl=${!!gl1} navigator.gpu=${"gpu" in navigator} renderer=${gl2 ? gl2.getParameter(gl2.RENDERER) : "-"}`;
    });
    await browser.close();
  } catch (e) {
    line = `error: ${String(e.message).split("\n")[0]}`;
  }
  console.log(`${kind} / ${v.name}: ${line}`);
}
