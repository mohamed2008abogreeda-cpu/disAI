#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Typed settings registry, hierarchical resolution, validation, change history,
//! and live-reload notifications (PRD section 7.13).

use async_trait::async_trait;
use core_types::{RiskLevel, Scope, ScopeKind, ServiceDescriptor, ServiceHealth, ServiceState};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use service_api::{
    GetSettingReq, GetSettingRes, HealthBackend, ServiceError, SetSettingReq, SetSettingRes,
    SettingMeta, SettingsBackend,
};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use storage::{
    AuditEventRecord, SettingHistoryRecord, SettingValueRecord, StorageError, StoragePort,
};
use thiserror::Error;
use tokio::sync::watch;
use uuid::Uuid;

/// Static module descriptor for the settings service.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "settings",
    summary: "Typed settings registry, hierarchical scope resolution, and live reload",
    settings_group: "ops",
};

/// Errors produced by setting registration, validation, and resolution.
#[derive(Debug, Error)]
pub enum SettingsError {
    #[error("setting '{0}' is already registered")]
    DuplicateKey(String),

    #[error("unknown setting '{0}'")]
    UnknownKey(String),

    #[error("scope '{scope}' is not permitted for setting '{key}'")]
    DisallowedScope { key: String, scope: ScopeKind },

    #[error("invalid value for '{key}': {reason}")]
    Validation { key: String, reason: String },

    #[error("default value for '{key}' failed validation: {reason}")]
    InvalidDefault { key: String, reason: String },

    #[error("internal lock poisoned")]
    LockPoisoned,

    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
}

impl From<SettingsError> for ServiceError {
    fn from(err: SettingsError) -> Self {
        match err {
            SettingsError::UnknownKey(k) => Self::NotFound(k),
            SettingsError::DuplicateKey(_)
            | SettingsError::DisallowedScope { .. }
            | SettingsError::Validation { .. }
            | SettingsError::InvalidDefault { .. } => Self::InvalidArgument(err.to_string()),
            SettingsError::LockPoisoned | SettingsError::Storage(_) => {
                Self::Internal(err.to_string())
            }
        }
    }
}

/// UI complexity level for a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingLevel {
    Basic,
    Advanced,
}

impl SettingLevel {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Basic => "basic",
            Self::Advanced => "advanced",
        }
    }
}

/// Declared type and constraints of a setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SettingType {
    Bool,
    Int { min: Option<i64>, max: Option<i64> },
    String { min_len: usize, max_len: usize },
    Enum { options: Vec<String> },
    StringList,
}

impl SettingType {
    #[must_use]
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Int { .. } => "int",
            Self::String { .. } => "string",
            Self::Enum { .. } => "enum",
            Self::StringList => "string_list",
        }
    }
}

/// Typed runtime value stored in the settings registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SettingValue {
    Bool(bool),
    Int(i64),
    String(String),
    StringList(Vec<String>),
}

impl SettingValue {
    /// Serializes this value to canonical JSON.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Parses a JSON string according to the expected [`SettingType`].
    pub fn from_json_for_type(raw: &str, ty: &SettingType) -> Result<Self, String> {
        match ty {
            SettingType::Bool => serde_json::from_str::<bool>(raw)
                .map(Self::Bool)
                .map_err(|e| format!("expected boolean JSON: {e}")),
            SettingType::Int { .. } => serde_json::from_str::<i64>(raw)
                .map(Self::Int)
                .map_err(|e| format!("expected integer JSON: {e}")),
            SettingType::String { .. } | SettingType::Enum { .. } => {
                serde_json::from_str::<String>(raw)
                    .map(Self::String)
                    .map_err(|e| format!("expected string JSON: {e}"))
            }
            SettingType::StringList => serde_json::from_str::<Vec<String>>(raw)
                .map(Self::StringList)
                .map_err(|e| format!("expected string array JSON: {e}")),
        }
    }
}

/// Schema definition for one setting (PRD section 7.13).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingDef {
    pub key: String,
    pub value_type: SettingType,
    pub default: SettingValue,
    pub scopes: Vec<ScopeKind>,
    pub permission: String,
    pub risk: RiskLevel,
    pub title_i18n: String,
    pub help_i18n: String,
    pub level: SettingLevel,
}

/// Lookup context used when resolving a setting value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingLookup {
    pub user_id: Option<String>,
    pub server_id: Option<String>,
    pub bot_id: Option<String>,
}

/// Outcome of resolving a setting key in a [`SettingLookup`] context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSetting {
    pub key: String,
    pub value: SettingValue,
    /// `None` when the default value from [`SettingDef`] was used.
    pub resolved_scope: Option<ScopeKind>,
}

/// Immutable audit record of a single setting mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingChangeRecord {
    pub id: Uuid,
    pub key: String,
    pub scope: Scope,
    pub previous_value: Option<SettingValue>,
    pub new_value: Option<SettingValue>,
    pub updated_by: String,
    pub updated_at: Timestamp,
}

