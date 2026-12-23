export type Locale = "ar" | "en";
export type Theme = "dark" | "light";

export type Scope =
  | { type: "global" }
  | { type: "bot"; id: string }
  | { type: "server"; id: string }
  | { type: "user"; id: string };

export interface AccountSummary {
  id: string;
  username: string;
  discord_link: string | null;
  totp_enabled: boolean;
  is_owner: boolean;
  status: string;
  created_at_unix: number;
}

export interface SessionSummary {
  id: string;
  device_label: string;
  totp_verified: boolean;
  created_at_unix: number;
  last_seen_at_unix: number;
  expires_at_unix: number;
  revoked_at_unix: number | null;
}

export interface PermissionGrant {
  id: string;
  account_id: string;
  permission: string;
  scope: Scope;
  granted_by: string;
  created_at_unix: number;
}

export interface MeResponse {
  account: AccountSummary;
  session: SessionSummary;
  csrf_token?: string;
  totp_enrollment_required: boolean;
  grants: PermissionGrant[];
}

export interface ServiceHealth {
  service_name: string;
  state: "healthy" | "degraded" | "unhealthy" | string;
  message: string;
  version: string;
}

export interface HealthzResponse {
  status: string;
  profile: string;
  services: ServiceHealth[];
}

export interface ChainTarget {
  provider_id: string;
  model: string;
}

export interface BotSummary {
  bot_id: string;
  display_name: string;
  running: boolean;
  restarts: number;
  persona_id: string;
  persona_name: string;
  persona_version: number;
  chat_chain: ChainTarget[];
}

export interface BotChainsView {
  bot_id: string;
  slots: Record<string, ChainTarget[]>;
}

export interface KeyPoolEntryStatus {
  fingerprint: string;
  healthy: boolean;
  cooling_until_unix: number;
  auth_disabled: boolean;
  total_requests: number;
  total_successes: number;
  total_rate_limits: number;
  total_errors: number;
  last_error?: string;
}

export interface KeyPoolStatus {
  total_keys: number;
  healthy_keys: number;
  cooling_keys: number;
  disabled_keys: number;
  total_requests: number;
  total_rate_limits: number;
  entries: KeyPoolEntryStatus[];
}

export interface ProviderStatus {
  id: string;
  rpm_limit: number;
  rpd_limit: number;
  tpm_limit: number;
  usage: {
    rpm_used: number;
    rpd_used: number;
    tpm_used: number;
    cooldown_until_unix: number;
  };
  key_pool?: KeyPoolStatus;
}

export interface LoreEntry {
  id: string;
  title: string;
  keywords: string[];
  body: string;
  enabled: boolean;
  priority: number;
  is_summary: boolean;
}

export interface PersonaConfig {
  id: string;
  name: string;
  description: string;
  description_enabled: boolean;
  personality: string;
  personality_enabled: boolean;
  speech_style: string;
  speech_style_enabled: boolean;
  pinned_dialect: string | null;
  tone_profile: "neutral" | "sarcastic" | "rough" | "dictator";
  profanity_level: number;
  greeting_message: string;
  trigger_words: string[];
  lore_enabled: boolean;
  lore: LoreEntry[];
}

export interface PersonaVersion {
  version: number;
  updated_by: string;
  config: PersonaConfig;
}

export interface PersonaFieldDiff {
  field: string;
  before: string;
  after: string;
}

export interface ConversationLogRecord {
  id: string;
  bot_id: string;
  source_guild_id: string;
  channel_id: string;
  message_id: string;
  source_user_id: string;
  direction: string;
  content: string;
  is_dm: boolean;
  deleted: boolean;
  created_at_unix: number;
}

export interface AuditEventRecord {
  id: string;
  actor_id: string;
  action: string;
  target: string;
  detail_json: string;
  created_at_unix: number;
}

export type SettingType =
  | { kind: "bool" }
  | { kind: "int"; min: number | null; max: number | null }
  | { kind: "string"; min_len: number; max_len: number }
  | { kind: "enum"; options: string[] }
  | { kind: "string_list" };

export interface SettingDef {
  key: string;
  value_type: SettingType;
  default: boolean | number | string | string[];
  scopes: string[];
  permission: string;
  risk: string;
  title_i18n: string;
  help_i18n: string;
  level: "basic" | "advanced";
}

export interface SettingUiItem {
  definition: SettingDef;
  current_value: boolean | number | string | string[];
  resolved_scope: string | null;
  can_edit: boolean;
}

export interface SettingHistoryRecord {
  id: string;
  key: string;
  scope: Scope;
  previous_value_json: string | null;
  new_value_json: string | null;
  updated_by: string;
  updated_at_unix: number;
}

export interface MemoryEntryRecord {
  id: string;
  scope: "shared" | "guild_local" | string;
  bot_id: string;
  kind: string;
  text: string;
  normalized_text: string;
  search_tokens: string;
  pinned: boolean;
  source_guild_id: string;
  source_user_id: string;
  review_status: "pending" | "approved" | "rejected" | string;
  last_recalled_at_unix: number | null;
  created_at_unix: number;
}

export interface ProfileCard {
  user_id: string;
  names: string[];
  nicknames: string[];
  address_as: string | null;
  dialect: string | null;
  style_notes: string[];
  interests: string[];
  relationship_notes: string | null;
  avatar_description: string | null;
  timezone: string | null;
  updated_at_unix: number;
}

export interface GuildMemoryPolicyRecord {
  guild_id: string;
  shared_memory_enabled: boolean;
  updated_by: string;
  updated_at_unix: number;
}

export interface BackupRunRecord {
  id: string;
  remote_id: string | null;
  status: string;
  item_count: number;
  purged_users_json: string;
  error_message: string | null;
  created_at_unix: number;
}

export interface BackupRemoteMeta {
  remote_id: string;
  filename: string;
  size_bytes: number;
  created_at_unix: number;
}

export interface BackupPurgeQueueRecord {
  id: string;
  user_id: string;
  requested_at_unix: number;
  processed_at_unix: number | null;
}

export interface BackupsOverview {
  runs: BackupRunRecord[];
  remotes: BackupRemoteMeta[];
  pending_purges: BackupPurgeQueueRecord[];
}
