import { useEffect, useState } from "react";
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

const SVG_BASE = {
  viewBox: "0 0 24 24",
  fill: "none",
  stroke: "currentColor",
  strokeWidth: 1.85,
  strokeLinecap: "round" as const,
  strokeLinejoin: "round" as const,
};

function NavIcon({ id }: { id: PageId | "more" | "sun" | "moon" | "logout" | "cpu" | "globe" }) {
  switch (id) {
    case "overview":
      return (
        <svg {...SVG_BASE}>
          <rect x="3" y="3" width="7" height="7" rx="2" />
          <rect x="14" y="3" width="7" height="7" rx="2" />
          <rect x="3" y="14" width="7" height="7" rx="2" />
          <rect x="14" y="14" width="7" height="7" rx="2" />
        </svg>
      );
    case "bots":
      return (
        <svg {...SVG_BASE}>
          <rect x="4" y="8" width="16" height="12" rx="3.5" />
          <path d="M12 4v4M8.5 14h.01M15.5 14h.01M9 17h6" />
        </svg>
      );
    case "personas":
      return (
        <svg {...SVG_BASE}>
          <circle cx="12" cy="8" r="4" />
          <path d="M5 20c1.5-3.5 4.2-5 7-5s5.5 1.5 7 5" />
        </svg>
      );
    case "memory":
      return (
        <svg {...SVG_BASE}>
          <path d="M4 6c0-1.66 3.58-3 8-3s8 1.34 8 3-3.58 3-8 3-8-1.34-8-3z" />
          <path d="M4 12c0 1.66 3.58 3 8 3s8-1.34 8-3" />
          <path d="M4 6v12c0 1.66 3.58 3 8 3s8-1.34 8-3V6" />
        </svg>
      );
    case "logs":
      return (
        <svg {...SVG_BASE}>
          <path d="M4 6h16M4 12h16M4 18h10" />
        </svg>
      );
    case "settings":
      return (
        <svg {...SVG_BASE}>
          <circle cx="12" cy="12" r="3" />
          <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.2.6.8 1 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
        </svg>
      );
    case "security":
      return (
        <svg {...SVG_BASE}>
          <path d="M12 3l7 4v5c0 4.5-3 7.8-7 9-4-1.2-7-4.5-7-9V7l7-4z" />
        </svg>
      );
    case "more":
      return (
        <svg {...SVG_BASE}>
          <circle cx="5" cy="12" r="1.6" />
          <circle cx="12" cy="12" r="1.6" />
          <circle cx="19" cy="12" r="1.6" />
        </svg>
      );
    case "sun":
      return (
        <svg {...SVG_BASE}>
          <circle cx="12" cy="12" r="4" />
          <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M4.93 19.07l1.41-1.41M17.66 6.34l1.41-1.41" />
        </svg>
      );
    case "moon":
      return (
        <svg {...SVG_BASE}>
          <path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z" />
        </svg>
      );
    case "logout":
      return (
        <svg {...SVG_BASE}>
          <path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4M16 17l5-5-5-5M21 12H9" />
        </svg>
      );
    case "cpu":
      return (
        <svg {...SVG_BASE}>
          <rect x="6" y="6" width="12" height="12" rx="2" />
          <path d="M9 2v4M15 2v4M9 18v4M15 18v4M2 9h4M2 15h4M18 9h4M18 15h4" />
        </svg>
      );
    case "globe":
      return (
        <svg {...SVG_BASE}>
          <circle cx="12" cy="12" r="9" />
          <path d="M3 12h18M12 3a15 15 0 0 1 0 18M12 3a15 15 0 0 0 0 18" />
        </svg>
      );
  }
}

function shortModelName(model: string): string {
  const parts = model.split("/");
  return parts[parts.length - 1] || model;
}