/// Consistent read-only snapshot broadcast over the live-reload watch channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSnapshot {
    pub revision: u64,
    definitions: HashMap<String, SettingDef>,
    overrides: HashMap<(String, Scope), SettingValue>,
}

impl SettingsSnapshot {
    /// Resolves `key` using the strict PRD 7.13 precedence:
    /// `user -> server -> bot -> global -> default`.
    pub fn resolve(
        &self,
        key: &str,
        lookup: &SettingLookup,
    ) -> Result<ResolvedSetting, SettingsError> {
        let def = self
            .definitions
            .get(key)
            .ok_or_else(|| SettingsError::UnknownKey(key.to_owned()))?;

        let candidates: [(ScopeKind, Option<Scope>); 4] = [
            (
                ScopeKind::User,
                lookup.user_id.as_ref().map(|id| Scope::User(id.clone())),
            ),
            (
                ScopeKind::Server,
                lookup
                    .server_id
                    .as_ref()
                    .map(|id| Scope::Server(id.clone())),
            ),
            (
                ScopeKind::Bot,
                lookup.bot_id.as_ref().map(|id| Scope::Bot(id.clone())),
            ),
            (ScopeKind::Global, Some(Scope::Global)),
        ];

        for (kind, maybe_scope) in candidates {
            if !def.scopes.contains(&kind) {
                continue;
            }
            if let Some(scope) = maybe_scope {
                if let Some(val) = self.overrides.get(&(key.to_owned(), scope)) {
                    return Ok(ResolvedSetting {
                        key: key.to_owned(),
                        value: val.clone(),
                        resolved_scope: Some(kind),
                    });
                }
            }
        }

        Ok(ResolvedSetting {
            key: key.to_owned(),
            value: def.default.clone(),
            resolved_scope: None,
        })
    }

    /// Lists definitions matching `prefix`, sorted lexicographically by key.
    #[must_use]
    pub fn list_definitions(&self, prefix: &str) -> Vec<&SettingDef> {
        let mut defs: Vec<&SettingDef> = self
            .definitions
            .values()
            .filter(|def| def.key.starts_with(prefix))
            .collect();
        defs.sort_by(|a, b| a.key.cmp(&b.key));
        defs
    }
}

/// Thread-safe settings registry supporting schema validation, history, and live reload.
pub struct SettingsRegistry {
    state: RwLock<RegistryInner>,
    tx: watch::Sender<SettingsSnapshot>,
}

struct RegistryInner {
    revision: u64,
    definitions: HashMap<String, SettingDef>,
    overrides: HashMap<(String, Scope), SettingValue>,
    history: Vec<SettingChangeRecord>,
}

