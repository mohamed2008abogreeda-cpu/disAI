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
import type { HealthzResponse, Locale, MeResponse, Theme } from "./types.ts";

function OverviewPage({ locale }: { locale: Locale }) {
  const [health, setHealth] = useState<HealthzResponse | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    void apiRequest<HealthzResponse>("/healthz")
      .then(setHealth)
      .catch((err) => setError(err instanceof Error ? err.message : String(err)));
  }, []);

  return (
    <div className="stack">
      {error && (
        <div className="notice error">
          {t(locale, "errorPrefix")} {error}
        </div>
      )}
      <div className="card">
        <div className="row" style={{ justifyContent: "space-between", marginBottom: "0.75rem" }}>
          <h2 style={{ margin: 0 }}>{t(locale, "healthTitle")}</h2>
          {health && (
            <span className={`badge ${health.status === "ok" ? "ok" : "warn"}`}>
              {health.profile} · {health.status}
            </span>
          )}
        </div>
        {!health ? (
          <p style={{ color: "var(--muted)" }}>{t(locale, "loading")}</p>
        ) : (
          <div className="grid">
            {health.services.map((svc) => (
              <div
                key={svc.service_name}
                className="card"
                style={{ marginBottom: 0, background: "var(--surface-2)" }}
              >
                <div className="row" style={{ justifyContent: "space-between" }}>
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

  return (
    <div className="layout">
      <aside className="sidebar">
        <div className="brand">
          <h1>{t(locale, "appTitle")}</h1>
          <small>
            {me.account.username} {me.account.is_owner ? "(Owner)" : ""}
          </small>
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
                {item.label}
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
        {activePage === "overview" && <OverviewPage locale={locale} />}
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
            onRefreshMe={refreshMe}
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
