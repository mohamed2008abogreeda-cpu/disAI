#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Typed service contracts and dual transports (`InProcess` and `Grpc`).
//!
//! Business logic only depends on the client traits defined here, allowing
//! services to run either in-process (`fleet` all-in-one mode) or over gRPC
//! (`split` mode) without changing callers (PRD section 5.3).

use async_trait::async_trait;
use core_types::{Scope, ScopeKind, ServiceDescriptor, ServiceHealth, ServiceState};
use std::sync::Arc;
use thiserror::Error;
use tonic::transport::Channel;

/// Generated protobuf/gRPC modules mirroring the `fleet.*` package hierarchy.
#[allow(clippy::all, missing_docs)]
pub mod proto {
    pub mod fleet {
        pub mod common {
            pub mod v1 {
                tonic::include_proto!("fleet.common.v1");
            }
        }
        pub mod settings {
            pub mod v1 {
                tonic::include_proto!("fleet.settings.v1");
            }
        }
        pub mod auth_perms {
            pub mod v1 {
                tonic::include_proto!("fleet.auth_perms.v1");
            }
        }
        pub mod logs_audit {
            pub mod v1 {
                tonic::include_proto!("fleet.logs_audit.v1");
            }
        }
        pub mod discord_adapter {
            pub mod v1 {
                tonic::include_proto!("fleet.discord_adapter.v1");
            }
        }
        pub mod orchestrator {
            pub mod v1 {
                tonic::include_proto!("fleet.orchestrator.v1");
            }
        }
        pub mod llm_router {
            pub mod v1 {
                tonic::include_proto!("fleet.llm_router.v1");
            }
        }
        pub mod memory {
            pub mod v1 {
                tonic::include_proto!("fleet.memory.v1");
            }
        }
        pub mod persona {
            pub mod v1 {
                tonic::include_proto!("fleet.persona.v1");
            }
        }
        pub mod tools {
            pub mod v1 {
                tonic::include_proto!("fleet.tools.v1");
            }
        }
        pub mod scheduler {
            pub mod v1 {
                tonic::include_proto!("fleet.scheduler.v1");
            }
        }
        pub mod voice {
            pub mod v1 {
                tonic::include_proto!("fleet.voice.v1");
            }
        }
        pub mod media {
            pub mod v1 {
                tonic::include_proto!("fleet.media.v1");
            }
        }
        pub mod dashboard_api {
            pub mod v1 {
                tonic::include_proto!("fleet.dashboard_api.v1");
            }
        }
    }
}

/// Errors returned by service clients across both transports.
#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("service '{0}' not found")]
    NotFound(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("transport failure: {0}")]
    Transport(String),

    #[error("internal service error: {0}")]
    Internal(String),
}

impl From<tonic::Status> for ServiceError {
    fn from(status: tonic::Status) -> Self {
        match status.code() {
            tonic::Code::NotFound => Self::NotFound(status.message().to_owned()),
            tonic::Code::InvalidArgument => Self::InvalidArgument(status.message().to_owned()),
            tonic::Code::Unavailable | tonic::Code::DeadlineExceeded => {
                Self::Transport(status.message().to_owned())
            }
            _ => Self::Internal(status.message().to_owned()),
        }
    }
}

impl From<ServiceError> for tonic::Status {
    fn from(err: ServiceError) -> Self {
        match err {
            ServiceError::NotFound(msg) => Self::not_found(msg),
            ServiceError::InvalidArgument(msg) => Self::invalid_argument(msg),
            ServiceError::Transport(msg) => Self::unavailable(msg),
            ServiceError::Internal(msg) => Self::internal(msg),
        }
    }
}

/// Transport-agnostic base trait implemented by every service client.
#[async_trait]
pub trait ServiceClient: Send + Sync {
    /// Returns `"in_process"` or `"grpc"` for diagnostics and contract verification.
    fn transport_name(&self) -> &'static str;

    /// Queries the target service's health status.
    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError>;
}

/// Minimal backend trait implemented by every service for in-process health checks.
#[async_trait]
pub trait HealthBackend: Send + Sync {
    /// Queries this service's current health.
    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError>;
}

