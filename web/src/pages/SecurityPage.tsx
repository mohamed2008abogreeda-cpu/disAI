import { useEffect, useState, type FormEvent } from "react";
import { apiRequest } from "../lib/api.ts";
import { t } from "../lib/i18n.ts";
import { hasPermission } from "../lib/permissions.ts";
import type { AccountSummary, Locale, MeResponse, SessionSummary } from "../types.ts";

interface SecurityPageProps {
  locale: Locale;
  me: MeResponse;
  onLoggedOut: () => void;
}

export function SecurityPage({ locale, me, onLoggedOut }: SecurityPageProps) {
  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [accounts, setAccounts] = useState<AccountSummary[]>([]);
  const [catalogue, setCatalogue] = useState<string[]>([]);
  const [inviteOut, setInviteOut] = useState<string | null>(null);
  const [grantAccount, setGrantAccount] = useState("");
  const [grantPerm, setGrantPerm] = useState("bot.view");
  const [grantScopeType, setGrantScopeType] = useState<"global" | "bot" | "server">("global");
  const [grantScopeId, setGrantScopeId] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const canInvite = hasPermission(me, "accounts.invite", { type: "global" });
  const canGrant = hasPermission(me, "permissions.grant", { type: "global" });

  async function refresh() {
    try {
      const sess = await apiRequest<SessionSummary[]>("/api/v1/auth/sessions");
      setSessions(sess);
      if (canGrant) {
        const [accts, cat] = await Promise.all([
          apiRequest<AccountSummary[]>("/api/v1/accounts"),
          apiRequest<{ permissions: string[] }>("/api/v1/permissions/catalogue"),
        ]);
        setAccounts(accts);
        setCatalogue(cat.permissions);
        if (!grantAccount && accts.length > 0) setGrantAccount(accts[0].id);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  useEffect(() => {
    void refresh();
  }, []);

  async function handleCreateInvite() {
    setError(null);
    try {
      const res = await apiRequest<{ token: string }>("/api/v1/auth/invites", {
        method: "POST",
        body: { preset_permissions: [] },
      });
      setInviteOut(res.token);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleRevokeSession(id: string) {
    setError(null);
    try {
      await apiRequest(`/api/v1/auth/sessions/${encodeURIComponent(id)}`, { method: "DELETE" });
      await refresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleLogoutAll() {
    setError(null);
    try {
      await apiRequest("/api/v1/auth/logout-all", { method: "POST" });
      onLoggedOut();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleGrant(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setNotice(null);
    const scope =
      grantScopeType === "global"
        ? { type: "global" }
        : { type: grantScopeType, id: grantScopeId.trim() };
    try {
      await apiRequest("/api/v1/permissions/grants", {
        method: "POST",
        body: { account_id: grantAccount, permission: grantPerm, scope },
      });
      setNotice(t(locale, "savedOk"));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  return (
    <div className="stack">
      {error && (
        <div className="notice error">
          {t(locale, "errorPrefix")} {error}
        </div>
      )}
      {notice && <div className="notice">{notice}</div>}

      <div className="card stack">
        <div className="row" style={{ justifyContent: "space-between" }}>
          <h3 style={{ margin: 0 }}>{t(locale, "activeSessions")}</h3>
          <button type="button" className="btn btn-danger" onClick={() => void handleLogoutAll()}>
            {t(locale, "logoutAll")}
          </button>
        </div>
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th>Device</th>
                <th>Status</th>
                <th>Action</th>
              </tr>
            </thead>
            <tbody>
              {sessions.map((s) => (
                <tr key={s.id}>
                  <td className="mono">{s.device_label}</td>
                  <td>{s.revoked_at_unix ? "revoked" : "active"}</td>
                  <td>
                    {!s.revoked_at_unix && (
                      <button
                        type="button"
                        className="btn btn-secondary"
                        onClick={() => void handleRevokeSession(s.id)}
                      >
                        {t(locale, "revoke")}
                      </button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>

      {canInvite && (
        <div className="card stack">
          <h3 style={{ margin: 0 }}>{t(locale, "createInvite")}</h3>
          <div>
            <button type="button" className="btn" onClick={() => void handleCreateInvite()}>
              {t(locale, "createInvite")}
            </button>
          </div>
          {inviteOut && <div className="mono">{inviteOut}</div>}
        </div>
      )}

      {canGrant && (
        <form className="card stack" onSubmit={handleGrant}>
          <h3 style={{ margin: 0 }}>{t(locale, "grantPermission")}</h3>
          <div className="row">
            <select value={grantAccount} onChange={(e) => setGrantAccount(e.target.value)}>
              {accounts.map((a) => (
                <option key={a.id} value={a.id}>
                  {a.username} ({a.id.slice(0, 8)})
                </option>
              ))}
            </select>
            <select value={grantPerm} onChange={(e) => setGrantPerm(e.target.value)}>
              {catalogue.map((p) => (
                <option key={p} value={p}>
                  {p}
                </option>
              ))}
            </select>
            <select
              value={grantScopeType}
              onChange={(e) =>
                setGrantScopeType(e.target.value as "global" | "bot" | "server")
              }
            >
              <option value="global">global</option>
              <option value="bot">bot</option>
              <option value="server">server</option>
            </select>
            {grantScopeType !== "global" && (
              <input
                type="text"
                placeholder="scope id"
                value={grantScopeId}
                onChange={(e) => setGrantScopeId(e.target.value)}
                required
              />
            )}
            <button type="submit" className="btn">
              {t(locale, "grantPermission")}
            </button>
          </div>
        </form>
      )}
    </div>
  );
}