function botInitial(name: string): string {
  const trimmed = name.trim();
  return trimmed ? Array.from(trimmed)[0] : "B";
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
  const [showServices, setShowServices] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    void apiRequest<HealthzResponse>("/healthz")
      .then(setHealth)
      .catch((err) => setError(err instanceof Error ? err.message : String(err)));

    if (canAccessPage(me, "bots")) {
      void apiRequest<BotSummary[]>("/api/v1/bots")
        .then(setBots)
        .catch((err) => {
          setBots([]);
          setError((prev) => prev ?? (err instanceof Error ? err.message : String(err)));
        });
      void apiRequest<ProviderStatus[]>("/api/v1/providers")
        .then(setProviders)
        .catch((err) => {
          setProviders([]);
          setError((prev) => prev ?? (err instanceof Error ? err.message : String(err)));
        });
    }
  }, [me]);

  const runningBots = bots.filter((b) => b.running).length;
  const healthyServices = health
    ? health.services.filter((s) => s.state === "healthy").length
    : 0;
  const totalServices = health ? health.services.length : 0;
  const allOk = health ? health.status === "ok" : false;

  return (
    <div className="stack">
      <div className="hero-card">
        <div className="hero-main">
          <div className="row" style={{ gap: "0.5rem" }}>
            <span className={`badge ${allOk ? "ok" : "warn"}`}>
              <span className={`status-dot ${allOk ? "ok" : "warn"}`} />
              {health ? `${health.profile} · ${health.status}` : t(locale, "loading")}
            </span>
          </div>
          <h2 className="hero-title">
            {locale === "ar"
              ? runningBots > 0
                ? `${runningBots} / ${bots.length} بوت متصل الآن`
                : "لوحة تحكم الأسطول"
              : runningBots > 0
                ? `${runningBots} / ${bots.length} bots online`
                : "Fleet Overview"}
          </h2>
          <p className="hero-sub">
            {locale === "ar"
              ? "TurnEngine الحي · ذاكرة SQLite WAL · مزوّد الذكاء الاصطناعي نشط."
              : "Live TurnEngine · SQLite WAL memory · LLM provider active."}
          </p>
        </div>
        <div className="hero-actions">
          {canAccessPage(me, "bots") && (
            <button type="button" className="btn" onClick={() => onNavigate("bots")}>
              {locale === "ar" ? "إدارة البوتات" : "Manage Bots"}
            </button>
          )}
          {canAccessPage(me, "memory") && (
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => onNavigate("memory")}
            >
              {locale === "ar" ? "الذاكرة" : "Memory"}
            </button>
          )}
        </div>
      </div>

      {error && (
        <div className="notice error">
          {t(locale, "errorPrefix")} {error}
        </div>
      )}

      <div className="kpi-grid">
        <div className="kpi-card">
          <div className="kpi-top">
            <span className="kpi-label">
              {locale === "ar" ? "البوتات المتصلة" : "Running Bots"}
            </span>
            <span className={`kpi-icon ${runningBots > 0 ? "ok" : "warn"}`}>
              <NavIcon id="bots" />
            </span>
          </div>
          <div className="kpi-value">
            {runningBots} / {bots.length}
          </div>
          <span className="kpi-sub">Discord Gateway v10</span>
        </div>

        <div className="kpi-card">
          <div className="kpi-top">
            <span className="kpi-label">
              {locale === "ar" ? "الخدمات السليمة" : "Healthy Services"}
            </span>
            <span className={`kpi-icon ${allOk ? "ok" : "warn"}`}>
              <NavIcon id="overview" />
            </span>
          </div>
          <div className="kpi-value">
            {healthyServices} / {totalServices}
          </div>
          <span className="kpi-sub">
            {locale === "ar" ? "جميع الوحدات جاهزة" : "All core modules"}
          </span>
        </div>

        <div className="kpi-card">
          <div className="kpi-top">
            <span className="kpi-label">
              {locale === "ar" ? "مزوّد الذكاء" : "LLM Providers"}
            </span>
            <span className="kpi-icon">
              <NavIcon id="cpu" />
            </span>
          </div>
          <div className="kpi-value">{providers.length}</div>
          <span className="kpi-sub">
            {providers.length > 0
              ? providers
                  .map((p) =>
                    p.key_pool
                      ? `${p.id} (${p.key_pool.healthy_keys}/${p.key_pool.total_keys})`
                      : p.id,
                  )
                  .join(", ")
              : "—"}
          </span>
        </div>

        <div className="kpi-card">
          <div className="kpi-top">
            <span className="kpi-label">
              {locale === "ar" ? "وضع التشغيل" : "Runtime"}
            </span>
            <span className="kpi-icon">
              <NavIcon id="security" />
            </span>
          </div>
          <div className="kpi-value" style={{ textTransform: "capitalize" }}>
            {health ? health.profile : "—"}
          </div>
          <span className="kpi-sub">Rust · SQLite WAL</span>
        </div>
      </div>

      {canAccessPage(me, "bots") && (
        <div className="card stack">
          <div className="card-head">
            <h3 style={{ margin: 0 }}>{t(locale, "navBots")}</h3>
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              onClick={() => onNavigate("bots")}
            >
              {locale === "ar" ? "عرض الكل" : "View all"}
            </button>
          </div>
          {bots.length === 0 ? (
            <div className="empty-state">
              {locale === "ar" ? "لا توجد بوتات مسجّلة حاليًا." : "No bots registered yet."}
            </div>
          ) : (
            <div className="bot-grid">
              {bots.map((bot, idx) => (
                <div key={bot.bot_id} className="bot-card">
                  <div className="bot-head">
                    <div className={`bot-avatar ${idx % 2 === 1 ? "alt" : ""}`}>
                      {botInitial(bot.display_name)}
                    </div>
                    <div className="bot-meta">
                      <h4 className="bot-name">{bot.display_name}</h4>
                      <div className="bot-sub mono">
                        {bot.bot_id} · v{bot.persona_version}
                      </div>
                    </div>
                    <span className={`badge ${bot.running ? "ok" : "warn"}`}>
                      <span className={`status-dot ${bot.running ? "ok" : "warn"}`} />
                      {bot.running
                        ? locale === "ar"
                          ? "متصل"
                          : "online"
                        : locale === "ar"
                          ? "متوقف"
                          : "stopped"}
                    </span>
                  </div>
                  <div className="bot-chips">
                    {bot.chat_chain.length > 0 ? (
                      bot.chat_chain.map((c) => (
                        <span key={`${c.provider_id}-${c.model}`} className="chip mono">
                          {c.provider_id} · {shortModelName(c.model)}
                        </span>
                      ))
                    ) : (
                      <span className="chip">
                        {locale === "ar" ? "لا يوجد نموذج" : "No model chain"}
                      </span>
                    )}
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {providers.some((p) => p.key_pool) && (
        <div className="card stack">
          <div className="card-head">
            <h3 style={{ margin: 0 }}>
              {locale === "ar" ? "تجمّع مفاتيح API" : "API Key Pool"}
            </h3>
            <span className="chip mono">
              {locale === "ar" ? "تدوير وتجاوز الأعطال" : "round-robin failover"}
            </span>
          </div>
          <div className="grid">
            {providers
              .filter((p) => p.key_pool)
              .map((p) => {
                const pool = p.key_pool!;
                const ok = pool.healthy_keys > 0;
                return (
                  <div key={p.id} className="subcard stack" style={{ gap: "0.45rem" }}>
                    <div
                      className="row"
                      style={{ justifyContent: "space-between", alignItems: "center" }}
                    >
                      <strong className="mono">{p.id}</strong>
                      <span className={`badge ${ok ? "ok" : "danger"}`}>
                        <span className={`status-dot ${ok ? "ok" : "danger"}`} />
                        {pool.healthy_keys}/{pool.total_keys}{" "}
                        {locale === "ar" ? "نشط" : "active"}
                      </span>
                    </div>
                    <div className="bot-chips">
                      <span className="chip mono">
                        {locale === "ar" ? "طلبات" : "req"}: {pool.total_requests}
                      </span>
                      <span className="chip mono">
                        429: {pool.total_rate_limits}
                      </span>
                      {pool.cooling_keys > 0 && (
                        <span className="chip mono">
                          {locale === "ar" ? "تهدئة" : "cool"}: {pool.cooling_keys}
                        </span>
                      )}
                      {pool.disabled_keys > 0 && (
                        <span className="chip mono">
                          {locale === "ar" ? "معطّل" : "disabled"}: {pool.disabled_keys}
                        </span>
                      )}
                    </div>
                  </div>
                );
              })}
          </div>
        </div>
      )}

      <div className="card stack">
        <div className="card-head">
          <div className="row" style={{ gap: "0.55rem" }}>
            <h3 style={{ margin: 0 }}>
              {locale === "ar" ? "الخدمات الداخلية" : "Internal Services"}
            </h3>
            {health && (
              <span className={`badge ${allOk ? "ok" : "warn"}`}>
                {healthyServices}/{totalServices} {locale === "ar" ? "سليم" : "healthy"}
              </span>
            )}
          </div>
          <button
            type="button"
            className="btn btn-secondary btn-sm"
            onClick={() => setShowServices((prev) => !prev)}
          >
            {showServices
              ? locale === "ar"
                ? "إخفاء التفاصيل"
                : "Hide details"
              : locale === "ar"
                ? "عرض التفاصيل"
                : "Show details"}
          </button>
        </div>

        {showServices && health && (
          <div className="grid">
            {health.services.map((svc) => (
              <div key={svc.service_name} className="subcard">
                <div className="row" style={{ justifyContent: "space-between", marginBottom: "0.2rem" }}>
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
  const [statusError, setStatusError] = useState<string | null>(null);
  const [me, setMe] = useState<MeResponse | null>(null);
  const [page, setPage] = useState<PageId>("overview");
  const [moreOpen, setMoreOpen] = useState(false);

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
      if (next.csrf_token) {
        setCsrfToken(next.csrf_token);
      }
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
        setStatusError(null);
      } catch (err) {
        setOwnerExists(true);
        setStatusError(err instanceof Error ? err.message : String(err));
      }
      await refreshMe();
      setLoading(false);
    }
    void init();
  }, []);

  async function handleLogout() {
    setMoreOpen(false);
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
      <>
        {statusError && (
          <div className="notice error" style={{ margin: "1rem auto", maxWidth: "440px" }}>
            {t(locale, "errorPrefix")} {statusError}
          </div>
        )}
        <AuthGate
          locale={locale}
          ownerExists={ownerExists}
          onAuthenticated={(next) => {
            setOwnerExists(true);
            setStatusError(null);
            setMe(next);
            setPage(next.totp_enrollment_required ? "security" : "overview");
          }}
          onToggleLocale={toggleLocale}
          onToggleTheme={toggleTheme}
          themeLabel={themeLabel}
        />
      </>
    );
  }

  const navItems: { id: PageId; label: string; short: string }[] = [
    { id: "overview", label: t(locale, "navOverview"), short: locale === "ar" ? "الرئيسية" : "Home" },
    { id: "bots", label: t(locale, "navBots"), short: locale === "ar" ? "البوتات" : "Bots" },
    { id: "personas", label: t(locale, "navPersonas"), short: locale === "ar" ? "الشخصيات" : "Persona" },
    { id: "memory", label: t(locale, "navMemory"), short: locale === "ar" ? "الذاكرة" : "Memory" },
    { id: "logs", label: t(locale, "navLogs"), short: locale === "ar" ? "السجلات" : "Logs" },
    { id: "settings", label: t(locale, "navSettings"), short: locale === "ar" ? "الإعدادات" : "Settings" },
    { id: "security", label: t(locale, "navSecurity"), short: locale === "ar" ? "الأمان" : "Security" },
  ];

  const primaryIds: PageId[] = ["overview", "bots", "personas", "memory"];
  const primaryItems = navItems.filter((i) => primaryIds.includes(i.id));
  const secondaryItems = navItems.filter((i) => !primaryIds.includes(i.id));

  const lockedToSecurity = me.totp_enrollment_required;
  const activePage: PageId = lockedToSecurity ? "security" : page;
  const isSecondaryActive = secondaryItems.some((i) => i.id === activePage);

  function navigate(target: PageId) {
    setPage(target);
    setMoreOpen(false);
    window.scrollTo({ top: 0, behavior: "smooth" });
  }

  return (
    <div className="layout">
      {/* Desktop glass sidebar */}
      <aside className="sidebar">
        <div className="brand">
          <div className="brand-mark" aria-hidden="true">
            <svg width="20" height="20" {...SVG_BASE}>
              <rect x="4" y="8" width="16" height="12" rx="3.5" />
              <path d="M12 4v4M8.5 14h.01M15.5 14h.01" />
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
                onClick={() => navigate(item.id)}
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

      {/* Mobile compact sticky top bar */}
      <header className="mobile-topbar">
        <div className="mobile-brand">
          <div className="brand-mark sm" aria-hidden="true">
            <svg width="17" height="17" {...SVG_BASE}>
              <rect x="4" y="8" width="16" height="12" rx="3.5" />
              <path d="M12 4v4M8.5 14h.01M15.5 14h.01" />
            </svg>
          </div>
          <div className="mobile-brand-text">
            <strong>{t(locale, "appTitle")}</strong>
            <small>
              {me.account.username} {me.account.is_owner ? "· Owner" : ""}
            </small>
          </div>
        </div>
        <div className="mobile-topbar-actions">
          <button
            type="button"
            className="icon-btn"
            aria-label={t(locale, "langToggle")}
            onClick={toggleLocale}
          >
            <NavIcon id="globe" />
          </button>
          <button
            type="button"
            className="icon-btn"
            aria-label={themeLabel}
            onClick={toggleTheme}
          >
            <NavIcon id={theme === "dark" ? "sun" : "moon"} />
          </button>
        </div>
      </header>

      <main className="main">
        {activePage === "overview" && (
          <OverviewPage locale={locale} me={me} onNavigate={navigate} />
        )}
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

      {/* Mobile floating glass bottom nav pill */}
      <nav className="bottom-nav" aria-label={locale === "ar" ? "التنقل" : "Navigation"}>
        {primaryItems.map((item) => {
          const allowed = !lockedToSecurity && canAccessPage(me, item.id);
          return (
            <button
              key={item.id}
              type="button"
              className={activePage === item.id ? "active" : ""}
              disabled={!allowed}
              onClick={() => navigate(item.id)}
            >
              <NavIcon id={item.id} />
              <span>{item.short}</span>
            </button>
          );
        })}
        <button
          type="button"
          className={isSecondaryActive || moreOpen ? "active" : ""}
          onClick={() => setMoreOpen(true)}
        >
          <NavIcon id="more" />
          <span>{locale === "ar" ? "المزيد" : "More"}</span>
        </button>
      </nav>

      {/* Mobile bottom sheet for secondary sections & account actions */}
      {moreOpen && (
        <div
          className="sheet-backdrop"
          role="presentation"
          onClick={() => setMoreOpen(false)}
        >
          <div
            className="sheet-panel"
            role="dialog"
            aria-modal="true"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="sheet-handle" />
            {secondaryItems.map((item) => {
              const allowed = !lockedToSecurity && canAccessPage(me, item.id);
              const disabled = item.id === "security" ? false : !allowed;
              return (
                <button
                  key={item.id}
                  type="button"
                  className={`sheet-item ${activePage === item.id ? "active" : ""}`}
                  disabled={disabled}
                  onClick={() => navigate(item.id)}
                >
                  <NavIcon id={item.id} />
                  <span>{item.label}</span>
                </button>
              );
            })}
            <button
              type="button"
              className="sheet-item danger"
              onClick={() => void handleLogout()}
            >
              <NavIcon id="logout" />
              <span>{t(locale, "logout")}</span>
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