/// In-process implementation of [`ServiceClient`] backed by [`HealthBackend`].
#[derive(Clone)]
pub struct InProcessServiceClient {
    backend: Arc<dyn HealthBackend>,
}

impl InProcessServiceClient {
    /// Wraps a service backend for zero-hop in-process calls.
    #[must_use]
    pub fn new(backend: Arc<dyn HealthBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ServiceClient for InProcessServiceClient {
    fn transport_name(&self) -> &'static str {
        "in_process"
    }

    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError> {
        self.backend.health_check(caller).await
    }
}

/// Reusable health-only backend for Phase 0 stub services.
#[derive(Debug, Clone)]
pub struct StaticHealthBackend {
    descriptor: ServiceDescriptor,
    version: &'static str,
    note: &'static str,
}

impl StaticHealthBackend {
    /// Creates a healthy stub backend from a static [`ServiceDescriptor`].
    #[must_use]
    pub const fn new(
        descriptor: ServiceDescriptor,
        version: &'static str,
        note: &'static str,
    ) -> Self {
        Self {
            descriptor,
            version,
            note,
        }
    }

    /// Returns the static descriptor of this service.
    #[must_use]
    pub const fn descriptor(&self) -> &ServiceDescriptor {
        &self.descriptor
    }
}

#[async_trait]
impl HealthBackend for StaticHealthBackend {
    async fn health_check(&self, _caller: &str) -> Result<ServiceHealth, ServiceError> {
        Ok(ServiceHealth {
            service_name: self.descriptor.name.to_owned(),
            state: ServiceState::Healthy,
            message: self.note.to_owned(),
            version: self.version.to_owned(),
        })
    }
}

/// Request payload for `SettingsClient::get_setting`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetSettingReq {
    pub key: String,
    pub user_id: Option<String>,
    pub server_id: Option<String>,
    pub bot_id: Option<String>,
}

/// Response payload for `SettingsClient::get_setting`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetSettingRes {
    pub key: String,
    pub value_json: String,
    pub resolved_scope: Option<ScopeKind>,
}

/// Request payload for `SettingsClient::set_setting`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetSettingReq {
    pub key: String,
    pub scope: Scope,
    pub value_json: String,
    pub updated_by: String,
}

/// Response payload for `SettingsClient::set_setting`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetSettingRes {
    pub updated: bool,
    pub value_json: String,
}

/// Summary metadata item returned by `SettingsClient::list_settings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingMeta {
    pub key: String,
    pub value_type: String,
    pub default_json: String,
    pub level: String,
    pub risk: String,
    pub title_i18n: String,
    pub help_i18n: String,
}

/// Backend contract implemented by the `settings` service.
#[async_trait]
pub trait SettingsBackend: HealthBackend {
    async fn get_setting(&self, req: GetSettingReq) -> Result<GetSettingRes, ServiceError>;
    async fn set_setting(&self, req: SetSettingReq) -> Result<SetSettingRes, ServiceError>;
    async fn list_settings(&self, prefix: &str) -> Result<Vec<SettingMeta>, ServiceError>;
}

/// Transport-agnostic client contract for the `settings` service.
#[async_trait]
pub trait SettingsClient: ServiceClient {
    async fn get_setting(&self, req: GetSettingReq) -> Result<GetSettingRes, ServiceError>;
    async fn set_setting(&self, req: SetSettingReq) -> Result<SetSettingRes, ServiceError>;
    async fn list_settings(&self, prefix: &str) -> Result<Vec<SettingMeta>, ServiceError>;
}

/// In-process [`SettingsClient`] implementation.
#[derive(Clone)]
pub struct InProcessSettingsClient {
    backend: Arc<dyn SettingsBackend>,
}

impl InProcessSettingsClient {
    /// Creates an in-process client wrapping a [`SettingsBackend`].
    #[must_use]
    pub fn new(backend: Arc<dyn SettingsBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ServiceClient for InProcessSettingsClient {
    fn transport_name(&self) -> &'static str {
        "in_process"
    }

    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError> {
        self.backend.health_check(caller).await
    }
}

#[async_trait]
impl SettingsClient for InProcessSettingsClient {
    async fn get_setting(&self, req: GetSettingReq) -> Result<GetSettingRes, ServiceError> {
        self.backend.get_setting(req).await
    }