impl SettingsRegistry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        let initial = SettingsSnapshot {
            revision: 0,
            definitions: HashMap::new(),
            overrides: HashMap::new(),
        };
        let (tx, _rx) = watch::channel(initial);
        Self {
            state: RwLock::new(RegistryInner {
                revision: 0,
                definitions: HashMap::new(),
                overrides: HashMap::new(),
                history: Vec::new(),
            }),
            tx,
        }
    }

    /// Creates a registry pre-populated with the core PRD default settings.
    pub fn with_core_defaults() -> Result<Self, SettingsError> {
        let registry = Self::new();
        for def in core_setting_definitions() {
            registry.register(def)?;
        }
        Ok(registry)
    }

    /// Registers a new setting definition after validating its default value.
    pub fn register(&self, def: SettingDef) -> Result<(), SettingsError> {
        validate_value(&def.key, &def.value_type, &def.default).map_err(|err| {
            SettingsError::InvalidDefault {
                key: def.key.clone(),
                reason: err,
            }
        })?;

        let mut guard = self
            .state
            .write()
            .map_err(|_| SettingsError::LockPoisoned)?;

        if guard.definitions.contains_key(&def.key) {
            return Err(SettingsError::DuplicateKey(def.key));
        }

        guard.definitions.insert(def.key.clone(), def);
        guard.revision += 1;
        let snapshot = build_snapshot(&guard);
        drop(guard);

        let _ = self.tx.send(snapshot);
        Ok(())
    }

    /// Updates a setting at `scope`, validates constraints, appends history, and notifies watchers.
    pub fn set(
        &self,
        key: &str,
        scope: Scope,
        value: SettingValue,
        updated_by: impl Into<String>,
    ) -> Result<SettingChangeRecord, SettingsError> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| SettingsError::LockPoisoned)?;

        let def = guard
            .definitions
            .get(key)
            .ok_or_else(|| SettingsError::UnknownKey(key.to_owned()))?
            .clone();

        if !def.scopes.contains(&scope.kind()) {
            return Err(SettingsError::DisallowedScope {
                key: key.to_owned(),
                scope: scope.kind(),
            });
        }

        validate_value(key, &def.value_type, &value).map_err(|reason| {
            SettingsError::Validation {
                key: key.to_owned(),
                reason,
            }
        })?;

        let map_key = (key.to_owned(), scope.clone());
        let previous_value = guard.overrides.insert(map_key, value.clone());
        let record = SettingChangeRecord {
            id: Uuid::new_v4(),
            key: key.to_owned(),
            scope,
            previous_value,
            new_value: Some(value),
            updated_by: updated_by.into(),
            updated_at: Timestamp::now(),
        };
        guard.history.push(record.clone());
        guard.revision += 1;
        let snapshot = build_snapshot(&guard);
        drop(guard);

        let _ = self.tx.send(snapshot);
        Ok(record)
    }

    /// Removes an override at `scope`, reverting to parent scope or default, and notifies watchers.
    pub fn reset(
        &self,
        key: &str,
        scope: Scope,
        updated_by: impl Into<String>,
    ) -> Result<Option<SettingChangeRecord>, SettingsError> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| SettingsError::LockPoisoned)?;

        if !guard.definitions.contains_key(key) {
            return Err(SettingsError::UnknownKey(key.to_owned()));
        }

        let map_key = (key.to_owned(), scope.clone());
        let Some(previous) = guard.overrides.remove(&map_key) else {
            return Ok(None);
        };

        let record = SettingChangeRecord {
            id: Uuid::new_v4(),
            key: key.to_owned(),
            scope,
            previous_value: Some(previous),
            new_value: None,
            updated_by: updated_by.into(),
            updated_at: Timestamp::now(),
        };
        guard.history.push(record.clone());
        guard.revision += 1;
        let snapshot = build_snapshot(&guard);
        drop(guard);

        let _ = self.tx.send(snapshot);
        Ok(Some(record))
    }

    /// Resolves a setting in the given lookup context.
    pub fn resolve(
        &self,
        key: &str,
        lookup: &SettingLookup,
    ) -> Result<ResolvedSetting, SettingsError> {
        let guard = self.state.read().map_err(|_| SettingsError::LockPoisoned)?;
        build_snapshot(&guard).resolve(key, lookup)
    }

    /// Returns a live-reload watch receiver for setting snapshots.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<SettingsSnapshot> {
        self.tx.subscribe()
    }

    /// Returns the change history, optionally filtered by setting key.
    pub fn history(
        &self,
        key_filter: Option<&str>,
    ) -> Result<Vec<SettingChangeRecord>, SettingsError> {
        let guard = self.state.read().map_err(|_| SettingsError::LockPoisoned)?;
        let records = guard
            .history
            .iter()
            .filter(|rec| key_filter.is_none_or(|k| rec.key == k))
            .cloned()
            .collect();
        Ok(records)
    }

    /// Returns definitions matching `prefix`, sorted by key.
    pub fn list_definitions(&self, prefix: &str) -> Result<Vec<SettingDef>, SettingsError> {
        let guard = self.state.read().map_err(|_| SettingsError::LockPoisoned)?;
        let mut defs: Vec<SettingDef> = guard
            .definitions
            .values()
            .filter(|def| def.key.starts_with(prefix))
            .cloned()
            .collect();
        defs.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(defs)
    }

    /// Returns a single setting definition by exact key, if registered.
    pub fn get_definition(&self, key: &str) -> Result<Option<SettingDef>, SettingsError> {
        let guard = self.state.read().map_err(|_| SettingsError::LockPoisoned)?;
        Ok(guard.definitions.get(key).cloned())
    }

    /// Loads persisted overrides from `storage` into memory without writing audit events.
    pub async fn hydrate_from_storage(
        &self,
        storage: &dyn StoragePort,
    ) -> Result<usize, SettingsError> {
        let values = storage.list_setting_values().await?;
        let mut loaded = 0usize;
        let mut guard = self
            .state
            .write()
            .map_err(|_| SettingsError::LockPoisoned)?;

        for row in values {
            let Some(def) = guard.definitions.get(&row.key) else {
                continue;
            };
            if !def.scopes.contains(&row.scope.kind()) {
                continue;
            }
            if let Ok(parsed) = SettingValue::from_json_for_type(&row.value_json, &def.value_type) {
                if validate_value(&row.key, &def.value_type, &parsed).is_ok() {
                    guard.overrides.insert((row.key, row.scope), parsed);
                    loaded += 1;
                }
            }
        }

        if loaded > 0 {
            guard.revision += 1;
            let snapshot = build_snapshot(&guard);
            drop(guard);
            let _ = self.tx.send(snapshot);
        }
        Ok(loaded)
    }

    /// Updates a setting, persists its value and history, broadcasts live reload, and audits it.
    pub async fn set_persisted(
        &self,
        storage: &dyn StoragePort,
        key: &str,
        scope: Scope,
        value: SettingValue,
        updated_by: impl Into<String>,
    ) -> Result<SettingChangeRecord, SettingsError> {
        let actor = updated_by.into();
        let record = self.set(key, scope.clone(), value, actor.clone())?;

        let prev_json = record
            .previous_value
            .as_ref()
            .map(SettingValue::to_json)
            .transpose()
            .map_err(|e| SettingsError::Validation {
                key: key.to_owned(),
                reason: e.to_string(),
            })?;
        let new_json = record
            .new_value
            .as_ref()
            .map(SettingValue::to_json)
            .transpose()
            .map_err(|e| SettingsError::Validation {
                key: key.to_owned(),
                reason: e.to_string(),
            })?;

        let now = record.updated_at.as_second();
        if let Some(ref val_json) = new_json {
            storage
                .upsert_setting_value(&SettingValueRecord {
                    key: key.to_owned(),
                    scope: scope.clone(),
                    value_json: val_json.clone(),
                    updated_by: actor.clone(),
                    updated_at_unix: now,
                })
                .await?;
        }
        storage
            .insert_setting_history(&SettingHistoryRecord {
                id: record.id.to_string(),
                key: key.to_owned(),
                scope: scope.clone(),
                previous_value_json: prev_json.clone(),
                new_value_json: new_json.clone(),
                updated_by: actor.clone(),
                updated_at_unix: now,
            })
            .await?;

        let detail = serde_json::json!({
            "scope": scope,
            "previous": prev_json,
            "new": new_json,
        })
        .to_string();
        storage
            .append_audit_event(&AuditEventRecord {
                id: Uuid::new_v4().to_string(),
                actor_id: actor,
                action: "settings.update".to_owned(),
                target: key.to_owned(),
                detail_json: detail,
                created_at_unix: now,
            })
            .await?;

        Ok(record)
    }

    /// Clears a scoped override, persists deletion and history, and writes an audit event.
    pub async fn reset_persisted(
        &self,
        storage: &dyn StoragePort,
        key: &str,
        scope: Scope,
        updated_by: impl Into<String>,
    ) -> Result<Option<SettingChangeRecord>, SettingsError> {
        let actor = updated_by.into();
        let Some(record) = self.reset(key, scope.clone(), actor.clone())? else {
            return Ok(None);
        };
        let prev_json = record
            .previous_value
            .as_ref()
            .map(SettingValue::to_json)
            .transpose()
            .map_err(|e| SettingsError::Validation {
                key: key.to_owned(),
                reason: e.to_string(),
            })?;
        let now = record.updated_at.as_second();
        storage.delete_setting_value(key, &scope).await?;
        storage
            .insert_setting_history(&SettingHistoryRecord {
                id: record.id.to_string(),
                key: key.to_owned(),
                scope: scope.clone(),
                previous_value_json: prev_json.clone(),
                new_value_json: None,
                updated_by: actor.clone(),
                updated_at_unix: now,
            })
            .await?;
        let detail = serde_json::json!({
            "scope": scope,
            "previous": prev_json,
            "new": serde_json::Value::Null,
        })
        .to_string();
        storage
            .append_audit_event(&AuditEventRecord {
                id: Uuid::new_v4().to_string(),
                actor_id: actor,
                action: "settings.revert".to_owned(),
                target: key.to_owned(),
                detail_json: detail,
                created_at_unix: now,
            })
            .await?;
        Ok(Some(record))
    }
}

