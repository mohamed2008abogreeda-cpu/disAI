import { useEffect, useState, type ReactNode } from "react";
import { AuthGate } from "./components/AuthGate.tsx";
import { apiRequest, setCsrfToken } from "./lib/api.ts";
import { dirForLocale, t } from "./lib/i18n.ts";
import { canAccessPage, type PageId } from "./lib/permissions.ts";
import { BotsPage } from "./pages/BotsPage.tsx";
import { LogsPage } from "./pages/LogsPage.tsx";
import { MemoryPage } from "./pages/MemoryPage.tsx";
import { PersonasPage } from "./pages/PersonasPage.tsx";
import { SecurityPage } from "./pages/SecurityPage.tsx";
import { SettingsPage } from "./pages/SettingsPage.tsx";
import type {
  BotSummary,
  HealthzResponse,
  Locale,
  MeResponse,
  ProviderStatus,
  Theme,
} from "./types.ts";

function NavIcon({ id }: { id: PageId }) {
  const props = {
    viewBox: "0 0 24 24",
    fill: "none",
    stroke: "currentColor",
    strokeWidth: 1.8,
    strokeLinecap: "round" as const,
    strokeLinejoin: "round" as const,
  };
  switch (id) {
    case "overview":
      return (
        <svg {...props}>
          <rect x="3" y="3" width="7" height="7" rx="1.5" />
          <rect x="14" y="3" width="7" height="7" rx="1.5" />
          <rect x="3" y="14" width="7" height="7" rx="1.5" />
          <rect x="14" y="14" width="7" height="7" rx="1.5" />
        </svg>
      );
    case "bots":
      return (
        <svg {...props}>
          <rect x="4" y="8" width="16" height="12" rx="3" />
          <path d="M12 4v4M8 14h.01M16 14h.01M9 17h6" />
        </svg>
      );
    case "personas":
      return (
        <svg {...props}>
          <circle cx="12" cy="8" r="4" />
          <path d="M5 20c1.5-3.5 4.2-5 7-5s5.5 1.5 7 5" />
        </svg>
      );
    case "memory":
      return (
        <svg {...props}>
          <path d="M4 6c0-1.66 3.58-3 8-3s8 1.34 8 3-3.58 3-8 3-8-1.34-8-3z" />
          <path d="M4 12c0 1.66 3.58 3 8 3s8-1.34 8-3" />
          <path d="M4 6v12c0 1.66 3.58 3 8 3s8-1.34 8-3V6" />
        </svg>
      );
    case "logs":
      return (
        <svg {...props}>
          <path d="M4 6h16M4 12h16M4 18h10" />
        </svg>
      );
    case "settings":
      return (
        <svg {...props}>
          <circle cx="12" cy="12" r="3" />
          <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.2.6.8 1 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
        </svg>
      );
    case "security":
      return (
        <svg {...props}>
          <path d="M12 3l7 4v5c0 4.5-3 7.8-7 9-4-1.2-7-4.5-7-9V7l7-4z" />
        </svg>
      );
  }
}

