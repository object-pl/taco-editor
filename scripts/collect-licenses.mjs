// Collects the licence files of every package under <dir>/node_modules into <dir>/licenses/<name>@<version>/
// and writes <dir>/licenses/INDEX.txt (name, version, licence field of its package.json).
//   node scripts/collect-licenses.mjs <dir>
import fs from "node:fs";
import path from "node:path";

const dir = process.argv[2];
if (!dir) throw new Error("usage: collect-licenses.mjs <dir>");
const out = path.join(dir, "licenses");
fs.mkdirSync(out, { recursive: true });
const rows = [];

function licenceOf(pkg) {
  const l = pkg.license ?? pkg.licenses;
  if (typeof l === "string") return l;
  if (l && typeof l === "object" && !Array.isArray(l)) return l.type ?? l.name ?? "unknown";
  if (Array.isArray(l)) return l.map((x) => x.type ?? x.name ?? "unknown").join(" OR ");
  return "unknown";
}

function visit(folder) {
  const manifest = path.join(folder, "package.json");
  if (fs.existsSync(manifest)) {
    const pkg = JSON.parse(fs.readFileSync(manifest, "utf8"));
    if (pkg.name) {
      const id = `${pkg.name.replace("/", "__")}@${pkg.version}`;
      const files = fs.readdirSync(folder).filter((f) => /^(licen[cs]e|notice|copying|patents)(\.|$|-)/i.test(f));
      // "SEE LICENSE IN README.md": the named file holds the terms.
      const named = String(licenceOf(pkg)).match(/SEE LICENSE IN ([^\s]+)/i)?.[1];
      if (named && fs.existsSync(path.join(folder, named)) && !files.includes(named)) files.push(named);
      for (const f of files) {
        if (!fs.statSync(path.join(folder, f)).isFile()) continue;
        fs.mkdirSync(path.join(out, id), { recursive: true });
        fs.copyFileSync(path.join(folder, f), path.join(out, id, f));
      }
      rows.push(`${pkg.name} ${pkg.version} ${licenceOf(pkg)}${files.length ? "" : " (no licence file in the package)"}`);
    }
  }
  const nm = path.join(folder, "node_modules");
  if (!fs.existsSync(nm)) return;
  for (const entry of fs.readdirSync(nm)) {
    if (entry.startsWith(".")) continue;
    const p = path.join(nm, entry);
    if (entry.startsWith("@")) {
      for (const scoped of fs.readdirSync(p)) visit(path.join(p, scoped));
    } else {
      visit(p);
    }
  }
}

for (const entry of fs.readdirSync(path.join(dir, "node_modules"))) {
  if (entry.startsWith(".")) continue;
  const p = path.join(dir, "node_modules", entry);
  if (entry.startsWith("@")) for (const scoped of fs.readdirSync(p)) visit(path.join(p, scoped));
  else visit(p);
}
rows.sort();
fs.writeFileSync(path.join(out, "INDEX.txt"), rows.join("\n") + "\n");
console.log(`${rows.length} packages, licences in ${out}`);
