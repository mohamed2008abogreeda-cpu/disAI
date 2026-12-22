import { useEffect, useState, type FormEvent } from "react";
import { apiRequest } from "../lib/api.ts";
import { t } from "../lib/i18n.ts";
import { hasPermission } from "../lib/permissions.ts";
import type {
  BotSummary,
  Locale,
  MeResponse,
  PersonaConfig,
  PersonaFieldDiff,
  PersonaVersion,
} from "../types.ts";

interface PersonasPageProps {
  locale: Locale;
  me: MeResponse;
}

export function PersonasPage({ locale, me }: PersonasPageProps) {
  const [bots, setBots] = useState<BotSummary[]>([]);
  const [botId, setBotId] = useState("");
  const [draft, setDraft] = useState<PersonaConfig | null>(null);
  const [versions, setVersions] = useState<PersonaVersion[]>([]);
  const [diffFrom, setDiffFrom] = useState(1);
  const [diffTo, setDiffTo] = useState(1);
  const [diffs, setDiffs] = useState<PersonaFieldDiff[]>([]);
  const [guildId, setGuildId] = useState("");
  const [channelId, setChannelId] = useState("");
  const [sendContent, setSendContent] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    void apiRequest<BotSummary[]>("/api/v1/bots")
      .then((list) => {
        setBots(list);
        if (list.length > 0) setBotId(list[0].bot_id);
      })
      .catch((err) => setError(err instanceof Error ? err.message : String(err)));
  }, []);

  async function loadBotPersona(id: string) {
    if (!id) return;
    setError(null);
    try {
      const [current, history] = await Promise.all([
        apiRequest<PersonaVersion>(`/api/v1/bots/${encodeURIComponent(id)}/persona`),
        apiRequest<PersonaVersion[]>(`/api/v1/bots/${encodeURIComponent(id)}/persona/versions`),
      ]);
      setDraft(current.config);
      setVersions(history);
      setDiffFrom(history[0]?.version ?? 1);
      setDiffTo(current.version);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  useEffect(() => {
    void loadBotPersona(botId);
  }, [botId]);

  const canEdit = hasPermission(me, "persona.edit", { type: "bot", id: botId });
  const canRestore = hasPermission(me, "persona.restore", { type: "bot", id: botId });
  const canSend = hasPermission(me, "send_as_bot", { type: "bot", id: botId });

  async function handleSave(e: FormEvent) {
    e.preventDefault();
    if (!draft || !botId) return;
    setError(null);
    setNotice(null);
    try {
      await apiRequest(`/api/v1/bots/${encodeURIComponent(botId)}/persona`, {
        method: "PUT",
        body: draft,
      });
      setNotice(t(locale, "savedOk"));
      await loadBotPersona(botId);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleDiff() {
    if (!botId) return;
    setError(null);
    try {
      const res = await apiRequest<PersonaFieldDiff[]>(
        `/api/v1/bots/${encodeURIComponent(botId)}/persona/diff?from=${diffFrom}&to=${diffTo}`,
      );
      setDiffs(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleRestore(version: number) {
    if (!botId) return;
    setError(null);
    setNotice(null);
    try {
      await apiRequest(`/api/v1/bots/${encodeURIComponent(botId)}/persona/restore`, {
        method: "POST",
        body: { version },
      });
      setNotice(t(locale, "savedOk"));
      await loadBotPersona(botId);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleSendAsBot(e: FormEvent) {
    e.preventDefault();
    if (!botId) return;
    setError(null);
    setNotice(null);
    try {
      await apiRequest(`/api/v1/bots/${encodeURIComponent(botId)}/send-as-bot`, {
        method: "POST",
        body: { guild_id: guildId.trim(), channel_id: channelId.trim(), content: sendContent },
      });
      setSendContent("");
      setNotice(t(locale, "savedOk"));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  return (
    <div className="stack">
      <div className="notice warn">{t(locale, "hardRulesNotice")}</div>
      {error && (
        <div className="notice error">
          {t(locale, "errorPrefix")} {error}
        </div>
      )}
      {notice && <div className="notice">{notice}</div>}

      <div className="card">
        <div className="field" style={{ maxWidth: 320 }}>
          <label htmlFor="persona-bot">Bot</label>
          <select id="persona-bot" value={botId} onChange={(e) => setBotId(e.target.value)}>
            {bots.map((b) => (
              <option key={b.bot_id} value={b.bot_id}>
                {b.display_name} ({b.bot_id})
              </option>
            ))}
          </select>
        </div>
      </div>

      {draft && (
        <form className="card stack" onSubmit={handleSave}>
          <div className="row" style={{ justifyContent: "space-between" }}>
            <h3 style={{ margin: 0 }}>{draft.name}</h3>
            <span className="badge mono">{draft.id}</span>
          </div>

          <div className="row">
            <div className="field">
              <label htmlFor="p-name">Name</label>
              <input
                id="p-name"
                type="text"
                value={draft.name}
                disabled={!canEdit}
                onChange={(e) => setDraft({ ...draft, name: e.target.value })}
              />
            </div>
            <div className="field">
              <label htmlFor="p-tone">Tone</label>
              <select
                id="p-tone"
                value={draft.tone_profile}
                disabled={!canEdit}
                onChange={(e) =>
                  setDraft({
                    ...draft,
                    tone_profile: e.target.value as PersonaConfig["tone_profile"],
                  })
                }
              >
                <option value="neutral">neutral</option>
                <option value="sarcastic">sarcastic</option>
                <option value="rough">rough</option>
                <option value="dictator">dictator</option>
              </select>
            </div>
            <div className="field">
              <label htmlFor="p-profanity">Profanity (0–3)</label>
              <input
                id="p-profanity"
                type="number"
                min={0}
                max={3}
                value={draft.profanity_level}
                disabled={!canEdit}
                onChange={(e) => setDraft({ ...draft, profanity_level: Number(e.target.value) })}
              />
            </div>
            <div className="field">
              <label htmlFor="p-dialect">Dialect</label>
              <select
                id="p-dialect"
                value={draft.pinned_dialect ?? ""}
                disabled={!canEdit}
                onChange={(e) =>
                  setDraft({ ...draft, pinned_dialect: e.target.value || null })
                }
              >
                <option value="">auto</option>
                <option value="egyptian">egyptian</option>
                <option value="iraqi">iraqi</option>
                <option value="gulf">gulf</option>
                <option value="levantine">levantine</option>
                <option value="maghrebi">maghrebi</option>
                <option value="arabizi">arabizi</option>
                <option value="msa">msa</option>
              </select>
            </div>
          </div>

          <div className="field">
            <label>
              <input
                type="checkbox"
                checked={draft.description_enabled}
                disabled={!canEdit}
                onChange={(e) => setDraft({ ...draft, description_enabled: e.target.checked })}
              />{" "}
              Description
            </label>
            <textarea
              value={draft.description}
              disabled={!canEdit}
              onChange={(e) => setDraft({ ...draft, description: e.target.value })}
            />
          </div>

          <div className="field">
            <label>
              <input
                type="checkbox"
                checked={draft.personality_enabled}
                disabled={!canEdit}
                onChange={(e) => setDraft({ ...draft, personality_enabled: e.target.checked })}
              />{" "}
              Personality
            </label>
            <textarea
              value={draft.personality}
              disabled={!canEdit}
              onChange={(e) => setDraft({ ...draft, personality: e.target.value })}
            />
          </div>

          <div className="field">
            <label>
              <input
                type="checkbox"
                checked={draft.speech_style_enabled}
                disabled={!canEdit}
                onChange={(e) => setDraft({ ...draft, speech_style_enabled: e.target.checked })}
              />{" "}
              Speech Style
            </label>
            <textarea
              value={draft.speech_style}
              disabled={!canEdit}
              onChange={(e) => setDraft({ ...draft, speech_style: e.target.value })}
            />
          </div>

          <div>
            <button type="submit" className="btn" disabled={!canEdit}>
              {t(locale, "save")}
            </button>
          </div>
        </form>
      )}

      {versions.length > 0 && (
        <div className="card stack">
          <h3 style={{ margin: 0 }}>{t(locale, "versions")}</h3>
          <div className="row">
            <select value={diffFrom} onChange={(e) => setDiffFrom(Number(e.target.value))}>
              {versions.map((v) => (
                <option key={v.version} value={v.version}>
                  v{v.version} ({v.updated_by})
                </option>
              ))}
            </select>
            <select value={diffTo} onChange={(e) => setDiffTo(Number(e.target.value))}>
              {versions.map((v) => (
                <option key={v.version} value={v.version}>
                  v{v.version} ({v.updated_by})
                </option>
              ))}
            </select>
            <button type="button" className="btn btn-secondary" onClick={() => void handleDiff()}>
              {t(locale, "diff")}
            </button>
          </div>

          {diffs.length > 0 && (
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th>Field</th>
                    <th>Before</th>
                    <th>After</th>
                  </tr>
                </thead>
                <tbody>
                  {diffs.map((d) => (
                    <tr key={d.field}>
                      <td className="mono">{d.field}</td>
                      <td>{d.before}</td>
                      <td>{d.after}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}

          <div className="row">
            {versions.map((v) => (
              <button
                key={v.version}
                type="button"
                className="btn btn-secondary"
                disabled={!canRestore}
                onClick={() => void handleRestore(v.version)}
              >
                {t(locale, "restore")} v{v.version}
              </button>
            ))}
          </div>
        </div>
      )}

      {botId && (
        <form className="card stack" onSubmit={handleSendAsBot}>
          <h3 style={{ margin: 0 }}>{t(locale, "sendAsBot")}</h3>
          <div className="notice">{t(locale, "sendAuditNotice")}</div>
          <div className="row">
            <div className="field">
              <label htmlFor="send-guild">{t(locale, "guildFilter")}</label>
              <input
                id="send-guild"
                type="text"
                value={guildId}
                disabled={!canSend}
                onChange={(e) => setGuildId(e.target.value)}
                required
              />
            </div>
            <div className="field">
              <label htmlFor="send-channel">{t(locale, "channelFilter")}</label>
              <input
                id="send-channel"
                type="text"
                value={channelId}
                disabled={!canSend}
                onChange={(e) => setChannelId(e.target.value)}
                required
              />
            </div>
          </div>
          <div className="field">
            <textarea
              value={sendContent}
              disabled={!canSend}
              onChange={(e) => setSendContent(e.target.value)}
              required
            />
          </div>
          <div>
            <button type="submit" className="btn" disabled={!canSend}>
              {t(locale, "sendAsBot")}
            </button>
          </div>
        </form>
      )}
    </div>
  );
}
