import { useCallback, useEffect, useState } from "react";
import { apiRequest } from "../lib/api.ts";
import { t } from "../lib/i18n.ts";
import { hasAnyScopePermission } from "../lib/permissions.ts";
import type {
  BackupsOverview,
  GuildMemoryPolicyRecord,
  Locale,
  MeResponse,
  MemoryEntryRecord,
  ProfileCard,
} from "../types.ts";

type MemoryTab = "review" | "archive" | "profiles" | "servers" | "backups";

export function MemoryPage({ locale, me }: { locale: Locale; me: MeResponse }) {
  const canReview =
    hasAnyScopePermission(me, "memory.review") &&
    hasAnyScopePermission(me, "logs.conversations");
  const canBackups =
    hasAnyScopePermission(me, "memory.archive.restore") ||
    hasAnyScopePermission(me, "memory.review");
  const canIsolate =
    hasAnyScopePermission(me, "settings.edit:memory") ||
    hasAnyScopePermission(me, "memory.review");

  const [tab, setTab] = useState<MemoryTab>(canReview ? "review" : canIsolate ? "servers" : "backups");
  const [guildId, setGuildId] = useState("guild-1");
  const [searchQuery, setSearchQuery] = useState("");
  const [reviewQueue, setReviewQueue] = useState<MemoryEntryRecord[]>([]);
  const [archiveItems, setArchiveItems] = useState<MemoryEntryRecord[]>([]);
  const [profiles, setProfiles] = useState<ProfileCard[]>([]);
  const [policies, setPolicies] = useState<GuildMemoryPolicyRecord[]>([]);
  const [backups, setBackups] = useState<BackupsOverview | null>(null);
  const [keepLocal, setKeepLocal] = useState(false);

  const [rememberBot, setRememberBot] = useState("bot-1");
  const [rememberUser, setRememberUser] = useState("user-1");
  const [rememberText, setRememberText] = useState("");

  const [editUserId, setEditUserId] = useState("user-1");
  const [editName, setEditName] = useState("");
  const [editDialect, setEditDialect] = useState("");
  const [editTimezone, setEditTimezone] = useState("Africa/Cairo");

  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const loadData = useCallback(async () => {
    setError(null);
    try {
      if (canReview) {
        const [queue, profs] = await Promise.all([
          apiRequest<MemoryEntryRecord[]>("/api/v1/memory/review"),
          apiRequest<ProfileCard[]>("/api/v1/profiles"),
        ]);
        setReviewQueue(queue);
        setProfiles(profs);
      }
      if (canIsolate) {
        const pols = await apiRequest<GuildMemoryPolicyRecord[]>("/api/v1/servers/memory-policies");
        setPolicies(pols);
      }
      if (canBackups) {
        const bks = await apiRequest<BackupsOverview>("/api/v1/memory/backups");
        setBackups(bks);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }, [canBackups, canIsolate, canReview]);

  useEffect(() => {
    void loadData();
  }, [loadData]);

  async function handleReviewDecision(id: string, approve: boolean) {
    setError(null);
    setNotice(null);
    try {
      const action = approve ? "approve" : "reject";
      await apiRequest(`/api/v1/memory/review/${encodeURIComponent(id)}/${action}`, {
        method: "POST",
      });
      setNotice(t(locale, "savedOk"));
      await loadData();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleSearch() {
    setError(null);
    try {
      const params = new URLSearchParams({ guild_id: guildId, q: searchQuery });
      const res = await apiRequest<MemoryEntryRecord[]>(`/api/v1/memory/search?${params.toString()}`);
      setArchiveItems(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleRemember() {
    setError(null);
    setNotice(null);
    try {
      await apiRequest("/api/v1/memory/remember", {
        method: "POST",
        body: JSON.stringify({
          bot_id: rememberBot,
          guild_id: guildId,
          user_id: rememberUser,
          text: rememberText,
          pinned: false,
        }),
      });
      setRememberText("");
      setNotice(t(locale, "savedOk"));
      await handleSearch();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleSaveProfile() {
    setError(null);
    setNotice(null);
    try {
      await apiRequest(`/api/v1/profiles/${encodeURIComponent(editUserId)}`, {
        method: "PUT",
        body: JSON.stringify({
          user_id: editUserId,
          names: editName.trim() ? [editName.trim()] : [],
          nicknames: [],
          address_as: editName.trim() || null,
          dialect: editDialect.trim() || null,
          style_notes: [],
          interests: [],
          relationship_notes: null,
          avatar_description: null,
          timezone: editTimezone.trim() || null,
          updated_at_unix: 0,
        }),
      });
      setNotice(t(locale, "savedOk"));
      await loadData();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleForgetMe(userId: string) {
    setError(null);
    setNotice(null);
    try {
      await apiRequest(`/api/v1/profiles/${encodeURIComponent(userId)}/forget-me`, {
        method: "POST",
      });
      setNotice(t(locale, "savedOk"));
      await loadData();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleSetIsolation(targetGuildId: string, isolated: boolean) {
    setError(null);
    setNotice(null);
    try {
      await apiRequest(`/api/v1/servers/${encodeURIComponent(targetGuildId)}/memory-mode`, {
        method: "PUT",
        body: JSON.stringify({ isolated, keep_local: keepLocal }),
      });
      setNotice(t(locale, "savedOk"));
      await loadData();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleRunBackup() {
    setError(null);
    setNotice(null);
    try {
      await apiRequest("/api/v1/memory/backups/run", { method: "POST" });
      setNotice(t(locale, "savedOk"));
      await loadData();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleRestoreBackup(remoteId: string) {
    setError(null);
    setNotice(null);
    try {
      await apiRequest(`/api/v1/memory/backups/${encodeURIComponent(remoteId)}/restore`, {
        method: "POST",
      });
      setNotice(t(locale, "savedOk"));
      await loadData();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  return (
    <div className="stack">
      {notice && <div className="notice">{notice}</div>}
      {error && (
        <div className="notice error">
          {t(locale, "errorPrefix")} {error}
        </div>
      )}

      <div className="card row">
        {canReview && (
          <>
            <button
              type="button"
              className={`btn ${tab === "review" ? "" : "btn-secondary"}`}
              onClick={() => setTab("review")}
            >
              {t(locale, "memoryReviewTab")} ({reviewQueue.length})
            </button>
            <button
              type="button"
              className={`btn ${tab === "archive" ? "" : "btn-secondary"}`}
              onClick={() => setTab("archive")}
            >
              {t(locale, "memoryArchiveTab")}
            </button>
            <button
              type="button"
              className={`btn ${tab === "profiles" ? "" : "btn-secondary"}`}
              onClick={() => setTab("profiles")}
            >
              {t(locale, "memoryProfilesTab")}
            </button>
          </>
        )}
        {canIsolate && (
          <button
            type="button"
            className={`btn ${tab === "servers" ? "" : "btn-secondary"}`}
            onClick={() => setTab("servers")}
          >
            {t(locale, "memoryServersTab")}
          </button>
        )}
        {canBackups && (
          <button
            type="button"
            className={`btn ${tab === "backups" ? "" : "btn-secondary"}`}
            onClick={() => setTab("backups")}
          >
            {t(locale, "memoryBackupsTab")}
          </button>
        )}
      </div>

      {tab === "review" && canReview && (
        <div className="card stack">
          <h3>{t(locale, "memoryReviewTab")}</h3>
          {reviewQueue.length === 0 ? (
            <p style={{ color: "var(--muted)" }}>{t(locale, "empty")}</p>
          ) : (
            reviewQueue.map((item) => (
              <div key={item.id} className="card" style={{ background: "var(--surface-2)" }}>
                <div className="row" style={{ justifyContent: "space-between" }}>
                  <span className="badge">{item.scope}</span>
                  <small className="mono">
                    {item.source_guild_id} / {item.source_user_id}
                  </small>
                </div>
                <p>{item.text}</p>
                <div className="row">
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void handleReviewDecision(item.id, true)}
                  >
                    {t(locale, "approve")}
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => void handleReviewDecision(item.id, false)}
                  >
                    {t(locale, "reject")}
                  </button>
                </div>
              </div>
            ))
          )}
        </div>
      )}

      {tab === "archive" && canReview && (
        <div className="stack">
          <div className="card stack">
            <h3>{t(locale, "memoryArchiveTab")}</h3>
            <div className="row">
              <input
                value={guildId}
                onChange={(e) => setGuildId(e.target.value)}
                placeholder={t(locale, "guildFilter")}
              />
              <input
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder={t(locale, "memorySearchPlaceholder")}
              />
              <button type="button" className="btn" onClick={() => void handleSearch()}>
                {t(locale, "applyFilter")}
              </button>
            </div>
            {archiveItems.map((m) => (
              <div key={m.id} className="card" style={{ background: "var(--surface-2)" }}>
                <div className="row" style={{ justifyContent: "space-between" }}>
                  <span className="badge">{m.scope}</span>
                  <small className="mono">
                    {m.source_guild_id} · {m.source_user_id}
                  </small>
                </div>
                <p>{m.text}</p>
              </div>
            ))}
          </div>

          <div className="card stack">
            <h3>{t(locale, "rememberLabel")}</h3>
            <div className="row">
              <input value={rememberBot} onChange={(e) => setRememberBot(e.target.value)} />
              <input value={rememberUser} onChange={(e) => setRememberUser(e.target.value)} />
            </div>
            <input
              value={rememberText}
              onChange={(e) => setRememberText(e.target.value)}
              placeholder="..."
            />
            <button type="button" className="btn" onClick={() => void handleRemember()}>
              {t(locale, "save")}
            </button>
          </div>
        </div>
      )}

      {tab === "profiles" && canReview && (
        <div className="stack">
          <div className="card stack">
            <h3>{t(locale, "memoryProfilesTab")}</h3>
            <div className="row">
              <input value={editUserId} onChange={(e) => setEditUserId(e.target.value)} placeholder="user_id" />
              <input value={editName} onChange={(e) => setEditName(e.target.value)} placeholder="name" />
              <input value={editDialect} onChange={(e) => setEditDialect(e.target.value)} placeholder="dialect" />
              <input value={editTimezone} onChange={(e) => setEditTimezone(e.target.value)} placeholder="timezone" />
              <button type="button" className="btn" onClick={() => void handleSaveProfile()}>
                {t(locale, "save")}
              </button>
            </div>
          </div>
          {profiles.map((p) => (
            <div key={p.user_id} className="card">
              <div className="row" style={{ justifyContent: "space-between" }}>
                <strong className="mono">{p.user_id}</strong>
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={() => void handleForgetMe(p.user_id)}
                >
                  {t(locale, "forgetMeBtn")}
                </button>
              </div>
              <small>
                {p.names.join(", ")} · {p.dialect ?? "-"} · {p.timezone ?? "-"}
              </small>
            </div>
          ))}
        </div>
      )}

      {tab === "servers" && canIsolate && (
        <div className="card stack">
          <h3>{t(locale, "memoryServersTab")}</h3>
          <div className="row">
            <input value={guildId} onChange={(e) => setGuildId(e.target.value)} />
            <label className="row">
              <input
                type="checkbox"
                checked={keepLocal}
                onChange={(e) => setKeepLocal(e.target.checked)}
              />
              <span>{t(locale, "keepLocalOnIsolate")}</span>
            </label>
            <button
              type="button"
              className="btn"
              onClick={() => void handleSetIsolation(guildId, true)}
            >
              {t(locale, "isolationLocal")}
            </button>
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => void handleSetIsolation(guildId, false)}
            >
              {t(locale, "isolationShared")}
            </button>
          </div>
          {policies.map((pol) => (
            <div key={pol.guild_id} className="row" style={{ justifyContent: "space-between" }}>
              <span className="mono">{pol.guild_id}</span>
              <span className={`badge ${pol.shared_memory_enabled ? "ok" : "warn"}`}>
                {pol.shared_memory_enabled ? t(locale, "isolationShared") : t(locale, "isolationLocal")}
              </span>
            </div>
          ))}
        </div>
      )}

      {tab === "backups" && canBackups && (
        <div className="card stack">
          <div className="row" style={{ justifyContent: "space-between" }}>
            <h3 style={{ margin: 0 }}>{t(locale, "memoryBackupsTab")}</h3>
            {hasAnyScopePermission(me, "memory.archive.restore") && (
              <button type="button" className="btn" onClick={() => void handleRunBackup()}>
                {t(locale, "runBackup")}
              </button>
            )}
          </div>
          {backups?.remotes.map((r) => (
            <div key={r.remote_id} className="row" style={{ justifyContent: "space-between" }}>
              <span className="mono">
                {r.filename} ({r.size_bytes} B)
              </span>
              {hasAnyScopePermission(me, "memory.archive.restore") && (
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={() => void handleRestoreBackup(r.remote_id)}
                >
                  {t(locale, "restore")}
                </button>
              )}
            </div>
          ))}
          {backups?.runs.map((run) => (
            <div key={run.id} className="row" style={{ justifyContent: "space-between" }}>
              <span className="mono">{run.remote_id ?? "-"}</span>
              <span className={`badge ${run.status === "succeeded" ? "ok" : "danger"}`}>
                {run.status} ({run.item_count})
              </span>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
