use async_trait::async_trait;
use core_types::{Scope, ScopeKind, ServiceHealth, ServiceState};
use service_api::{
    CallerIdentity, ForgetMeRes, GetSettingReq, GetSettingRes, GrpcAuthPolicy, GrpcMemoryClient,
    GrpcMemoryServer, GrpcSettingsClient, GrpcSettingsServer, GrpcTransportConfig,
    GuildIsolationRes, HealthBackend, InProcessMemoryClient, InProcessSettingsClient,
    MemoryBackend, MemoryClient, MemoryDto, ProfileDto, RecallReq, RememberReq, ServiceClient,
    ServiceError, SetSettingReq, SetSettingRes, SettingMeta, SettingsBackend, SettingsClient,
};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, Mutex};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;

struct FakeSettingsBackend {
    values: Mutex<HashMap<(String, Scope), String>>,
}

impl FakeSettingsBackend {
    fn new() -> Self {
        Self {
            values: Mutex::new(HashMap::new()),
        }
    }
}

#[async_trait]
impl HealthBackend for FakeSettingsBackend {
    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError> {
        Ok(ServiceHealth {
            service_name: "settings".to_owned(),
            state: ServiceState::Healthy,
            message: format!("ok for {caller}"),
            version: "0.1.0".to_owned(),
        })
    }
}

#[async_trait]
impl SettingsBackend for FakeSettingsBackend {
    async fn get_setting(&self, req: GetSettingReq) -> Result<GetSettingRes, ServiceError> {
        if req.key != "logs.retention_days" {
            return Err(ServiceError::NotFound(req.key));
        }
        let guard = self.values.lock().await;

        let candidates = [
            req.user_id.map(Scope::User),
            req.server_id.map(Scope::Server),
            req.bot_id.map(Scope::Bot),
            Some(Scope::Global),
        ];

        for candidate in candidates.into_iter().flatten() {
            if let Some(val) = guard.get(&(req.key.clone(), candidate.clone())) {
                return Ok(GetSettingRes {
                    key: req.key,
                    value_json: val.clone(),
                    resolved_scope: Some(candidate.kind()),
                });
            }
        }

        Ok(GetSettingRes {
            key: req.key,
            value_json: "30".to_owned(),
            resolved_scope: None,
        })
    }

    async fn set_setting(&self, req: SetSettingReq) -> Result<SetSettingRes, ServiceError> {
        if req.key != "logs.retention_days" {
            return Err(ServiceError::NotFound(req.key));
        }
        let mut guard = self.values.lock().await;
        guard.insert((req.key, req.scope), req.value_json.clone());
        Ok(SetSettingRes {
            updated: true,
            value_json: req.value_json,
        })
    }

    async fn list_settings(&self, prefix: &str) -> Result<Vec<SettingMeta>, ServiceError> {
        let item = SettingMeta {
            key: "logs.retention_days".to_owned(),
            value_type: "int".to_owned(),
            default_json: "30".to_owned(),
            level: "basic".to_owned(),
            risk: "normal".to_owned(),
            title_i18n: "settings.logs.retention_days.title".to_owned(),
            help_i18n: "settings.logs.retention_days.help".to_owned(),
        };
        if item.key.starts_with(prefix) {
            Ok(vec![item])
        } else {
            Ok(Vec::new())
        }
    }
}

async fn run_contract_suite<C: SettingsClient>(client: &C) {
    let health = client.health_check("contract-test").await.unwrap();
    assert_eq!(health.service_name, "settings");
    assert_eq!(health.state, ServiceState::Healthy);
    assert_eq!(health.message, "ok for contract-test");

    let list = client.list_settings("logs.").await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].key, "logs.retention_days");

    let initial = client
        .get_setting(GetSettingReq {
            key: "logs.retention_days".to_owned(),
            user_id: None,
            server_id: Some("guild-1".to_owned()),
            bot_id: None,
        })
        .await
        .unwrap();
    assert_eq!(initial.value_json, "30");
    assert_eq!(initial.resolved_scope, None);

    let set_res = client
        .set_setting(SetSettingReq {
            key: "logs.retention_days".to_owned(),
            scope: Scope::Server("guild-1".to_owned()),
            value_json: "45".to_owned(),
            updated_by: "owner".to_owned(),
        })
        .await
        .unwrap();
    assert!(set_res.updated);
    assert_eq!(set_res.value_json, "45");

    let updated = client
        .get_setting(GetSettingReq {
            key: "logs.retention_days".to_owned(),
            user_id: None,
            server_id: Some("guild-1".to_owned()),
            bot_id: None,
        })
        .await
        .unwrap();
    assert_eq!(updated.value_json, "45");
    assert_eq!(updated.resolved_scope, Some(ScopeKind::Server));

    let missing = client
        .get_setting(GetSettingReq {
            key: "does.not.exist".to_owned(),
            user_id: None,
            server_id: None,
            bot_id: None,
        })
        .await;
    assert!(matches!(missing, Err(ServiceError::NotFound(_))));
}