    async fn set_setting(&self, req: SetSettingReq) -> Result<SetSettingRes, ServiceError> {
        self.backend.set_setting(req).await
    }

    async fn list_settings(&self, prefix: &str) -> Result<Vec<SettingMeta>, ServiceError> {
        self.backend.list_settings(prefix).await
    }
}

/// gRPC [`SettingsClient`] implementation backed by `tonic`.
#[derive(Clone)]
pub struct GrpcSettingsClient {
    inner: proto::fleet::settings::v1::settings_service_client::SettingsServiceClient<Channel>,
}

impl GrpcSettingsClient {
    /// Connects to a remote or local gRPC `SettingsService` endpoint.
    pub async fn connect(endpoint: impl Into<String>) -> Result<Self, ServiceError> {
        let endpoint = endpoint.into();
        let channel = Channel::from_shared(endpoint)
            .map_err(|e| ServiceError::InvalidArgument(e.to_string()))?
            .connect()
            .await
            .map_err(|e| ServiceError::Transport(e.to_string()))?;
        Ok(Self::from_channel(channel))
    }

    /// Wraps an existing `tonic` channel.
    #[must_use]
    pub fn from_channel(channel: Channel) -> Self {
        Self {
            inner:
                proto::fleet::settings::v1::settings_service_client::SettingsServiceClient::new(
                    channel,
                ),
        }
    }
}

#[async_trait]
impl ServiceClient for GrpcSettingsClient {
    fn transport_name(&self) -> &'static str {
        "grpc"
    }

    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError> {
        let mut client = self.inner.clone();
        let resp = client
            .health_check(proto::fleet::common::v1::HealthCheckRequest {
                caller: caller.to_owned(),
            })
            .await?
            .into_inner();
        Ok(health_from_proto(resp))
    }
}

#[async_trait]
impl SettingsClient for GrpcSettingsClient {
    async fn get_setting(&self, req: GetSettingReq) -> Result<GetSettingRes, ServiceError> {
        let mut client = self.inner.clone();
        let resp = client
            .get_setting(proto::fleet::settings::v1::GetSettingRequest {
                key: req.key,
                user_id: req.user_id.unwrap_or_default(),
                server_id: req.server_id.unwrap_or_default(),
                bot_id: req.bot_id.unwrap_or_default(),
            })
            .await?
            .into_inner();

        let scope_enum = proto::fleet::common::v1::ScopeType::try_from(resp.resolved_scope)
            .unwrap_or(proto::fleet::common::v1::ScopeType::Unspecified);

        Ok(GetSettingRes {
            key: resp.key,
            value_json: resp.value_json,
            resolved_scope: scope_kind_from_proto(scope_enum),
        })
    }

    async fn set_setting(&self, req: SetSettingReq) -> Result<SetSettingRes, ServiceError> {
        let mut client = self.inner.clone();
        let resp = client
            .set_setting(proto::fleet::settings::v1::SetSettingRequest {
                key: req.key,
                scope: Some(scope_to_proto(&req.scope)),
                value_json: req.value_json,
                updated_by: req.updated_by,
            })
            .await?
            .into_inner();

        Ok(SetSettingRes {
            updated: resp.updated,
            value_json: resp.value_json,
        })
    }

    async fn list_settings(&self, prefix: &str) -> Result<Vec<SettingMeta>, ServiceError> {
        let mut client = self.inner.clone();
        let resp = client
            .list_settings(proto::fleet::settings::v1::ListSettingsRequest {
                prefix: prefix.to_owned(),
            })
            .await?
            .into_inner();

        Ok(resp
            .items
            .into_iter()
            .map(|item| SettingMeta {
                key: item.key,
                value_type: item.value_type,
                default_json: item.default_json,
                level: item.level,
                risk: item.risk,
                title_i18n: item.title_i18n,
                help_i18n: item.help_i18n,
            })
            .collect())
    }
}

