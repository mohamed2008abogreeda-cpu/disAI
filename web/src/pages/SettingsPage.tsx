import { useEffect, useState } from "react";
import { apiRequest } from "../lib/api.ts";
import { t } from "../lib/i18n.ts";
import type { Locale, SettingHistoryRecord, SettingUiItem } from "../types.ts";

interface SettingsPageProps {
  locale: Locale;
}

export function SettingsPage({ locale }: SettingsPageProps) {
  const [items, setItems] = useState<SettingUiItem[]>([]);
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [historyKey, setHistoryKey] = useState<string | null>(null);
  const [historyRows, setHistoryRows] = useState<SettingHistoryRecord[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  async function refresh() {
    setError(null);
    try {
      const data = await apiRequest<SettingUiItem[]>("/api/v1/settings/ui");
      setItems(data);
      const next: Record<string, string> = {};
      for (const item of data) {
        next[item.definition.key] = Array.isArray(item.current_value)
          ? item.current_value.join(", ")
          : String(item.current_value);
      }
      setDrafts(next);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  useEffect(() => {
    void refresh();
  }, []);

  async function handleSave(item: SettingUiItem) {
    setError(null);
    setNotice(null);
    const key = item.definition.key;
    const raw = drafts[key] ?? "";
    let value: unknown = raw;
    switch (item.definition.value_type.kind) {
      case "bool":
        value = raw === "true";
        break;
      case "int": {
        const trimmed = raw.trim();
        const parsed = Number(trimmed);
        if (trimmed === "" || !Number.isFinite(parsed) || !Number.isInteger(parsed)) {
          setError(locale === "ar" ? "يجب إدخال رقم صحيح" : "Please enter a valid integer");
          return;
        }
        const { min, max } = item.definition.value_type;
        if (min !== null && parsed < min) {
          setError(locale === "ar" ? `القيمة أقل من الحد الأدنى (${min})` : `Value must be at least ${min}`);
          return;
        }
        if (max !== null && parsed > max) {
          setError(locale === "ar" ? `القيمة أكبر من الحد الأقصى (${max})` : `Value must be at most ${max}`);
          return;
        }
        value = parsed;
        break;
      }
      case "string_list":
        value = raw
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean);
        break;
    }
    try {
      await apiRequest(`/api/v1/settings/${encodeURIComponent(key)}`, {
        method: "PUT",
        body: { scope: { type: "global" }, value },
      });
      setNotice(t(locale, "savedOk"));
      await refresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function loadHistory(key: string) {
    setHistoryKey(key);
    try {
      const rows = await apiRequest<SettingHistoryRecord[]>(
        `/api/v1/settings/${encodeURIComponent(key)}/history`,
      );
      setHistoryRows(rows);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleRevert(key: string, historyId: string) {
    setError(null);
    setNotice(null);
    try {
      await apiRequest(`/api/v1/settings/${encodeURIComponent(key)}/revert`, {
        method: "POST",
        body: { history_id: historyId },
      });
      setNotice(t(locale, "savedOk"));
      await refresh();
      await loadHistory(key);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  const historyItem = historyKey ? items.find((it) => it.definition.key === historyKey) : null;
  const historyCanEdit = Boolean(historyItem?.can_edit);

  return (
    <div className="stack">
      {error && (
        <div className="notice error">
          {t(locale, "errorPrefix")} {error}
        </div>
      )}
      {notice && <div className="notice">{notice}</div>}

      <div className="card">
        <h2 style={{ marginTop: 0 }}>{t(locale, "navSettings")}</h2>
        <div className="stack">
          {items.map((item) => {
            const def = item.definition;
            const key = def.key;
            const val = drafts[key] ?? "";
            return (
              <div
                key={key}
                className="card"
                style={{ marginBottom: 0, background: "var(--surface-2)" }}
              >
                <div className="row" style={{ justifyContent: "space-between" }}>
                  <div>
                    <strong className="mono">{key}</strong>{" "}
                    <span className="badge">{def.level}</span>{" "}
                    <span className="badge">{item.resolved_scope ?? "default"}</span>{" "}
                    {!item.can_edit && <span className="badge warn">{t(locale, "readOnly")}</span>}
                  </div>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => void loadHistory(key)}
                  >
                    History
                  </button>
                </div>

                <div className="row" style={{ marginTop: "0.6rem" }}>
                  {def.value_type.kind === "bool" ? (
                    <select
                      value={val}
                      disabled={!item.can_edit}
                      onChange={(e) => setDrafts({ ...drafts, [key]: e.target.value })}
                    >
                      <option value="true">true</option>
                      <option value="false">false</option>
                    </select>
                  ) : def.value_type.kind === "enum" ? (
                    <select
                      value={val}
                      disabled={!item.can_edit}
                      onChange={(e) => setDrafts({ ...drafts, [key]: e.target.value })}
                    >
                      {def.value_type.options.map((opt) => (
                        <option key={opt} value={opt}>
                          {opt}
                        </option>
                      ))}
                    </select>
                  ) : def.value_type.kind === "int" ? (
                    <input
                      type="number"
                      min={def.value_type.min ?? undefined}
                      max={def.value_type.max ?? undefined}
                      value={val}
                      disabled={!item.can_edit}
                      onChange={(e) => setDrafts({ ...drafts, [key]: e.target.value })}
                    />
                  ) : (
                    <input
                      type="text"
                      value={val}
                      disabled={!item.can_edit}
                      onChange={(e) => setDrafts({ ...drafts, [key]: e.target.value })}
                    />
                  )}
                  <button
                    type="button"
                    className="btn"
                    disabled={!item.can_edit}
                    onClick={() => void handleSave(item)}
                  >
                    {t(locale, "save")}
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      </div>

      {historyKey && (
        <div className="card">
          <h3 style={{ marginTop: 0 }}>
            History: <span className="mono">{historyKey}</span>
          </h3>
          {historyRows.length === 0 ? (
            <p style={{ color: "var(--muted)" }}>{t(locale, "empty")}</p>
          ) : (
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th>Previous</th>
                    <th>New</th>
                    <th>By</th>
                    <th>Action</th>
                  </tr>
                </thead>
                <tbody>
                  {historyRows.map((h) => (
                    <tr key={h.id}>
                      <td className="mono">{h.previous_value_json ?? "default"}</td>
                      <td className="mono">{h.new_value_json ?? "default"}</td>
                      <td className="mono">{h.updated_by}</td>
                      <td>
                        <button
                          type="button"
                          className="btn btn-secondary"
                          disabled={!historyCanEdit}
                          onClick={() => void handleRevert(historyKey, h.id)}
                        >
                          {t(locale, "revert")}
                        </button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