#[tokio::test]
async fn contract_suite_passes_in_process() {
    let backend = Arc::new(FakeSettingsBackend::new());
    let client = InProcessSettingsClient::new(backend);
    assert_eq!(client.transport_name(), "in_process");
    run_contract_suite(&client).await;
}

#[tokio::test]
async fn contract_suite_passes_over_grpc() {
    let backend = Arc::new(FakeSettingsBackend::new());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let incoming = TcpListenerStream::new(listener);

    let (tx, rx) = oneshot::channel::<()>();
    let token = "contract-test-settings-bearer-token-0123456789";
    let policy = Arc::new(
        GrpcAuthPolicy::new(vec![(
            token.to_owned(),
            CallerIdentity {
                service_id: "contract-test".to_owned(),
                actor_id: "owner".to_owned(),
                guild_scope: None,
            },
        )])
        .unwrap(),
    );
    let config = GrpcTransportConfig {
        allow_insecure_plaintext: true,
        ..GrpcTransportConfig::default()
    };
    let svc = GrpcSettingsServer::new(backend)
        .into_service_with_auth(policy, &config)
        .unwrap();

    let server_handle = tokio::spawn(async move {
        Server::builder()
            .add_service(svc)
            .serve_with_incoming_shutdown(incoming, async {
                let _ = rx.await;
            })
            .await
            .unwrap();
    });

    let endpoint = format!("http://{addr}");
    let client = GrpcSettingsClient::connect_with_config(endpoint, config, Some(token.to_owned()))
        .await
        .unwrap();
    assert_eq!(client.transport_name(), "grpc");
    run_contract_suite(&client).await;

    let _ = tx.send(());
    server_handle.await.unwrap();
}

struct FakeMemoryBackend {
    memories: Mutex<Vec<MemoryDto>>,
    profiles: Mutex<HashMap<String, ProfileDto>>,
    isolated_guilds: Mutex<HashMap<String, bool>>,
}

impl FakeMemoryBackend {
    fn new() -> Self {
        Self {
            memories: Mutex::new(Vec::new()),
            profiles: Mutex::new(HashMap::new()),
            isolated_guilds: Mutex::new(HashMap::new()),
        }
    }
}

#[async_trait]
impl HealthBackend for FakeMemoryBackend {
    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError> {
        Ok(ServiceHealth {
            service_name: "memory".to_owned(),
            state: ServiceState::Healthy,
            message: format!("memory ok for {caller}"),
            version: "0.1.0".to_owned(),
        })
    }
}

#[async_trait]
impl MemoryBackend for FakeMemoryBackend {
    async fn remember(&self, req: RememberReq) -> Result<MemoryDto, ServiceError> {
        let mut guard = self.memories.lock().await;
        let isolated = !*self
            .isolated_guilds
            .lock()
            .await
            .get(&req.guild_id)
            .unwrap_or(&true);
        let item = MemoryDto {
            id: format!("mem-{}", guard.len() + 1),
            scope: if isolated {
                "guild_local".to_owned()
            } else {
                "shared".to_owned()
            },
            bot_id: req.bot_id,
            kind: req.kind,
            text: req.text,
            pinned: req.pinned,
            source_guild_id: req.guild_id,
            source_user_id: req.user_id,
            review_status: "approved".to_owned(),
            created_at_unix: 1_700_000_000,
            last_recalled_at_unix: None,
        };
        guard.push(item.clone());
        Ok(item)
    }

    async fn recall(&self, req: RecallReq) -> Result<Vec<MemoryDto>, ServiceError> {
        let shared = *self
            .isolated_guilds
            .lock()
            .await
            .get(&req.guild_id)
            .unwrap_or(&true);
        let guard = self.memories.lock().await;
        Ok(guard
            .iter()
            .filter(|m| (shared && m.scope == "shared") || m.source_guild_id == req.guild_id)
            .filter(|m| m.text.contains(&req.query))
            .take(req.limit as usize)
            .cloned()
            .collect())
    }

    async fn get_profile(&self, user_id: &str) -> Result<Option<ProfileDto>, ServiceError> {
        Ok(self.profiles.lock().await.get(user_id).cloned())
    }

    async fn upsert_profile(
        &self,
        profile: ProfileDto,
        _actor_id: &str,
    ) -> Result<ProfileDto, ServiceError> {
        self.profiles
            .lock()
            .await
            .insert(profile.user_id.clone(), profile.clone());
        Ok(profile)
    }

    async fn delete_profile(&self, user_id: &str, _actor_id: &str) -> Result<bool, ServiceError> {
        Ok(self.profiles.lock().await.remove(user_id).is_some())
    }

    async fn forget_me(&self, user_id: &str, _actor_id: &str) -> Result<ForgetMeRes, ServiceError> {
        let mut mems = self.memories.lock().await;
        let before = mems.len();
        mems.retain(|m| m.source_user_id != user_id);
        let deleted_memories = (before - mems.len()) as u64;
        let deleted_profile = self.profiles.lock().await.remove(user_id).is_some();
        Ok(ForgetMeRes {
            deleted_memories,
            deleted_profile,
            purged_conversation_rows: 0,
            backup_purge_queued: true,
        })
    }

