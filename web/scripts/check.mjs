import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";

const mode = process.argv[2] ?? "lint";

function walk(dir) {
  const out = [];
  for (const name of readdirSync(dir)) {
    const full = join(dir, name);
    if (statSync(full).isDirectory()) {
      out.push(...walk(full));
    } else {
      out.push(full);
    }
  }
  return out;
}

if (mode === "lint") {
  const indexHtml = readFileSync("index.html", "utf8");
  if (!indexHtml.includes('lang="ar"') || !indexHtml.includes('dir="rtl"')) {
    console.error("index.html must default to Arabic RTL (lang=\"ar\" dir=\"rtl\")");
    process.exit(1);
  }
  if (!existsSync("src/styles.css")) {
    console.error("src/styles.css missing");
    process.exit(1);
  }
  const files = walk("src").filter((f) => f.endsWith(".ts") || f.endsWith(".tsx"));
  for (const file of files) {
    const src = readFileSync(file, "utf8");
    if (/\bconsole\.log\(/.test(src)) {
      console.error(`${file}: avoid leftover console.log calls`);
      process.exit(1);
    }
    if (/\b(TODO|FIXME)\b/.test(src) && !/#\d+/.test(src)) {
      console.error(`${file}: untracked TODO/FIXME without issue number`);
      process.exit(1);
    }
    if (/body:\s*JSON\.stringify\(/.test(src)) {
      console.error(`${file}: do not pass JSON.stringify(...) as apiRequest body (apiRequest serializes once)`);
      process.exit(1);
    }
    if (/catch\s*(?:\([^)]*\))?\s*\{\s*\}/.test(src)) {
      console.error(`${file}: avoid empty catch blocks; handle or surface the error`);
      process.exit(1);
    }
  }
  console.log(`frontend lint passed (${files.length} source files checked)`);
} else {
  console.error(`unknown check mode: ${mode}`);
  process.exit(1);
}
