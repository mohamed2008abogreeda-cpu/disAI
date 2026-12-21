import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

test("dashboard HTML defaults to Arabic RTL", () => {
  const html = readFileSync(resolve(process.cwd(), "index.html"), "utf8");
  assert.match(html, /lang="ar"/);
  assert.match(html, /dir="rtl"/);
});
