import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { apiRequest, setCsrfToken } from "../src/lib/api.ts";
import { dirForLocale, MESSAGES, t } from "../src/lib/i18n.ts";
import { canAccessPage, hasPermission, scopeMatches } from "../src/lib/permissions.ts";

test("index.html defaults to Arabic RTL and dark theme", () => {
  const html = readFileSync(new URL("../index.html", import.meta.url), "utf8");
  assert.match(html, /lang="ar"/);
  assert.match(html, /dir="rtl"/);
  assert.match(html, /data-theme="dark"/);
});

test("locale direction toggles cleanly between RTL and LTR and keys match", () => {
  assert.equal(dirForLocale("ar"), "rtl");
  assert.equal(dirForLocale("en"), "ltr");
  assert.equal(t("ar", "langToggle"), "English");
  assert.equal(t("en", "langToggle"), "العربية");

  const arKeys = Object.keys(MESSAGES.ar).sort();
  const enKeys = Object.keys(MESSAGES.en).sort();
  assert.deepEqual(arKeys, enKeys);
});

test("permission matrix hides/disables pages when user lacks grants", () => {
  const guest = {
    account: {
      id: "u1",
      username: "guest",
      discord_link: null,
      totp_enabled: false,
      is_owner: false,
      status: "active",
      created_at_unix: 0,
    },
    session: {
      id: "s1",
      device_label: "web",
      totp_verified: false,
      created_at_unix: 0,
      last_seen_at_unix: 0,
      expires_at_unix: 0,
      revoked_at_unix: null,
    },
    totp_enrollment_required: false,
    grants: [],
  };

  assert.equal(canAccessPage(guest, "overview"), true);
  assert.equal(canAccessPage(guest, "security"), true);
  assert.equal(canAccessPage(guest, "bots"), false);
  assert.equal(canAccessPage(guest, "personas"), false);
  assert.equal(canAccessPage(guest, "memory"), false);
  assert.equal(canAccessPage(guest, "logs"), false);

  const botHelper = {
    ...guest,
    grants: [
      {
        id: "g1",
        account_id: "u1",
        permission: "bot.view",
        scope: { type: "bot", id: "bot-1" },
        granted_by: "owner",
        created_at_unix: 0,
      },
    ],
  };

  assert.equal(canAccessPage(botHelper, "bots"), true);
  assert.equal(canAccessPage(botHelper, "personas"), false);
  assert.equal(hasPermission(botHelper, "bot.view", { type: "bot", id: "bot-1" }), true);
  assert.equal(hasPermission(botHelper, "bot.view", { type: "bot", id: "bot-2" }), false);
  assert.equal(hasPermission(botHelper, "bot.control", { type: "bot", id: "bot-1" }), false);

  const owner = {
    ...guest,
    account: { ...guest.account, is_owner: true },
  };
  assert.equal(canAccessPage(owner, "bots"), true);
  assert.equal(canAccessPage(owner, "personas"), true);
  assert.equal(canAccessPage(owner, "memory"), true);
  assert.equal(canAccessPage(owner, "logs"), true);
  assert.equal(scopeMatches({ type: "global" }, { type: "server", id: "g1" }), true);
});

test("apiRequest serializes object body exactly once and sends CSRF token on mutations", async () => {
  const originalFetch = globalThis.fetch;
  let captured = null;
  globalThis.fetch = async (url, init) => {
    captured = { url, init };
    return new Response(JSON.stringify({ ok: true }), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  };

  try {
    setCsrfToken("csrf-test-123");
    await apiRequest("/api/v1/memory/remember", {
      method: "POST",
      body: { bot_id: "bot-1", text: "مرحبا بالعالم" },
    });
    assert.equal(captured.url, "/api/v1/memory/remember");
    assert.equal(captured.init.headers["x-csrf-token"], "csrf-test-123");
    assert.equal(captured.init.headers["content-type"], "application/json");
    const parsed = JSON.parse(captured.init.body);
    assert.equal(typeof parsed, "object");
    assert.deepEqual(parsed, { bot_id: "bot-1", text: "مرحبا بالعالم" });
  } finally {
    setCsrfToken(null);
    globalThis.fetch = originalFetch;
  }
});

test("MemoryPage never double-stringifies payloads into apiRequest", () => {
  const src = readFileSync(new URL("../src/pages/MemoryPage.tsx", import.meta.url), "utf8");
  assert.doesNotMatch(src, /body:\s*JSON\.stringify\(/);
});

test("MemoryPage tab permissions do not grant backups or isolation to memory.review alone", () => {
  const src = readFileSync(new URL("../src/pages/MemoryPage.tsx", import.meta.url), "utf8");
  const canBackupsMatch = src.match(/const canBackups =([\s\S]*?);/);
  const canIsolateMatch = src.match(/const canIsolate =([\s\S]*?);/);
  assert.ok(canBackupsMatch, "expected canBackups declaration");
  assert.ok(canIsolateMatch, "expected canIsolate declaration");
  assert.doesNotMatch(canBackupsMatch[1], /memory\.review/);
  assert.doesNotMatch(canIsolateMatch[1], /memory\.review/);
});

test("SettingsPage validates integer values and gates Revert button on can_edit", () => {
  const src = readFileSync(new URL("../src/pages/SettingsPage.tsx", import.meta.url), "utf8");
  assert.match(src, /Number\.isInteger\(/);
  assert.match(src, /disabled=\{!historyCanEdit\}/);
});

test("App.tsx surfaces fetch errors instead of swallowing them in OverviewPage and init", () => {
  const src = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
  assert.doesNotMatch(src, /\.catch\(\(\) => setBots\(\[\]\)\)/);
  assert.doesNotMatch(src, /\.catch\(\(\) => setProviders\(\[\]\)\)/);
  assert.match(src, /setStatusError\(/);
});

test("styles.css prioritizes IBM Plex Sans Arabic with readable RTL line-height and zero tracking", () => {
  const css = readFileSync(new URL("../src/styles.css", import.meta.url), "utf8");
  assert.match(css, /font-family:\s*"IBM Plex Sans Arabic"/);
  assert.match(css, /line-height:\s*1\.7/);
  assert.match(css, /letter-spacing:\s*0/);
});
