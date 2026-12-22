import { useState, type FormEvent } from "react";
import { apiRequest, setCsrfToken } from "../lib/api.ts";
import { t } from "../lib/i18n.ts";
import type { Locale, MeResponse } from "../types.ts";

interface AuthGateProps {
  locale: Locale;
  ownerExists: boolean;
  onAuthenticated: (me: MeResponse) => void;
  onToggleLocale: () => void;
  onToggleTheme: () => void;
  themeLabel: string;
}

type AuthTab = "login" | "invite";

export function AuthGate({
  locale,
  ownerExists,
  onAuthenticated,
  onToggleLocale,
  onToggleTheme,
  themeLabel,
}: AuthGateProps) {
  const initialInvite = new URLSearchParams(window.location.search).get("invite") ?? "";
  const [tab, setTab] = useState<AuthTab>(initialInvite ? "invite" : "login");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [totpCode, setTotpCode] = useState("");
  const [inviteToken, setInviteToken] = useState(initialInvite);
  const [error, setError] = useState<string | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setMessage(null);
    setBusy(true);
    try {
      if (!ownerExists) {
        await apiRequest("/api/v1/auth/bootstrap-owner", {
          method: "POST",
          body: { username, password },
        });
        setMessage(t(locale, "savedOk"));
      } else if (tab === "invite") {
        await apiRequest("/api/v1/auth/invites/accept", {
          method: "POST",
          body: { token: inviteToken, username, password },
        });
        setTab("login");
        setMessage(t(locale, "savedOk"));
        setBusy(false);
        return;
      }

      const loginRes = await apiRequest<{ csrf_token: string }>("/api/v1/auth/login", {
        method: "POST",
        body: {
          username,
          password,
          totp_code: totpCode.trim() || undefined,
          device_label: "dashboard-web",
        },
      });
      setCsrfToken(loginRes.csrf_token);
      const me = await apiRequest<MeResponse>("/api/v1/auth/me");
      onAuthenticated(me);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="auth-wrap">
      <div className="card auth-card">
        <div className="row" style={{ justifyContent: "space-between", marginBottom: "0.75rem" }}>
          <div>
            <h1 style={{ margin: 0, fontSize: "1.3rem" }}>{t(locale, "appTitle")}</h1>
            <small style={{ color: "var(--muted)" }}>{t(locale, "appSubtitle")}</small>
          </div>
          <div className="row">
            <button type="button" className="btn btn-secondary" onClick={onToggleLocale}>
              {t(locale, "langToggle")}
            </button>
            <button type="button" className="btn btn-secondary" onClick={onToggleTheme}>
              {themeLabel}
            </button>
          </div>
        </div>

        <h2 style={{ fontSize: "1.05rem", marginTop: "0.5rem" }}>
          {!ownerExists
            ? t(locale, "bootstrapTitle")
            : tab === "invite"
              ? t(locale, "inviteTitle")
              : t(locale, "loginTitle")}
        </h2>

        {ownerExists && (
          <div className="row" style={{ marginBottom: "0.75rem" }}>
            <button
              type="button"
              className={`btn ${tab === "login" ? "" : "btn-secondary"}`}
              onClick={() => setTab("login")}
            >
              {t(locale, "loginTitle")}
            </button>
            <button
              type="button"
              className={`btn ${tab === "invite" ? "" : "btn-secondary"}`}
              onClick={() => setTab("invite")}
            >
              {t(locale, "inviteTitle")}
            </button>
          </div>
        )}

        {error && (
          <div className="notice error">
            {t(locale, "errorPrefix")} {error}
          </div>
        )}
        {message && <div className="notice">{message}</div>}

        <form onSubmit={handleSubmit} className="stack">
          {ownerExists && tab === "invite" && (
            <div className="field">
              <label htmlFor="invite-token">{t(locale, "inviteToken")}</label>
              <input
                id="invite-token"
                type="text"
                value={inviteToken}
                onChange={(e) => setInviteToken(e.target.value)}
                required
              />
            </div>
          )}

          <div className="field">
            <label htmlFor="auth-user">{t(locale, "username")}</label>
            <input
              id="auth-user"
              type="text"
              value={username}
              onChange={(e) => setUsername(e.target.value)}
              autoComplete="username"
              required
            />
          </div>

          <div className="field">
            <label htmlFor="auth-pass">{t(locale, "password")}</label>
            <input
              id="auth-pass"
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              autoComplete={ownerExists && tab === "login" ? "current-password" : "new-password"}
              required
            />
          </div>

          {ownerExists && tab === "login" && (
            <div className="field">
              <label htmlFor="auth-totp">{t(locale, "totpCode")}</label>
              <input
                id="auth-totp"
                type="text"
                value={totpCode}
                onChange={(e) => setTotpCode(e.target.value)}
                placeholder="123456"
              />
            </div>
          )}

          <button type="submit" className="btn" disabled={busy}>
            {!ownerExists
              ? t(locale, "createOwner")
              : tab === "invite"
                ? t(locale, "acceptInvite")
                : t(locale, "signIn")}
          </button>
        </form>
      </div>
    </div>
  );
}
