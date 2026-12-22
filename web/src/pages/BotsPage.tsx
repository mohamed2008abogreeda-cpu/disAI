import { useEffect, useState, type FormEvent } from "react";
import { apiRequest } from "../lib/api.ts";
import { t } from "../lib/i18n.ts";
import { hasPermission } from "../lib/permissions.ts";
import type {
  BotChainsView,
  BotSummary,
  Locale,
  MeResponse,
  ProviderStatus,
} from "../types.ts";

interface BotsPageProps {
  locale: Locale;
  me: MeResponse;
}

const SLOTS = [
  "chat",
  "gating",
  "memory_extraction",
  "vision",
  "speech_to_text",
  "text_to_speech",
  "voice_chat",
];

export function BotsPage({ locale, me }: BotsPageProps) {
  const [bots, setBots] = useState<BotSummary[]>([]);
  const [providers, setProviders] = useState<ProviderStatus[]>([]);
  const [selectedBot, setSelectedBot] = useState<string>("");
  const [chains, setChains] = useState<BotChainsView | null>(null);
  const [slot, setSlot] = useState("chat");
  const [chainDraft, setChainDraft] = useState("");
  const [newBotId, setNewBotId] = useState("");
  const [newBotName, setNewBotName] = useState("");
  const [newPersonaId, setNewPersonaId] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const canCreate = hasPermission(me, "bot.create", { type: "global" });

  async function refresh() {
    setError(null);
    try {
      const list = await apiRequest<BotSummary[]>("/api/v1/bots");
      setBots(list);
      if (!selectedBot && list.length > 0) {
        setSelectedBot(list[0].bot_id);
      }
      if (hasPermission(me, "bot.view", { type: "global" }) || hasPermission(me, "providers.manage", { type: "global" })) {
        const provs = await apiRequest<ProviderStatus[]>("/api/v1/providers");
        setProviders(provs);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  useEffect(() => {
    void refresh();
  }, []);

  useEffect(() => {
    if (!selectedBot) {
      setChains(null);
      return;
    }
    void apiRequest<BotChainsView>(`/api/v1/bots/${encodeURIComponent(selectedBot)}/chains`)
      .then((view) => {
        setChains(view);
        const list = view.slots[slot] ?? [];
        setChainDraft(list.map((c) => `${c.provider_id}:${c.model}`).join(", "));
      })
      .catch((err) => setError(err instanceof Error ? err.message : String(err)));
  }, [selectedBot, slot]);

  async function handleAction(botId: string, action: "start" | "stop" | "restart") {
    setError(null);
    setNotice(null);
    try {
      await apiRequest(`/api/v1/bots/${encodeURIComponent(botId)}/${action}`, { method: "POST" });
      setNotice(t(locale, "savedOk"));
      await refresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleCreateBot(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setNotice(null);
    try {
      await apiRequest("/api/v1/bots", {
        method: "POST",
        body: {
          bot_id: newBotId.trim(),
          display_name: newBotName.trim() || newBotId.trim(),
          auto_start: true,
          persona: {
            id: newPersonaId.trim() || `persona-${newBotId.trim()}`,
            name: newBotName.trim() || newBotId.trim(),
            description: "",
            description_enabled: true,
            personality: "",
            personality_enabled: true,
            speech_style: "",
            speech_style_enabled: true,
            pinned_dialect: null,
            tone_profile: "neutral",
            profanity_level: 0,
            greeting_message: "",
            trigger_words: [newBotName.trim() || newBotId.trim()],
            lore_enabled: true,
            lore: [],
          },
        },
      });
      setNewBotId("");
      setNewBotName("");
      setNewPersonaId("");
      setNotice(t(locale, "savedOk"));
      await refresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleSaveChain(e: FormEvent) {
    e.preventDefault();
    if (!selectedBot) return;
    setError(null);
    setNotice(null);
    const parsed = chainDraft
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean)
      .map((pair) => {
        const idx = pair.indexOf(":");
        if (idx <= 0) return { provider_id: pair, model: "default" };
        return { provider_id: pair.slice(0, idx).trim(), model: pair.slice(idx + 1).trim() };
      });
    try {
      const updated = await apiRequest<BotChainsView>(
        `/api/v1/bots/${encodeURIComponent(selectedBot)}/chains/${encodeURIComponent(slot)}`,
        { method: "PUT", body: { chain: parsed } },
      );
      setChains(updated);
      setNotice(t(locale, "savedOk"));
      await refresh();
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

      <div className="card">
        <h2 style={{ marginTop: 0 }}>{t(locale, "navBots")}</h2>
        {bots.length === 0 ? (
          <p style={{ color: "var(--muted)" }}>{t(locale, "empty")}</p>
        ) : (
          <div className="grid">
            {bots.map((bot) => {
              const canControl = hasPermission(me, "bot.control", { type: "bot", id: bot.bot_id });
              return (
                <div className="card" key={bot.bot_id} style={{ marginBottom: 0 }}>
                  <div className="row" style={{ justifyContent: "space-between" }}>
                    <strong>{bot.display_name}</strong>
                    <span className={`badge ${bot.running ? "ok" : "warn"}`}>
                      {bot.running ? t(locale, "running") : t(locale, "stopped")}
                    </span>
                  </div>
                  <div className="mono" style={{ color: "var(--muted)", margin: "0.35rem 0" }}>
                    {bot.bot_id} · v{bot.persona_version} · restarts: {bot.restarts}
                  </div>
                  <div className="row">
                    <button
                      type="button"
                      className="btn"
                      disabled={!canControl || bot.running}
                      onClick={() => void handleAction(bot.bot_id, "start")}
                    >
                      {t(locale, "start")}
                    </button>
                    <button
                      type="button"
                      className="btn btn-secondary"
                      disabled={!canControl || !bot.running}
                      onClick={() => void handleAction(bot.bot_id, "stop")}
                    >
                      {t(locale, "stop")}
                    </button>
                    <button
                      type="button"
                      className="btn btn-secondary"
                      disabled={!canControl}
                      onClick={() => void handleAction(bot.bot_id, "restart")}
                    >
                      {t(locale, "restart")}
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {canCreate && (
        <form className="card stack" onSubmit={handleCreateBot}>
          <h3 style={{ margin: 0 }}>{t(locale, "createBot")}</h3>
          <div className="row">
            <div className="field">
              <label htmlFor="bot-id">Bot ID</label>
              <input
                id="bot-id"
                type="text"
                value={newBotId}
                onChange={(e) => setNewBotId(e.target.value)}
                placeholder="bot-faris"
                required
              />
            </div>
            <div className="field">
              <label htmlFor="bot-name">Display Name</label>
              <input
                id="bot-name"
                type="text"
                value={newBotName}
                onChange={(e) => setNewBotName(e.target.value)}
                placeholder="فارس"
                required
              />
            </div>
            <div className="field">
              <label htmlFor="persona-id">Fixed Persona ID</label>
              <input
                id="persona-id"
                type="text"
                value={newPersonaId}
                onChange={(e) => setNewPersonaId(e.target.value)}
                placeholder="persona-faris"
              />
            </div>
          </div>
          <div>
            <button type="submit" className="btn">
              {t(locale, "createBot")}
            </button>
          </div>
        </form>
      )}

      {bots.length > 0 && (
        <form className="card stack" onSubmit={handleSaveChain}>
          <h3 style={{ margin: 0 }}>{t(locale, "modelChain")}</h3>
          <div className="row">
            <div className="field">
              <label htmlFor="chain-bot">Bot</label>
              <select
                id="chain-bot"
                value={selectedBot}
                onChange={(e) => setSelectedBot(e.target.value)}
              >
                {bots.map((b) => (
                  <option key={b.bot_id} value={b.bot_id}>
                    {b.display_name} ({b.bot_id})
                  </option>
                ))}
              </select>
            </div>
            <div className="field">
              <label htmlFor="chain-slot">Slot</label>
              <select id="chain-slot" value={slot} onChange={(e) => setSlot(e.target.value)}>
                {SLOTS.map((s) => (
                  <option key={s} value={s}>
                    {s}
                  </option>
                ))}
              </select>
            </div>
          </div>
          <div className="field">
            <label htmlFor="chain-targets">provider:model, provider:model</label>
            <input
              id="chain-targets"
              type="text"
              value={chainDraft}
              onChange={(e) => setChainDraft(e.target.value)}
              placeholder="groq:llama-3.3-70b, gemini:gemini-2.5-flash"
              disabled={!hasPermission(me, "bot.control", { type: "bot", id: selectedBot })}
            />
          </div>
          <div>
            <button
              type="submit"
              className="btn"
              disabled={!hasPermission(me, "bot.control", { type: "bot", id: selectedBot })}
            >
              {t(locale, "save")}
            </button>
          </div>
          {chains && (
            <div className="mono" style={{ color: "var(--muted)" }}>
              {JSON.stringify(chains.slots[slot] ?? [])}
            </div>
          )}
        </form>
      )}

      <div className="card">
        <h3 style={{ marginTop: 0 }}>{t(locale, "providers")}</h3>
        {providers.length === 0 ? (
          <p style={{ color: "var(--muted)" }}>{t(locale, "empty")}</p>
        ) : (
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>Provider</th>
                  <th>RPM</th>
                  <th>RPD</th>
                  <th>TPM</th>
                </tr>
              </thead>
              <tbody>
                {providers.map((p) => (
                  <tr key={p.id}>
                    <td className="mono">{p.id}</td>
                    <td>
                      {p.usage.rpm_used} / {p.rpm_limit}
                    </td>
                    <td>
                      {p.usage.rpd_used} / {p.rpd_limit}
                    </td>
                    <td>
                      {p.usage.tpm_used} / {p.tpm_limit}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </div>
  );
}