impl Default for SettingsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn build_snapshot(inner: &RegistryInner) -> SettingsSnapshot {
    SettingsSnapshot {
        revision: inner.revision,
        definitions: inner.definitions.clone(),
        overrides: inner.overrides.clone(),
    }
}

fn validate_value(_key: &str, ty: &SettingType, value: &SettingValue) -> Result<(), String> {
    match (ty, value) {
        (SettingType::Bool, SettingValue::Bool(_)) => Ok(()),
        (SettingType::Int { min, max }, SettingValue::Int(v)) => {
            if let Some(lo) = min {
                if v < lo {
                    return Err(format!("value {v} is below minimum {lo}"));
                }
            }
            if let Some(hi) = max {
                if v > hi {
                    return Err(format!("value {v} exceeds maximum {hi}"));
                }
            }
            Ok(())
        }
        (SettingType::String { min_len, max_len }, SettingValue::String(s)) => {
            let len = s.chars().count();
            if len < *min_len || len > *max_len {
                return Err(format!(
                    "string length {len} must be within {min_len}..={max_len}"
                ));
            }
            Ok(())
        }
        (SettingType::Enum { options }, SettingValue::String(s)) => {
            if options.iter().any(|opt| opt == s) {
                Ok(())
            } else {
                Err(format!(
                    "'{s}' is not one of the allowed options: {}",
                    options.join(", ")
                ))
            }
        }
        (SettingType::StringList, SettingValue::StringList(_)) => Ok(()),
        _ => Err(format!("value does not match type {}", ty.kind_name())),
    }
}

/// Service wrapper exposing [`SettingsRegistry`] via [`SettingsBackend`].
#[derive(Clone)]
pub struct SettingsService {
    registry: Arc<SettingsRegistry>,
}

impl SettingsService {
    /// Creates a new service wrapping `registry`.
    #[must_use]
    pub fn new(registry: Arc<SettingsRegistry>) -> Self {
        Self { registry }
    }

    /// Returns a reference to the underlying registry.
    #[must_use]
    pub fn registry(&self) -> &Arc<SettingsRegistry> {
        &self.registry
    }
}

