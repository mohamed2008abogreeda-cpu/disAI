use async_trait::async_trait;
use core_types::{Scope, ScopeKind, ServiceHealth, ServiceState};
use service_api::{
    GetSettingReq, GetSettingRes, GrpcSettingsClient, GrpcSettingsServer, HealthBackend,
    InProcessSettingsClient, ServiceClient, ServiceError, SetSettingReq, SetSettingRes,
    SettingMeta, SettingsBackend, SettingsClient,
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
    let svc = GrpcSettingsServer::new(backend).into_service();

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
    let client = GrpcSettingsClient::connect(endpoint).await.unwrap();
    assert_eq!(client.transport_name(), "grpc");
    run_contract_suite(&client).await;

    let _ = tx.send(());
    server_handle.await.unwrap();
}