function OverviewPage({
  locale,
  me,
  onNavigate,
}: {
  locale: Locale;
  me: MeResponse;
  onNavigate: (page: PageId) => void;
}) {
  const [health, setHealth] = useState<HealthzResponse | null>(null);
  const [bots, setBots] = useState<BotSummary[]>([]);
  const [providers, setProviders] = useState<ProviderStatus[]>([]);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    void apiRequest<HealthzResponse>("/healthz")
      .then(setHealth)
      .catch((err) => setError(err instanceof Error ? err.message : String(err)));

    if (canAccessPage(me, "bots")) {
      void apiRequest<BotSummary[]>("/api/v1/bots")
        .then(setBots)
        .catch(() => setBots([]));
      void apiRequest<ProviderStatus[]>("/api/v1/providers")
        .then(setProviders)
        .catch(() => setProviders([]));
    }
  }, [me]);

  const runningBots = bots.filter((b) => b.running).length;
  const healthyServices = health
    ? health.services.filter((s) => s.state === "healthy").length
    : 0;
  const totalServices = health ? health.services.length : 0;

  return (
    <div className="stack">
      <div className="page-header">
        <div>
          <h2>{t(locale, "healthTitle")}</h2>
          <p>
            {locale === "ar"
              ? "حالة البوتات الحية، مزوّدي الذكاء الاصطناعي، والخدمات الأساسية."
              : "Live status for bots, LLM providers, and core host services."}
          </p>
        </div>
        {health && (
          <span className={`badge ${health.status === "ok" ? "ok" : "warn"}`}>
            <span className={`status-dot ${health.status === "ok" ? "ok" : "warn"}`} />
            {health.profile} · {health.status}
          </span>
        )}
      </div>

      {error && (
        <div className="notice error">
          {t(locale, "errorPrefix")} {error}
        </div>
      )}

      <div className="kpi-grid">
        <div className="kpi-card">
          <span className="kpi-label">
            {locale === "ar" ? "البوتات المتصلة" : "Running Bots"}
          </span>
          <div className="kpi-value">
            <span className={`status-dot ${runningBots > 0 ? "ok" : "warn"}`} />
            {runningBots} / {bots.length}
          </div>
          <span className="kpi-sub">
            {locale === "ar" ? "عبر Discord Gateway v10" : "via Discord Gateway v10"}
          </span>
        </div>

        <div className="kpi-card">
          <span className="kpi-label">
            {locale === "ar" ? "الخدمات السليمة" : "Healthy Services"}
          </span>
          <div className="kpi-value">
            {healthyServices} / {totalServices}
          </div>
          <span className="kpi-sub">
            {locale === "ar" ? "جميع وحدات النظام" : "Core fleet modules"}
          </span>
        </div>

        <div className="kpi-card">
          <span className="kpi-label">
            {locale === "ar" ? "مزوّدو الذكاء الاصطناعي" : "LLM Providers"}
          </span>
          <div className="kpi-value">{providers.length}</div>
          <span className="kpi-sub">
            {providers.length > 0
              ? providers.map((p) => p.id).join(", ")
              : locale === "ar"
                ? "لا يوجد مزوّد مسجّل"
                : "No providers registered"}
          </span>
        </div>

        <div className="kpi-card">
          <span className="kpi-label">
            {locale === "ar" ? "وضع التشغيل" : "Runtime Profile"}
          </span>
          <div className="kpi-value" style={{ textTransform: "capitalize" }}>
            {health ? health.profile : "—"}
          </div>
          <span className="kpi-sub">Rust · SQLite WAL</span>
        </div>
      </div>

      {canAccessPage(me, "bots") && (
        <div className="card">
          <div className="row" style={{ justifyContent: "space-between", marginBottom: "0.9rem" }}>
            <h3 style={{ margin: 0 }}>{t(locale, "navBots")}</h3>
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              onClick={() => onNavigate("bots")}
            >
              {locale === "ar" ? "إدارة البوتات" : "Manage Bots"}
            </button>
          </div>
          {bots.length === 0 ? (
            <div className="empty-state">
              {locale === "ar" ? "لا توجد بوتات مسجّلة حاليًا." : "No bots registered yet."}
            </div>
          ) : (
            <div className="grid">
              {bots.map((bot) => (
                <div key={bot.bot_id} className="subcard stack" style={{ gap: "0.45rem" }}>
                  <div className="row" style={{ justifyContent: "space-between" }}>
                    <strong>{bot.display_name}</strong>
                    <span className={`badge ${bot.running ? "ok" : "warn"}`}>
                      <span className={`status-dot ${bot.running ? "ok" : "warn"}`} />
                      {bot.running ? "running" : "stopped"}
                    </span>
                  </div>
                  <small style={{ color: "var(--muted)" }} className="mono">
                    {bot.bot_id} · persona v{bot.persona_version}
                  </small>
                  <small style={{ color: "var(--muted)" }}>
                    {bot.chat_chain.length > 0
                      ? bot.chat_chain.map((c) => `${c.provider_id}:${c.model}`).join(" → ")
                      : locale === "ar"
                        ? "لم تُضبط سلسلة نموذج"
                        : "No chat model chain"}
                  </small>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      <div className="card">
        <div className="row" style={{ justifyContent: "space-between", marginBottom: "0.9rem" }}>
          <h3 style={{ margin: 0 }}>
            {locale === "ar" ? "الخدمات الداخلية" : "Internal Services"}
          </h3>
        </div>
        {!health ? (
          <p style={{ color: "var(--muted)" }}>{t(locale, "loading")}</p>
        ) : (
          <div className="grid">
            {health.services.map((svc) => (
              <div key={svc.service_name} className="subcard">
                <div className="row" style={{ justifyContent: "space-between", marginBottom: "0.25rem" }}>
                  <strong className="mono">{svc.service_name}</strong>
                  <span className={`badge ${svc.state === "healthy" ? "ok" : "danger"}`}>
                    {svc.state}
                  </span>
                </div>
                <small style={{ color: "var(--muted)" }}>
                  v{svc.version} — {svc.message}
                </small>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}

export function App() {
  const [locale, setLocale] = useState<Locale>(() =>
    localStorage.getItem("fleet.locale") === "en" ? "en" : "ar",
  );
  const [theme, setTheme] = useState<Theme>(() =>
    localStorage.getItem("fleet.theme") === "light" ? "light" : "dark",
  );
  const [loading, setLoading] = useState(true);
  const [ownerExists, setOwnerExists] = useState(true);
  const [me, setMe] = useState<MeResponse | null>(null);
  const [page, setPage] = useState<PageId>("overview");

  useEffect(() => {
    document.documentElement.lang = locale;
    document.documentElement.dir = dirForLocale(locale);
    localStorage.setItem("fleet.locale", locale);
  }, [locale]);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    localStorage.setItem("fleet.theme", theme);
  }, [theme]);

  async function refreshMe() {
    try {
      const next = await apiRequest<MeResponse>("/api/v1/auth/me");
      setMe(next);
      if (next.totp_enrollment_required) {
        setPage("security");
      }
    } catch {
      setMe(null);
      setCsrfToken(null);
    }
  }

  useEffect(() => {
    async function init() {
      try {
        const status = await apiRequest<{ owner_exists: boolean }>("/api/v1/auth/status");
        setOwnerExists(status.owner_exists);
      } catch {
        setOwnerExists(true);
      }
      await refreshMe();
      setLoading(false);
    }
    void init();
  }, []);

  async function handleLogout() {
    try {
      await apiRequest("/api/v1/auth/logout", { method: "POST" });
    } finally {
      setCsrfToken(null);
      setMe(null);
    }
  }

  const themeLabel = theme === "dark" ? t(locale, "themeLight") : t(locale, "themeDark");
  const toggleLocale = () => setLocale((prev) => (prev === "ar" ? "en" : "ar"));
  const toggleTheme = () => setTheme((prev) => (prev === "dark" ? "light" : "dark"));

  if (loading) {
    return (
      <div className="auth-wrap">
        <div className="card">{t(locale, "loading")}</div>
      </div>
    );
  }

  if (!me) {
    return (
      <AuthGate
        locale={locale}
        ownerExists={ownerExists}
        onAuthenticated={(next) => {
          setOwnerExists(true);
          setMe(next);
          setPage(next.totp_enrollment_required ? "security" : "overview");
        }}
        onToggleLocale={toggleLocale}
        onToggleTheme={toggleTheme}
        themeLabel={themeLabel}
      />
    );
  }

  const navItems: { id: PageId; label: string }[] = [
    { id: "overview", label: t(locale, "navOverview") },
    { id: "bots", label: t(locale, "navBots") },
    { id: "personas", label: t(locale, "navPersonas") },
    { id: "memory", label: t(locale, "navMemory") },
    { id: "logs", label: t(locale, "navLogs") },
    { id: "settings", label: t(locale, "navSettings") },
    { id: "security", label: t(locale, "navSecurity") },
  ];

  const lockedToSecurity = me.totp_enrollment_required;
  const activePage: PageId = lockedToSecurity ? "security" : page;

  const pageShell = (content: ReactNode) => content;

  return (
    <div className="layout">
      <aside className="sidebar">
        <div className="brand">
          <div className="brand-mark" aria-hidden="true">
            <svg
              width="20"
              height="20"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2.1"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <rect x="4" y="8" width="16" height="12" rx="3" />
              <path d="M12 4v4M9 14h.01M15 14h.01" />
            </svg>
          </div>
          <div>
            <h1>{t(locale, "appTitle")}</h1>
            <small>
              {me.account.username} {me.account.is_owner ? "· Owner" : ""}
            </small>
          </div>
        </div>
        <nav className="nav">
          {navItems.map((item) => {
            const allowed = !lockedToSecurity && canAccessPage(me, item.id);
            const disabled = item.id === "security" ? false : !allowed;
            return (
              <button
                key={item.id}
                type="button"
                className={activePage === item.id ? "active" : ""}
                disabled={disabled}
                onClick={() => setPage(item.id)}
              >
                <NavIcon id={item.id} />
                <span>{item.label}</span>
              </button>
            );
          })}
        </nav>
        <div className="sidebar-footer">
          <button type="button" className="btn btn-secondary" onClick={toggleLocale}>
            {t(locale, "langToggle")}
          </button>
          <button type="button" className="btn btn-secondary" onClick={toggleTheme}>
            {themeLabel}
          </button>
          <button type="button" className="btn btn-secondary" onClick={() => void handleLogout()}>
            {t(locale, "logout")}
          </button>
        </div>
      </aside>

      <main className="main">
        {activePage === "overview" &&
          pageShell(<OverviewPage locale={locale} me={me} onNavigate={setPage} />)}
        {activePage === "bots" &&
          (canAccessPage(me, "bots") ? (
            <BotsPage locale={locale} me={me} />
          ) : (
            <div className="card">{t(locale, "noPermission")}</div>
          ))}
        {activePage === "personas" &&
          (canAccessPage(me, "personas") ? (
            <PersonasPage locale={locale} me={me} />
          ) : (
            <div className="card">{t(locale, "noPermission")}</div>
          ))}
        {activePage === "memory" &&
          (canAccessPage(me, "memory") ? (
            <MemoryPage locale={locale} me={me} />
          ) : (
            <div className="card">{t(locale, "noPermission")}</div>
          ))}
        {activePage === "logs" &&
          (canAccessPage(me, "logs") ? (
            <LogsPage locale={locale} me={me} />
          ) : (
            <div className="card">{t(locale, "noPermission")}</div>
          ))}
        {activePage === "settings" && <SettingsPage locale={locale} />}
        {activePage === "security" && (
          <SecurityPage
            locale={locale}
            me={me}
            onLoggedOut={() => {
              setCsrfToken(null);
              setMe(null);
            }}
          />
        )}
      </main>
    </div>
  );
}