#[async_trait]
impl HealthBackend for SettingsService {
    async fn health_check(&self, _caller: &str) -> Result<ServiceHealth, ServiceError> {
        Ok(ServiceHealth {
            service_name: DESCRIPTOR.name.to_owned(),
            state: ServiceState::Healthy,
            message: "settings registry active".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        })
    }
}

#[async_trait]
impl SettingsBackend for SettingsService {
    async fn get_setting(&self, req: GetSettingReq) -> Result<GetSettingRes, ServiceError> {
        let resolved = self
            .registry
            .resolve(
                &req.key,
                &SettingLookup {
                    user_id: req.user_id,
                    server_id: req.server_id,
                    bot_id: req.bot_id,
                },
            )
            .map_err(ServiceError::from)?;

        let value_json = resolved
            .value
            .to_json()
            .map_err(|e| ServiceError::Internal(e.to_string()))?;

        Ok(GetSettingRes {
            key: resolved.key,
            value_json,
            resolved_scope: resolved.resolved_scope,
        })
    }

    async fn set_setting(&self, req: SetSettingReq) -> Result<SetSettingRes, ServiceError> {
        let defs = self
            .registry
            .list_definitions(&req.key)
            .map_err(ServiceError::from)?;
        let def = defs
            .into_iter()
            .find(|d| d.key == req.key)
            .ok_or_else(|| ServiceError::NotFound(req.key.clone()))?;

        let value = SettingValue::from_json_for_type(&req.value_json, &def.value_type)
            .map_err(ServiceError::InvalidArgument)?;

        self.registry
            .set(&req.key, req.scope, value.clone(), req.updated_by)
            .map_err(ServiceError::from)?;

        let canonical = value
            .to_json()
            .map_err(|e| ServiceError::Internal(e.to_string()))?;

        Ok(SetSettingRes {
            updated: true,
            value_json: canonical,
        })
    }

    async fn list_settings(&self, prefix: &str) -> Result<Vec<SettingMeta>, ServiceError> {
        let defs = self
            .registry
            .list_definitions(prefix)
            .map_err(ServiceError::from)?;
        defs.into_iter()
            .map(|def| {
                let default_json = def
                    .default
                    .to_json()
                    .map_err(|e| ServiceError::Internal(e.to_string()))?;
                Ok(SettingMeta {
                    key: def.key,
                    value_type: def.value_type.kind_name().to_owned(),
                    default_json,
                    level: def.level.as_str().to_owned(),
                    risk: def.risk.as_str().to_owned(),
                    title_i18n: def.title_i18n,
                    help_i18n: def.help_i18n,
                })
            })
            .collect()
    }
}

