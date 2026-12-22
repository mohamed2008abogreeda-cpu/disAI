import { useState, type FormEvent } from "react";
import { apiRequest } from "../lib/api.ts";
import { t } from "../lib/i18n.ts";
import { hasAnyScopePermission } from "../lib/permissions.ts";
import type { AuditEventRecord, ConversationLogRecord, Locale, MeResponse } from "../types.ts";

interface LogsPageProps {
  locale: Locale;
  me: MeResponse;
}

export function LogsPage({ locale, me }: LogsPageProps) {
  const canViewConvos = hasAnyScopePermission(me, "logs.conversations");
  const canViewAudit =
    hasAnyScopePermission(me, "logs.stats") ||
    hasAnyScopePermission(me, "logs.errors") ||
    canViewConvos;

  const [tab, setTab] = useState<"convos" | "audit">(canViewConvos ? "convos" : "audit");
  const [guildId, setGuildId] = useState("");
  const [channelId, setChannelId] = useState("");
  const [botId, setBotId] = useState("");
  const [search, setSearch] = useState("");
  const [convos, setConvos] = useState<ConversationLogRecord[]>([]);
  const [audits, setAudits] = useState<AuditEventRecord[]>([]);
  const [auditAction, setAuditAction] = useState("");
  const [auditTarget, setAuditTarget] = useState("");
  const [error, setError] = useState<string | null>(null);

  async function loadConvos(e?: FormEvent) {
    e?.preventDefault();
    setError(null);
    const params = new URLSearchParams();
    if (guildId.trim()) params.set("guild_id", guildId.trim());
    if (channelId.trim()) params.set("channel_id", channelId.trim());
    if (botId.trim()) params.set("bot_id", botId.trim());
    if (search.trim()) params.set("search", search.trim());
    try {
      const data = await apiRequest<ConversationLogRecord[]>(
        `/api/v1/logs/conversations?${params.toString()}`,
      );
      setConvos(data);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function loadAudit(e?: FormEvent) {
    e?.preventDefault();
    setError(null);
    const params = new URLSearchParams({ limit: "100" });
    if (auditAction.trim()) params.set("action", auditAction.trim());
    if (auditTarget.trim()) params.set("target", auditTarget.trim());
    try {
      const data = await apiRequest<AuditEventRecord[]>(`/api/v1/audit?${params.toString()}`);
      setAudits(data);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  return (
    <div className="stack">
      <div className="notice">{t(locale, "logsAuditNotice")}</div>
      {error && (
        <div className="notice error">
          {t(locale, "errorPrefix")} {error}
        </div>
      )}

      <div className="row">
        {canViewConvos && (
          <button
            type="button"
            className={`btn ${tab === "convos" ? "" : "btn-secondary"}`}
            onClick={() => setTab("convos")}
          >
            {t(locale, "conversationsTab")}
          </button>
        )}
        {canViewAudit && (
          <button
            type="button"
            className={`btn ${tab === "audit" ? "" : "btn-secondary"}`}
            onClick={() => setTab("audit")}
          >
            {t(locale, "auditTab")}
          </button>
        )}
      </div>

      {tab === "convos" && canViewConvos && (
        <div className="card stack">
          <form className="row" onSubmit={(e) => void loadConvos(e)}>
            <input
              type="text"
              placeholder={t(locale, "guildFilter")}
              value={guildId}
              onChange={(e) => setGuildId(e.target.value)}
            />
            <input
              type="text"
              placeholder={t(locale, "channelFilter")}
              value={channelId}
              onChange={(e) => setChannelId(e.target.value)}
            />
            <input
              type="text"
              placeholder={t(locale, "botFilter")}
              value={botId}
              onChange={(e) => setBotId(e.target.value)}
            />
            <input
              type="text"
              placeholder={t(locale, "searchPlaceholder")}
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
            <button type="submit" className="btn">
              {t(locale, "applyFilter")}
            </button>
          </form>

          <div className="chat-stream">
            {convos.length === 0 ? (
              <p style={{ color: "var(--muted)" }}>{t(locale, "empty")}</p>
            ) : (
              convos.map((m) => (
                <div
                  key={m.id}
                  className={`bubble ${m.direction.startsWith("outbound") ? "outbound" : ""} ${m.deleted ? "deleted" : ""}`}
                >
                  <div className="bubble-meta mono">
                    {m.bot_id} · {m.source_guild_id}/{m.channel_id} · {m.direction}
                  </div>
                  <div>{m.deleted ? t(locale, "deletedMessage") : m.content}</div>
                </div>
              ))
            )}
          </div>
        </div>
      )}

      {tab === "audit" && canViewAudit && (
        <div className="card stack">
          <form className="row" onSubmit={(e) => void loadAudit(e)}>
            <input
              type="text"
              placeholder="action (e.g. logs.conversations.view)"
              value={auditAction}
              onChange={(e) => setAuditAction(e.target.value)}
            />
            <input
              type="text"
              placeholder="target (e.g. guild id)"
              value={auditTarget}
              onChange={(e) => setAuditTarget(e.target.value)}
            />
            <button type="submit" className="btn">
              {t(locale, "applyFilter")}
            </button>
          </form>

          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>Action</th>
                  <th>Actor</th>
                  <th>Target</th>
                  <th>Detail</th>
                </tr>
              </thead>
              <tbody>
                {audits.map((row) => (
                  <tr key={row.id}>
                    <td className="mono">{row.action}</td>
                    <td className="mono">{row.actor_id}</td>
                    <td className="mono">{row.target}</td>
                    <td className="mono">{row.detail_json}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      )}
    </div>
  );
}
