import { copyFileSync, existsSync, mkdirSync, readFileSync } from "node:fs";
import { resolve } from "node:path";

const mode = process.argv[2] ?? "build";
const root = process.cwd();
const indexHtmlPath = resolve(root, "index.html");
const mainTsPath = resolve(root, "src/main.ts");

if (!existsSync(indexHtmlPath) || !existsSync(mainTsPath)) {
  throw new Error("missing placeholder frontend source files");
}

const html = readFileSync(indexHtmlPath, "utf8");
if (!html.includes('lang="ar"') || !html.includes('dir="rtl"')) {
  throw new Error("index.html must declare Arabic RTL attributes");
}

if (mode === "build") {
  const distDir = resolve(root, "dist");
  mkdirSync(distDir, { recursive: true });
  copyFileSync(indexHtmlPath, resolve(distDir, "index.html"));
}

console.log(`frontend placeholder ${mode}: ok`);