/// gRPC server adapter exposing any [`SettingsBackend`] over `tonic`.
pub struct GrpcSettingsServer {
    backend: Arc<dyn SettingsBackend>,
}

impl GrpcSettingsServer {
    /// Creates a gRPC service implementation backed by `backend`.
    #[must_use]
    pub fn new(backend: Arc<dyn SettingsBackend>) -> Self {
        Self { backend }
    }

    /// Wraps this adapter in a `tonic` generated service ready for `Server::builder()`.
    #[must_use]
    pub fn into_service(
        self,
    ) -> proto::fleet::settings::v1::settings_service_server::SettingsServiceServer<Self> {
        proto::fleet::settings::v1::settings_service_server::SettingsServiceServer::new(self)
    }
}

#[async_trait]
impl proto::fleet::settings::v1::settings_service_server::SettingsService for GrpcSettingsServer {
    async fn health_check(
        &self,
        request: tonic::Request<proto::fleet::common::v1::HealthCheckRequest>,
    ) -> Result<tonic::Response<proto::fleet::common::v1::HealthCheckResponse>, tonic::Status> {
        let health = self
            .backend
            .health_check(&request.into_inner().caller)
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(health_to_proto(&health)))
    }

    async fn get_setting(
        &self,
        request: tonic::Request<proto::fleet::settings::v1::GetSettingRequest>,
    ) -> Result<tonic::Response<proto::fleet::settings::v1::GetSettingResponse>, tonic::Status>
    {
        let inner = request.into_inner();
        let res = self
            .backend
            .get_setting(GetSettingReq {
                key: inner.key,
                user_id: non_empty(inner.user_id),
                server_id: non_empty(inner.server_id),
                bot_id: non_empty(inner.bot_id),
            })
            .await
            .map_err(tonic::Status::from)?;

        Ok(tonic::Response::new(
            proto::fleet::settings::v1::GetSettingResponse {
                key: res.key,
                value_json: res.value_json,
                resolved_scope: scope_kind_to_proto(res.resolved_scope) as i32,
            },
        ))
    }

    async fn set_setting(
        &self,
        request: tonic::Request<proto::fleet::settings::v1::SetSettingRequest>,
    ) -> Result<tonic::Response<proto::fleet::settings::v1::SetSettingResponse>, tonic::Status>
    {
        let inner = request.into_inner();
        let proto_scope = inner
            .scope
            .ok_or_else(|| tonic::Status::invalid_argument("missing scope"))?;
        let scope = scope_from_proto(proto_scope).map_err(tonic::Status::from)?;

        let res = self
            .backend
            .set_setting(SetSettingReq {
                key: inner.key,
                scope,
                value_json: inner.value_json,
                updated_by: inner.updated_by,
            })
            .await
            .map_err(tonic::Status::from)?;

        Ok(tonic::Response::new(
            proto::fleet::settings::v1::SetSettingResponse {
                updated: res.updated,
                value_json: res.value_json,
            },
        ))
    }

    async fn list_settings(
        &self,
        request: tonic::Request<proto::fleet::settings::v1::ListSettingsRequest>,
    ) -> Result<tonic::Response<proto::fleet::settings::v1::ListSettingsResponse>, tonic::Status>
    {
        let items = self
            .backend
            .list_settings(&request.into_inner().prefix)
            .await
            .map_err(tonic::Status::from)?
            .into_iter()
            .map(|item| proto::fleet::settings::v1::SettingMetadata {
                key: item.key,
                value_type: item.value_type,
                default_json: item.default_json,
                level: item.level,
                risk: item.risk,
                title_i18n: item.title_i18n,
                help_i18n: item.help_i18n,
            })
            .collect();

        Ok(tonic::Response::new(
            proto::fleet::settings::v1::ListSettingsResponse { items },
        ))
    }
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn health_to_proto(health: &ServiceHealth) -> proto::fleet::common::v1::HealthCheckResponse {
    let state = match health.state {
        ServiceState::Healthy => proto::fleet::common::v1::ServiceState::Healthy,
        ServiceState::Degraded => proto::fleet::common::v1::ServiceState::Degraded,
        ServiceState::Unhealthy => proto::fleet::common::v1::ServiceState::Unhealthy,
    };
    proto::fleet::common::v1::HealthCheckResponse {
        service_name: health.service_name.clone(),
        state: state as i32,
        message: health.message.clone(),
        version: health.version.clone(),
    }
}