/// Core settings required by PRD sections 4.1 and 7.13.
#[must_use]
pub fn core_setting_definitions() -> Vec<SettingDef> {
    vec![
        SettingDef {
            key: "ops.profile".to_owned(),
            value_type: SettingType::Enum {
                options: vec!["lite".to_owned(), "full".to_owned()],
            },
            default: SettingValue::String("lite".to_owned()),
            scopes: vec![ScopeKind::Global],
            permission: "settings.edit:ops".to_owned(),
            risk: RiskLevel::Sensitive,
            title_i18n: "settings.ops.profile.title".to_owned(),
            help_i18n: "settings.ops.profile.help".to_owned(),
            level: SettingLevel::Basic,
        },
        SettingDef {
            key: "ops.renewal_reminder".to_owned(),
            value_type: SettingType::Bool,
            default: SettingValue::Bool(true),
            scopes: vec![ScopeKind::Global],
            permission: "settings.edit:ops".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.ops.renewal_reminder.title".to_owned(),
            help_i18n: "settings.ops.renewal_reminder.help".to_owned(),
            level: SettingLevel::Basic,
        },
        SettingDef {
            key: "logs.retention_days".to_owned(),
            value_type: SettingType::Int {
                min: Some(1),
                max: Some(90),
            },
            default: SettingValue::Int(30),
            scopes: vec![ScopeKind::Global, ScopeKind::Server],
            permission: "server.retention.edit".to_owned(),
            risk: RiskLevel::Sensitive,
            title_i18n: "settings.logs.retention_days.title".to_owned(),
            help_i18n: "settings.logs.retention_days.help".to_owned(),
            level: SettingLevel::Basic,
        },
        SettingDef {
            key: "memory.shared_enabled".to_owned(),
            value_type: SettingType::Bool,
            default: SettingValue::Bool(true),
            scopes: vec![ScopeKind::Global, ScopeKind::Server],
            permission: "settings.edit:memory".to_owned(),
            risk: RiskLevel::Sensitive,
            title_i18n: "settings.memory.shared_enabled.title".to_owned(),
            help_i18n: "settings.memory.shared_enabled.help".to_owned(),
            level: SettingLevel::Basic,
        },
        SettingDef {
            key: "memory.auto_extract_enabled".to_owned(),
            value_type: SettingType::Bool,
            default: SettingValue::Bool(true),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot, ScopeKind::Server],
            permission: "settings.edit:memory".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.memory.auto_extract_enabled.title".to_owned(),
            help_i18n: "settings.memory.auto_extract_enabled.help".to_owned(),
            level: SettingLevel::Basic,
        },
        SettingDef {
            key: "memory.auto_extract_review".to_owned(),
            value_type: SettingType::Bool,
            default: SettingValue::Bool(true),
            scopes: vec![ScopeKind::Global, ScopeKind::Server],
            permission: "settings.edit:memory".to_owned(),
            risk: RiskLevel::Sensitive,
            title_i18n: "settings.memory.auto_extract_review.title".to_owned(),
            help_i18n: "settings.memory.auto_extract_review.help".to_owned(),
            level: SettingLevel::Basic,
        },
        SettingDef {
            key: "memory.core_limit".to_owned(),
            value_type: SettingType::Int {
                min: Some(1),
                max: Some(20),
            },
            default: SettingValue::Int(5),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot, ScopeKind::Server],
            permission: "settings.edit:memory".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.memory.core_limit.title".to_owned(),
            help_i18n: "settings.memory.core_limit.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "memory.recall_limit".to_owned(),
            value_type: SettingType::Int {
                min: Some(1),
                max: Some(20),
            },
            default: SettingValue::Int(5),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot, ScopeKind::Server],
            permission: "settings.edit:memory".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.memory.recall_limit.title".to_owned(),
            help_i18n: "settings.memory.recall_limit.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "memory.backup_enabled".to_owned(),
            value_type: SettingType::Bool,
            default: SettingValue::Bool(true),
            scopes: vec![ScopeKind::Global],
            permission: "settings.edit:memory".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.memory.backup_enabled.title".to_owned(),
            help_i18n: "settings.memory.backup_enabled.help".to_owned(),
            level: SettingLevel::Basic,
        },
        SettingDef {
            key: "memory.backup_interval_hours".to_owned(),
            value_type: SettingType::Int {
                min: Some(1),
                max: Some(168),
            },
            default: SettingValue::Int(24),
            scopes: vec![ScopeKind::Global],
            permission: "settings.edit:memory".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.memory.backup_interval_hours.title".to_owned(),
            help_i18n: "settings.memory.backup_interval_hours.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "orchestrator.bot_to_bot.max_turns".to_owned(),
            value_type: SettingType::Int {
                min: Some(1),
                max: Some(20),
            },
            default: SettingValue::Int(6),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot, ScopeKind::Server],
            permission: "settings.edit:orchestrator".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.orchestrator.bot_to_bot.max_turns.title".to_owned(),
            help_i18n: "settings.orchestrator.bot_to_bot.max_turns.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "orchestrator.active_window_secs".to_owned(),
            value_type: SettingType::Int {
                min: Some(0),
                max: Some(600),
            },
            default: SettingValue::Int(90),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot, ScopeKind::Server],
            permission: "settings.edit:orchestrator".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.orchestrator.active_window_secs.title".to_owned(),
            help_i18n: "settings.orchestrator.active_window_secs.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "tools.max_calls_per_minute".to_owned(),
            value_type: SettingType::Int {
                min: Some(1),
                max: Some(120),
            },
            default: SettingValue::Int(20),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot, ScopeKind::Server],
            permission: "tools.manage".to_owned(),
            risk: RiskLevel::Sensitive,
            title_i18n: "settings.tools.max_calls_per_minute.title".to_owned(),
            help_i18n: "settings.tools.max_calls_per_minute.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "voice.enabled".to_owned(),
            value_type: SettingType::Bool,
            default: SettingValue::Bool(false),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot, ScopeKind::Server],
            permission: "settings.edit:voice".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.voice.enabled.title".to_owned(),
            help_i18n: "settings.voice.enabled.help".to_owned(),
            level: SettingLevel::Basic,
        },
        SettingDef {
            key: "persona.dialect".to_owned(),
            value_type: SettingType::Enum {
                options: vec![
                    "auto".to_owned(),
                    "egyptian".to_owned(),
                    "levantine".to_owned(),
                    "gulf".to_owned(),
                    "iraqi".to_owned(),
                    "maghrebi".to_owned(),
                    "arabizi".to_owned(),
                    "msa".to_owned(),
                ],
            },
            default: SettingValue::String("auto".to_owned()),
            scopes: vec![
                ScopeKind::Global,
                ScopeKind::Bot,
                ScopeKind::Server,
                ScopeKind::User,
            ],
            permission: "persona.edit".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.persona.dialect.title".to_owned(),
            help_i18n: "settings.persona.dialect.help".to_owned(),
            level: SettingLevel::Basic,
        },
        SettingDef {
            key: "learning.enabled".to_owned(),
            value_type: SettingType::Bool,
            default: SettingValue::Bool(true),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot],
            permission: "settings.edit:learning".to_owned(),
            risk: RiskLevel::Sensitive,
            title_i18n: "settings.learning.enabled.title".to_owned(),
            help_i18n: "settings.learning.enabled.help".to_owned(),
            level: SettingLevel::Basic,
        },
        SettingDef {
            key: "learning.frozen".to_owned(),
            value_type: SettingType::Bool,
            default: SettingValue::Bool(false),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot],
            permission: "settings.edit:learning".to_owned(),
            risk: RiskLevel::Sensitive,
            title_i18n: "settings.learning.frozen.title".to_owned(),
            help_i18n: "settings.learning.frozen.help".to_owned(),
            level: SettingLevel::Basic,
        },
        SettingDef {
            key: "learning.signals.reactions".to_owned(),
            value_type: SettingType::Bool,
            default: SettingValue::Bool(true),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot],
            permission: "settings.edit:learning".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.learning.signals.reactions.title".to_owned(),
            help_i18n: "settings.learning.signals.reactions.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "learning.signals.corrections".to_owned(),
            value_type: SettingType::Bool,
            default: SettingValue::Bool(true),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot],
            permission: "settings.edit:learning".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.learning.signals.corrections.title".to_owned(),
            help_i18n: "settings.learning.signals.corrections.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "learning.min_distinct_supporters".to_owned(),
            value_type: SettingType::Int {
                min: Some(2),
                max: Some(10),
            },
            default: SettingValue::Int(2),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot],
            permission: "settings.edit:learning".to_owned(),
            risk: RiskLevel::Sensitive,
            title_i18n: "settings.learning.min_distinct_supporters.title".to_owned(),
            help_i18n: "settings.learning.min_distinct_supporters.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "learning.max_active_lessons".to_owned(),
            value_type: SettingType::Int {
                min: Some(1),
                max: Some(100),
            },
            default: SettingValue::Int(30),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot],
            permission: "settings.edit:learning".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.learning.max_active_lessons.title".to_owned(),
            help_i18n: "settings.learning.max_active_lessons.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "learning.lesson_max_chars".to_owned(),
            value_type: SettingType::Int {
                min: Some(50),
                max: Some(500),
            },
            default: SettingValue::Int(200),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot],
            permission: "settings.edit:learning".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.learning.lesson_max_chars.title".to_owned(),
            help_i18n: "settings.learning.lesson_max_chars.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "learning.lesson_expiry_days".to_owned(),
            value_type: SettingType::Int {
                min: Some(7),
                max: Some(365),
            },
            default: SettingValue::Int(90),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot],
            permission: "settings.edit:learning".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.learning.lesson_expiry_days.title".to_owned(),
            help_i18n: "settings.learning.lesson_expiry_days.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "learning.max_proposals_per_week".to_owned(),
            value_type: SettingType::Int {
                min: Some(0),
                max: Some(50),
            },
            default: SettingValue::Int(5),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot],
            permission: "settings.edit:learning".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.learning.max_proposals_per_week.title".to_owned(),
            help_i18n: "settings.learning.max_proposals_per_week.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "learning.reflection.daily_cap".to_owned(),
            value_type: SettingType::Int {
                min: Some(0),
                max: Some(200),
            },
            default: SettingValue::Int(20),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot],
            permission: "settings.edit:learning".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.learning.reflection.daily_cap.title".to_owned(),
            help_i18n: "settings.learning.reflection.daily_cap.help".to_owned(),
            level: SettingLevel::Advanced,
        },
        SettingDef {
            key: "learning.reflection.model_slot".to_owned(),
            value_type: SettingType::Enum {
                options: vec!["memory".to_owned(), "chat".to_owned()],
            },
            default: SettingValue::String("memory".to_owned()),
            scopes: vec![ScopeKind::Global, ScopeKind::Bot],
            permission: "settings.edit:learning".to_owned(),
            risk: RiskLevel::Normal,
            title_i18n: "settings.learning.reflection.model_slot.title".to_owned(),
            help_i18n: "settings.learning.reflection.model_slot.help".to_owned(),
            level: SettingLevel::Advanced,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_follows_user_server_bot_global_default_order() {
        let registry = SettingsRegistry::with_core_defaults().unwrap();
        let key = "persona.dialect";
        let full_lookup = SettingLookup {
            user_id: Some("u1".to_owned()),
            server_id: Some("s1".to_owned()),
            bot_id: Some("b1".to_owned()),
        };

        // 1. Default
        let r0 = registry.resolve(key, &full_lookup).unwrap();
        assert_eq!(r0.value, SettingValue::String("auto".to_owned()));
        assert_eq!(r0.resolved_scope, None);

        // 2. Global overrides default
        registry
            .set(
                key,
                Scope::Global,
                SettingValue::String("msa".to_owned()),
                "owner",
            )
            .unwrap();
        let r1 = registry.resolve(key, &full_lookup).unwrap();
        assert_eq!(r1.value, SettingValue::String("msa".to_owned()));
        assert_eq!(r1.resolved_scope, Some(ScopeKind::Global));

        // 3. Bot overrides global
        registry
            .set(
                key,
                Scope::Bot("b1".to_owned()),
                SettingValue::String("gulf".to_owned()),
                "owner",
            )
            .unwrap();
        let r2 = registry.resolve(key, &full_lookup).unwrap();
        assert_eq!(r2.value, SettingValue::String("gulf".to_owned()));
        assert_eq!(r2.resolved_scope, Some(ScopeKind::Bot));

        // 4. Server overrides bot
        registry
            .set(
                key,
                Scope::Server("s1".to_owned()),
                SettingValue::String("levantine".to_owned()),
                "owner",
            )
            .unwrap();
        let r3 = registry.resolve(key, &full_lookup).unwrap();
        assert_eq!(r3.value, SettingValue::String("levantine".to_owned()));
        assert_eq!(r3.resolved_scope, Some(ScopeKind::Server));

        // 5. User overrides server
        registry
            .set(
                key,
                Scope::User("u1".to_owned()),
                SettingValue::String("egyptian".to_owned()),
                "u1",
            )
            .unwrap();
        let r4 = registry.resolve(key, &full_lookup).unwrap();
        assert_eq!(r4.value, SettingValue::String("egyptian".to_owned()));
        assert_eq!(r4.resolved_scope, Some(ScopeKind::User));

        // Reset user falls back to server
        registry
            .reset(key, Scope::User("u1".to_owned()), "u1")
            .unwrap();
        let r5 = registry.resolve(key, &full_lookup).unwrap();
        assert_eq!(r5.value, SettingValue::String("levantine".to_owned()));
        assert_eq!(r5.resolved_scope, Some(ScopeKind::Server));
    }

    #[test]
    fn validation_rejects_out_of_range_and_disallowed_scope() {
        let registry = SettingsRegistry::with_core_defaults().unwrap();

        // Out of range (max 90)
        let too_high = registry.set(
            "logs.retention_days",
            Scope::Server("g1".to_owned()),
            SettingValue::Int(120),
            "owner",
        );
        assert!(matches!(too_high, Err(SettingsError::Validation { .. })));

        // Disallowed scope (User not allowed on ops.profile)
        let bad_scope = registry.set(
            "ops.profile",
            Scope::User("u1".to_owned()),
            SettingValue::String("full".to_owned()),
            "owner",
        );
        assert!(matches!(
            bad_scope,
            Err(SettingsError::DisallowedScope { .. })
        ));
    }

    #[test]
    fn history_records_changes_in_order() {
        let registry = SettingsRegistry::with_core_defaults().unwrap();
        registry
            .set(
                "logs.retention_days",
                Scope::Server("g1".to_owned()),
                SettingValue::Int(14),
                "owner",
            )
            .unwrap();
        registry
            .set(
                "logs.retention_days",
                Scope::Server("g1".to_owned()),
                SettingValue::Int(60),
                "admin-1",
            )
            .unwrap();

        let history = registry.history(Some("logs.retention_days")).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].previous_value, None);
        assert_eq!(history[0].new_value, Some(SettingValue::Int(14)));
        assert_eq!(history[1].previous_value, Some(SettingValue::Int(14)));
        assert_eq!(history[1].new_value, Some(SettingValue::Int(60)));
        assert_eq!(history[1].updated_by, "admin-1");
    }

    #[tokio::test]
    async fn live_reload_watch_channel_notifies_subscribers() {
        let registry = SettingsRegistry::with_core_defaults().unwrap();
        let mut rx = registry.subscribe();
        let initial_rev = rx.borrow().revision;

        registry
            .set(
                "orchestrator.bot_to_bot.max_turns",
                Scope::Global,
                SettingValue::Int(3),
                "owner",
            )
            .unwrap();

        rx.changed().await.unwrap();
        let snap = rx.borrow();
        assert!(snap.revision > initial_rev);
        let resolved = snap
            .resolve(
                "orchestrator.bot_to_bot.max_turns",
                &SettingLookup::default(),
            )
            .unwrap();
        assert_eq!(resolved.value, SettingValue::Int(3));
    }

    #[test]
    fn learning_settings_enforce_i15_supporter_floor() {
        let registry = SettingsRegistry::with_core_defaults().unwrap();
        let default_min = registry
            .resolve(
                "learning.min_distinct_supporters",
                &SettingLookup::default(),
            )
            .unwrap();
        assert_eq!(default_min.value, SettingValue::Int(2));

        let too_low = registry.set(
            "learning.min_distinct_supporters",
            Scope::Bot("b1".to_owned()),
            SettingValue::Int(1),
            "owner",
        );
        assert!(matches!(too_low, Err(SettingsError::Validation { .. })));

        registry
            .set(
                "learning.min_distinct_supporters",
                Scope::Bot("b1".to_owned()),
                SettingValue::Int(3),
                "owner",
            )
            .unwrap();
        let updated = registry
            .resolve(
                "learning.min_distinct_supporters",
                &SettingLookup {
                    bot_id: Some("b1".to_owned()),
                    ..SettingLookup::default()
                },
            )
            .unwrap();
        assert_eq!(updated.value, SettingValue::Int(3));
    }
}