    async fn set_guild_isolation(
        &self,
        guild_id: &str,
        isolated: bool,
        _keep_local: bool,
        _actor_id: &str,
    ) -> Result<GuildIsolationRes, ServiceError> {
        self.isolated_guilds
            .lock()
            .await
            .insert(guild_id.to_owned(), !isolated);
        let mut affected = 0u64;
        if isolated {
            let mut mems = self.memories.lock().await;
            let before = mems.len();
            mems.retain(|m| !(m.source_guild_id == guild_id && m.scope == "shared"));
            affected = (before - mems.len()) as u64;
        }
        Ok(GuildIsolationRes {
            guild_id: guild_id.to_owned(),
            shared_memory_enabled: !isolated,
            affected_entries: affected,
        })
    }

    async fn get_guild_isolation(&self, guild_id: &str) -> Result<GuildIsolationRes, ServiceError> {
        let shared = *self
            .isolated_guilds
            .lock()
            .await
            .get(guild_id)
            .unwrap_or(&true);
        Ok(GuildIsolationRes {
            guild_id: guild_id.to_owned(),
            shared_memory_enabled: shared,
            affected_entries: 0,
        })
    }
}

async fn run_memory_contract_suite<C: MemoryClient>(client: &C) {
    let health = client.health_check("contract-test").await.unwrap();
    assert_eq!(health.service_name, "memory");
    assert_eq!(health.state, ServiceState::Healthy);

    let mem = client
        .remember(RememberReq {
            bot_id: "bot-1".to_owned(),
            guild_id: "g1".to_owned(),
            user_id: "u1".to_owned(),
            kind: "fact".to_owned(),
            text: "prefers Arabic coffee".to_owned(),
            pinned: true,
        })
        .await
        .unwrap();
    assert_eq!(mem.scope, "shared");

    let hits = client
        .recall(RecallReq {
            guild_id: "g2".to_owned(),
            user_id: None,
            bot_id: None,
            query: "Arabic".to_owned(),
            limit: 5,
        })
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);

    let profile = client
        .upsert_profile(
            ProfileDto {
                user_id: "u1".to_owned(),
                names: vec!["Kareem".to_owned()],
                nicknames: vec![],
                address_as: Some("Kareem".to_owned()),
                dialect: Some("egyptian".to_owned()),
                style_notes: vec![],
                interests: vec!["rust".to_owned()],
                relationship_notes: None,
                avatar_description: None,
                timezone: Some("Africa/Cairo".to_owned()),
                updated_at_unix: 100,
            },
            "u1",
        )
        .await
        .unwrap();
    assert_eq!(profile.user_id, "u1");
    assert!(client.get_profile("u1").await.unwrap().is_some());

    let iso = client
        .set_guild_isolation("g1", true, false, "owner")
        .await
        .unwrap();
    assert!(!iso.shared_memory_enabled);
    assert_eq!(iso.affected_entries, 1);
    assert!(
        !client
            .get_guild_isolation("g1")
            .await
            .unwrap()
            .shared_memory_enabled
    );

    let forget = client.forget_me("u1", "u1").await.unwrap();
    assert!(forget.deleted_profile);
    assert!(forget.backup_purge_queued);
    assert!(client.get_profile("u1").await.unwrap().is_none());
}

#[tokio::test]
async fn memory_contract_suite_passes_in_process() {
    let backend = Arc::new(FakeMemoryBackend::new());
    let client = InProcessMemoryClient::new(backend);
    assert_eq!(client.transport_name(), "in_process");
    run_memory_contract_suite(&client).await;
}

#[tokio::test]
async fn memory_contract_suite_passes_over_grpc() {
    let backend = Arc::new(FakeMemoryBackend::new());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let incoming = TcpListenerStream::new(listener);

    let (tx, rx) = oneshot::channel::<()>();
    let token = "contract-test-memory-bearer-token-0123456789ab";
    let policy = Arc::new(
        GrpcAuthPolicy::new(vec![(
            token.to_owned(),
            CallerIdentity {
                service_id: "contract-test".to_owned(),
                actor_id: "owner".to_owned(),
                guild_scope: None,
            },
        )])
        .unwrap(),
    );
    let config = GrpcTransportConfig {
        allow_insecure_plaintext: true,
        ..GrpcTransportConfig::default()
    };
    let svc = GrpcMemoryServer::new(backend)
        .into_service_with_auth(policy, &config)
        .unwrap();

    let server_handle = tokio::spawn(async move {
        Server::builder()
            .add_service(svc)
            .serve_with_incoming_shutdown(incoming, async {
                let _ = rx.await;
            })
            .await
            .unwrap();
    });

    let endpoint = format!("http://{addr}");
    let client = GrpcMemoryClient::connect_with_config(endpoint, config, Some(token.to_owned()))
        .await
        .unwrap();
    assert_eq!(client.transport_name(), "grpc");
    run_memory_contract_suite(&client).await;

    let _ = tx.send(());
    server_handle.await.unwrap();
}