fn health_from_proto(resp: proto::fleet::common::v1::HealthCheckResponse) -> ServiceHealth {
    let state = match proto::fleet::common::v1::ServiceState::try_from(resp.state) {
        Ok(proto::fleet::common::v1::ServiceState::Healthy) => ServiceState::Healthy,
        Ok(proto::fleet::common::v1::ServiceState::Degraded) => ServiceState::Degraded,
        _ => ServiceState::Unhealthy,
    };
    ServiceHealth {
        service_name: resp.service_name,
        state,
        message: resp.message,
        version: resp.version,
    }
}

fn scope_to_proto(scope: &Scope) -> proto::fleet::common::v1::Scope {
    let (scope_type, scope_id) = match scope {
        Scope::Global => (proto::fleet::common::v1::ScopeType::Global, String::new()),
        Scope::Bot(id) => (proto::fleet::common::v1::ScopeType::Bot, id.clone()),
        Scope::Server(id) => (proto::fleet::common::v1::ScopeType::Server, id.clone()),
        Scope::User(id) => (proto::fleet::common::v1::ScopeType::User, id.clone()),
    };
    proto::fleet::common::v1::Scope {
        scope_type: scope_type as i32,
        scope_id,
    }
}

fn scope_from_proto(scope: proto::fleet::common::v1::Scope) -> Result<Scope, ServiceError> {
    let kind = proto::fleet::common::v1::ScopeType::try_from(scope.scope_type)
        .unwrap_or(proto::fleet::common::v1::ScopeType::Unspecified);
    match kind {
        proto::fleet::common::v1::ScopeType::Global => Ok(Scope::Global),
        proto::fleet::common::v1::ScopeType::Bot => {
            if scope.scope_id.is_empty() {
                return Err(ServiceError::InvalidArgument(
                    "bot scope requires scope_id".to_owned(),
                ));
            }
            Ok(Scope::Bot(scope.scope_id))
        }
        proto::fleet::common::v1::ScopeType::Server => {
            if scope.scope_id.is_empty() {
                return Err(ServiceError::InvalidArgument(
                    "server scope requires scope_id".to_owned(),
                ));
            }
            Ok(Scope::Server(scope.scope_id))
        }
        proto::fleet::common::v1::ScopeType::User => {
            if scope.scope_id.is_empty() {
                return Err(ServiceError::InvalidArgument(
                    "user scope requires scope_id".to_owned(),
                ));
            }
            Ok(Scope::User(scope.scope_id))
        }
        proto::fleet::common::v1::ScopeType::Unspecified => Err(ServiceError::InvalidArgument(
            "scope_type must be specified".to_owned(),
        )),
    }
}

fn scope_kind_to_proto(kind: Option<ScopeKind>) -> proto::fleet::common::v1::ScopeType {
    match kind {
        None => proto::fleet::common::v1::ScopeType::Unspecified,
        Some(ScopeKind::Global) => proto::fleet::common::v1::ScopeType::Global,
        Some(ScopeKind::Bot) => proto::fleet::common::v1::ScopeType::Bot,
        Some(ScopeKind::Server) => proto::fleet::common::v1::ScopeType::Server,
        Some(ScopeKind::User) => proto::fleet::common::v1::ScopeType::User,
    }
}

fn scope_kind_from_proto(kind: proto::fleet::common::v1::ScopeType) -> Option<ScopeKind> {
    match kind {
        proto::fleet::common::v1::ScopeType::Unspecified => None,
        proto::fleet::common::v1::ScopeType::Global => Some(ScopeKind::Global),
        proto::fleet::common::v1::ScopeType::Bot => Some(ScopeKind::Bot),
        proto::fleet::common::v1::ScopeType::Server => Some(ScopeKind::Server),
        proto::fleet::common::v1::ScopeType::User => Some(ScopeKind::User),
    }
}
