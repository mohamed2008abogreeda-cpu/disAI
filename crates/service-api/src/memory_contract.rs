//! Transport-agnostic contract types, traits, and gRPC/in-process adapters
//! for the `memory` service (`fleet.memory.v1`).

use crate::{
    grpc_security, health_from_proto, health_to_proto, non_empty, proto, GrpcAuthInterceptor,
    GrpcAuthPolicy, GrpcTransportConfig, HealthBackend, ServiceClient, ServiceError,
};
use async_trait::async_trait;
use core_types::ServiceHealth;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::Channel;

/// Memory entry DTO shared across `InProcess` and `Grpc` transports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDto {
    pub id: String,
    pub scope: String,
    pub bot_id: String,
    pub kind: String,
    pub text: String,
    pub pinned: bool,
    pub source_guild_id: String,
    pub source_user_id: String,
    pub review_status: String,
    pub created_at_unix: i64,
    pub last_recalled_at_unix: Option<i64>,
}

/// Request payload for `MemoryClient::remember`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RememberReq {
    pub bot_id: String,
    pub guild_id: String,
    pub user_id: String,
    pub kind: String,
    pub text: String,
    pub pinned: bool,
}

/// Request payload for `MemoryClient::recall`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecallReq {
    pub guild_id: String,
    pub user_id: Option<String>,
    pub bot_id: Option<String>,
    pub query: String,
    pub limit: u32,
}

/// Profile card DTO shared across `InProcess` and `Grpc` transports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileDto {
    pub user_id: String,
    pub names: Vec<String>,
    pub nicknames: Vec<String>,
    pub address_as: Option<String>,
    pub dialect: Option<String>,
    pub style_notes: Vec<String>,
    pub interests: Vec<String>,
    pub relationship_notes: Option<String>,
    pub avatar_description: Option<String>,
    pub timezone: Option<String>,
    pub updated_at_unix: i64,
}

/// Result of `/forget-me` deletion across memory, profile, logs, and backup purge queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgetMeRes {
    pub deleted_memories: u64,
    pub deleted_profile: bool,
    pub purged_conversation_rows: u64,
    pub backup_purge_queued: bool,
}

/// Result of getting or updating a guild's shared/isolated memory state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuildIsolationRes {
    pub guild_id: String,
    pub shared_memory_enabled: bool,
    pub affected_entries: u64,
}

/// Backend contract implemented by the `memory` service.
#[async_trait]
pub trait MemoryBackend: HealthBackend {
    async fn remember(&self, req: RememberReq) -> Result<MemoryDto, ServiceError>;
    async fn recall(&self, req: RecallReq) -> Result<Vec<MemoryDto>, ServiceError>;
    async fn get_profile(&self, user_id: &str) -> Result<Option<ProfileDto>, ServiceError>;
    async fn upsert_profile(
        &self,
        profile: ProfileDto,
        actor_id: &str,
    ) -> Result<ProfileDto, ServiceError>;
    async fn delete_profile(&self, user_id: &str, actor_id: &str) -> Result<bool, ServiceError>;
    async fn forget_me(&self, user_id: &str, actor_id: &str) -> Result<ForgetMeRes, ServiceError>;
    async fn set_guild_isolation(
        &self,
        guild_id: &str,
        isolated: bool,
        keep_local: bool,
        actor_id: &str,
    ) -> Result<GuildIsolationRes, ServiceError>;
    async fn get_guild_isolation(&self, guild_id: &str) -> Result<GuildIsolationRes, ServiceError>;
}

/// Transport-agnostic client contract for the `memory` service.
#[async_trait]
pub trait MemoryClient: ServiceClient {
    async fn remember(&self, req: RememberReq) -> Result<MemoryDto, ServiceError>;
    async fn recall(&self, req: RecallReq) -> Result<Vec<MemoryDto>, ServiceError>;
    async fn get_profile(&self, user_id: &str) -> Result<Option<ProfileDto>, ServiceError>;
    async fn upsert_profile(
        &self,
        profile: ProfileDto,
        actor_id: &str,
    ) -> Result<ProfileDto, ServiceError>;
    async fn delete_profile(&self, user_id: &str, actor_id: &str) -> Result<bool, ServiceError>;
    async fn forget_me(&self, user_id: &str, actor_id: &str) -> Result<ForgetMeRes, ServiceError>;
    async fn set_guild_isolation(
        &self,
        guild_id: &str,
        isolated: bool,
        keep_local: bool,
        actor_id: &str,
    ) -> Result<GuildIsolationRes, ServiceError>;
    async fn get_guild_isolation(&self, guild_id: &str) -> Result<GuildIsolationRes, ServiceError>;
}

/// In-process [`MemoryClient`] wrapping a [`MemoryBackend`].
#[derive(Clone)]
pub struct InProcessMemoryClient {
    backend: Arc<dyn MemoryBackend>,
}

impl InProcessMemoryClient {
    /// Creates an in-process client backed by `backend`.
    #[must_use]
    pub fn new(backend: Arc<dyn MemoryBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ServiceClient for InProcessMemoryClient {
    fn transport_name(&self) -> &'static str {
        "in_process"
    }

    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError> {
        self.backend.health_check(caller).await
    }
}

#[async_trait]
impl MemoryClient for InProcessMemoryClient {
    async fn remember(&self, req: RememberReq) -> Result<MemoryDto, ServiceError> {
        self.backend.remember(req).await
    }

    async fn recall(&self, req: RecallReq) -> Result<Vec<MemoryDto>, ServiceError> {
        self.backend.recall(req).await
    }

    async fn get_profile(&self, user_id: &str) -> Result<Option<ProfileDto>, ServiceError> {
        self.backend.get_profile(user_id).await
    }

    async fn upsert_profile(
        &self,
        profile: ProfileDto,
        actor_id: &str,
    ) -> Result<ProfileDto, ServiceError> {
        self.backend.upsert_profile(profile, actor_id).await
    }

    async fn delete_profile(&self, user_id: &str, actor_id: &str) -> Result<bool, ServiceError> {
        self.backend.delete_profile(user_id, actor_id).await
    }

    async fn forget_me(&self, user_id: &str, actor_id: &str) -> Result<ForgetMeRes, ServiceError> {
        self.backend.forget_me(user_id, actor_id).await
    }

    async fn set_guild_isolation(
        &self,
        guild_id: &str,
        isolated: bool,
        keep_local: bool,
        actor_id: &str,
    ) -> Result<GuildIsolationRes, ServiceError> {
        self.backend
            .set_guild_isolation(guild_id, isolated, keep_local, actor_id)
            .await
    }

    async fn get_guild_isolation(&self, guild_id: &str) -> Result<GuildIsolationRes, ServiceError> {
        self.backend.get_guild_isolation(guild_id).await
    }
}

/// gRPC [`MemoryClient`] backed by `tonic`.
#[derive(Clone)]
pub struct GrpcMemoryClient {
    inner: proto::fleet::memory::v1::memory_service_client::MemoryServiceClient<Channel>,
    bearer_token: Option<String>,
}

impl fmt::Debug for GrpcMemoryClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrpcMemoryClient")
            .field("has_bearer_token", &self.bearer_token.is_some())
            .finish()
    }
}

impl GrpcMemoryClient {
    /// Connects to a remote gRPC `MemoryService` endpoint with default hardened transport settings.
    pub async fn connect(endpoint: impl Into<String>) -> Result<Self, ServiceError> {
        Self::connect_with_config(endpoint, GrpcTransportConfig::default(), None).await
    }

    /// Connects with explicit transport limits, timeouts, plaintext policy, and optional bearer token.
    pub async fn connect_with_config(
        endpoint: impl Into<String>,
        config: GrpcTransportConfig,
        bearer_token: Option<String>,
    ) -> Result<Self, ServiceError> {
        if let Some(ref token) = bearer_token {
            grpc_security::validate_bearer_token(token)?;
        }
        let endpoint = endpoint.into();
        let channel = grpc_security::connect_endpoint(&endpoint, &config).await?;
        let inner =
            proto::fleet::memory::v1::memory_service_client::MemoryServiceClient::new(channel)
                .max_decoding_message_size(config.max_decoding_message_size)
                .max_encoding_message_size(config.max_encoding_message_size);
        Ok(Self {
            inner,
            bearer_token,
        })
    }

    /// Wraps an existing `tonic` channel with default message-size limits.
    #[must_use]
    pub fn from_channel(channel: Channel) -> Self {
        let config = GrpcTransportConfig::default();
        Self {
            inner: proto::fleet::memory::v1::memory_service_client::MemoryServiceClient::new(
                channel,
            )
            .max_decoding_message_size(config.max_decoding_message_size)
            .max_encoding_message_size(config.max_encoding_message_size),
            bearer_token: None,
        }
    }
}

#[async_trait]
impl ServiceClient for GrpcMemoryClient {
    fn transport_name(&self) -> &'static str {
        "grpc"
    }

    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError> {
        let mut client = self.inner.clone();
        let req = grpc_security::prepare_request(
            proto::fleet::common::v1::HealthCheckRequest {
                caller: caller.to_owned(),
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.health_check(req).await?.into_inner();
        Ok(health_from_proto(resp))
    }
}

#[async_trait]
impl MemoryClient for GrpcMemoryClient {
    async fn remember(&self, req: RememberReq) -> Result<MemoryDto, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::memory::v1::RememberRequest {
                bot_id: req.bot_id,
                guild_id: req.guild_id,
                user_id: req.user_id,
                kind: req.kind,
                text: req.text,
                pinned: req.pinned,
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.remember(rpc_req).await?.into_inner();
        Ok(memory_from_proto(resp))
    }

    async fn recall(&self, req: RecallReq) -> Result<Vec<MemoryDto>, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::memory::v1::RecallRequest {
                guild_id: req.guild_id,
                user_id: req.user_id.unwrap_or_default(),
                bot_id: req.bot_id.unwrap_or_default(),
                query: req.query,
                limit: req.limit,
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.recall(rpc_req).await?.into_inner();
        Ok(resp.items.into_iter().map(memory_from_proto).collect())
    }

    async fn get_profile(&self, user_id: &str) -> Result<Option<ProfileDto>, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::memory::v1::GetProfileRequest {
                user_id: user_id.to_owned(),
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.get_profile(rpc_req).await?.into_inner();
        if !resp.found {
            return Ok(None);
        }
        Ok(resp.profile.map(profile_from_proto))
    }

    async fn upsert_profile(
        &self,
        profile: ProfileDto,
        actor_id: &str,
    ) -> Result<ProfileDto, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::memory::v1::UpsertProfileRequest {
                profile: Some(profile_to_proto(profile)),
                actor_id: actor_id.to_owned(),
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.upsert_profile(rpc_req).await?.into_inner();
        Ok(profile_from_proto(resp))
    }

    async fn delete_profile(&self, user_id: &str, actor_id: &str) -> Result<bool, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::memory::v1::DeleteProfileRequest {
                user_id: user_id.to_owned(),
                actor_id: actor_id.to_owned(),
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.delete_profile(rpc_req).await?.into_inner();
        Ok(resp.deleted)
    }

    async fn forget_me(&self, user_id: &str, actor_id: &str) -> Result<ForgetMeRes, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::memory::v1::ForgetMeRequest {
                user_id: user_id.to_owned(),
                actor_id: actor_id.to_owned(),
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.forget_me(rpc_req).await?.into_inner();
        Ok(ForgetMeRes {
            deleted_memories: resp.deleted_memories,
            deleted_profile: resp.deleted_profile,
            purged_conversation_rows: resp.purged_conversation_rows,
            backup_purge_queued: resp.backup_purge_queued,
        })
    }

    async fn set_guild_isolation(
        &self,
        guild_id: &str,
        isolated: bool,
        keep_local: bool,
        actor_id: &str,
    ) -> Result<GuildIsolationRes, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::memory::v1::SetGuildIsolationRequest {
                guild_id: guild_id.to_owned(),
                isolated,
                keep_local,
                actor_id: actor_id.to_owned(),
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.set_guild_isolation(rpc_req).await?.into_inner();
        Ok(GuildIsolationRes {
            guild_id: resp.guild_id,
            shared_memory_enabled: resp.shared_memory_enabled,
            affected_entries: resp.affected_entries,
        })
    }

    async fn get_guild_isolation(&self, guild_id: &str) -> Result<GuildIsolationRes, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::memory::v1::GetGuildIsolationRequest {
                guild_id: guild_id.to_owned(),
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.get_guild_isolation(rpc_req).await?.into_inner();
        Ok(GuildIsolationRes {
            guild_id: resp.guild_id,
            shared_memory_enabled: resp.shared_memory_enabled,
            affected_entries: resp.affected_entries,
        })
    }
}

/// gRPC server adapter exposing any [`MemoryBackend`] over `tonic`.
pub struct GrpcMemoryServer {
    backend: Arc<dyn MemoryBackend>,
}

impl GrpcMemoryServer {
    /// Creates a gRPC service implementation backed by `backend`.
    #[must_use]
    pub fn new(backend: Arc<dyn MemoryBackend>) -> Self {
        Self { backend }
    }

    /// Wraps this adapter in a `tonic` generated service ready for `Server::builder()`.
    ///
    /// Note: every handler fails closed with `UNAUTHENTICATED` unless paired with
    /// [`Self::into_service_with_auth`] / [`GrpcAuthInterceptor`].
    #[must_use]
    pub fn into_service(
        self,
    ) -> proto::fleet::memory::v1::memory_service_server::MemoryServiceServer<Self> {
        let config = GrpcTransportConfig::default();
        proto::fleet::memory::v1::memory_service_server::MemoryServiceServer::new(self)
            .max_decoding_message_size(config.max_decoding_message_size)
            .max_encoding_message_size(config.max_encoding_message_size)
    }

    /// Wraps this adapter with bearer-token authentication and message-size limits.
    #[must_use]
    pub fn into_service_with_auth(
        self,
        policy: Arc<GrpcAuthPolicy>,
        config: &GrpcTransportConfig,
    ) -> InterceptedService<
        proto::fleet::memory::v1::memory_service_server::MemoryServiceServer<Self>,
        GrpcAuthInterceptor,
    > {
        let svc = proto::fleet::memory::v1::memory_service_server::MemoryServiceServer::new(self)
            .max_decoding_message_size(config.max_decoding_message_size)
            .max_encoding_message_size(config.max_encoding_message_size);
        InterceptedService::new(svc, GrpcAuthInterceptor::new(policy))
    }
}

#[async_trait]
impl proto::fleet::memory::v1::memory_service_server::MemoryService for GrpcMemoryServer {
    async fn health_check(
        &self,
        request: tonic::Request<proto::fleet::common::v1::HealthCheckRequest>,
    ) -> Result<tonic::Response<proto::fleet::common::v1::HealthCheckResponse>, tonic::Status> {
        let _identity =
            grpc_security::extract_caller_identity(&request).map_err(tonic::Status::from)?;
        let health = self
            .backend
            .health_check(&request.into_inner().caller)
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(health_to_proto(&health)))
    }

    async fn remember(
        &self,
        request: tonic::Request<proto::fleet::memory::v1::RememberRequest>,
    ) -> Result<tonic::Response<proto::fleet::memory::v1::MemoryItem>, tonic::Status> {
        let identity = grpc_security::extract_caller_identity(&request)
            .map_err(tonic::Status::from)?
            .clone();
        let r = request.into_inner();
        grpc_security::verify_guild_scope(&identity, &r.guild_id).map_err(tonic::Status::from)?;
        let item = self
            .backend
            .remember(RememberReq {
                bot_id: r.bot_id,
                guild_id: r.guild_id,
                user_id: r.user_id,
                kind: r.kind,
                text: r.text,
                pinned: r.pinned,
            })
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(memory_to_proto(item)))
    }

    async fn recall(
        &self,
        request: tonic::Request<proto::fleet::memory::v1::RecallRequest>,
    ) -> Result<tonic::Response<proto::fleet::memory::v1::RecallResponse>, tonic::Status> {
        let identity = grpc_security::extract_caller_identity(&request)
            .map_err(tonic::Status::from)?
            .clone();
        let r = request.into_inner();
        grpc_security::verify_guild_scope(&identity, &r.guild_id).map_err(tonic::Status::from)?;
        let items = self
            .backend
            .recall(RecallReq {
                guild_id: r.guild_id,
                user_id: non_empty(r.user_id),
                bot_id: non_empty(r.bot_id),
                query: r.query,
                limit: r.limit,
            })
            .await
            .map_err(tonic::Status::from)?
            .into_iter()
            .map(memory_to_proto)
            .collect();
        Ok(tonic::Response::new(
            proto::fleet::memory::v1::RecallResponse { items },
        ))
    }

    async fn get_profile(
        &self,
        request: tonic::Request<proto::fleet::memory::v1::GetProfileRequest>,
    ) -> Result<tonic::Response<proto::fleet::memory::v1::GetProfileResponse>, tonic::Status> {
        let _identity =
            grpc_security::extract_caller_identity(&request).map_err(tonic::Status::from)?;
        let profile = self
            .backend
            .get_profile(&request.into_inner().user_id)
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(
            proto::fleet::memory::v1::GetProfileResponse {
                found: profile.is_some(),
                profile: profile.map(profile_to_proto),
            },
        ))
    }

    async fn upsert_profile(
        &self,
        request: tonic::Request<proto::fleet::memory::v1::UpsertProfileRequest>,
    ) -> Result<tonic::Response<proto::fleet::memory::v1::ProfileCardDto>, tonic::Status> {
        let identity = grpc_security::extract_caller_identity(&request)
            .map_err(tonic::Status::from)?
            .clone();
        grpc_security::require_global_scope(&identity).map_err(tonic::Status::from)?;
        let req = request.into_inner();
        let dto = req
            .profile
            .ok_or_else(|| tonic::Status::invalid_argument("missing profile payload"))?;
        let saved = self
            .backend
            .upsert_profile(profile_from_proto(dto), &req.actor_id)
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(profile_to_proto(saved)))
    }

    async fn delete_profile(
        &self,
        request: tonic::Request<proto::fleet::memory::v1::DeleteProfileRequest>,
    ) -> Result<tonic::Response<proto::fleet::memory::v1::DeleteProfileResponse>, tonic::Status>
    {
        let identity = grpc_security::extract_caller_identity(&request)
            .map_err(tonic::Status::from)?
            .clone();
        grpc_security::require_global_scope(&identity).map_err(tonic::Status::from)?;
        let req = request.into_inner();
        let deleted = self
            .backend
            .delete_profile(&req.user_id, &req.actor_id)
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(
            proto::fleet::memory::v1::DeleteProfileResponse { deleted },
        ))
    }

    async fn forget_me(
        &self,
        request: tonic::Request<proto::fleet::memory::v1::ForgetMeRequest>,
    ) -> Result<tonic::Response<proto::fleet::memory::v1::ForgetMeResponse>, tonic::Status> {
        let identity = grpc_security::extract_caller_identity(&request)
            .map_err(tonic::Status::from)?
            .clone();
        grpc_security::require_global_scope(&identity).map_err(tonic::Status::from)?;
        let req = request.into_inner();
        let res = self
            .backend
            .forget_me(&req.user_id, &req.actor_id)
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(
            proto::fleet::memory::v1::ForgetMeResponse {
                deleted_memories: res.deleted_memories,
                deleted_profile: res.deleted_profile,
                purged_conversation_rows: res.purged_conversation_rows,
                backup_purge_queued: res.backup_purge_queued,
            },
        ))
    }

    async fn set_guild_isolation(
        &self,
        request: tonic::Request<proto::fleet::memory::v1::SetGuildIsolationRequest>,
    ) -> Result<tonic::Response<proto::fleet::memory::v1::GuildIsolationResponse>, tonic::Status>
    {
        let identity = grpc_security::extract_caller_identity(&request)
            .map_err(tonic::Status::from)?
            .clone();
        let req = request.into_inner();
        grpc_security::verify_guild_scope(&identity, &req.guild_id).map_err(tonic::Status::from)?;
        let res = self
            .backend
            .set_guild_isolation(&req.guild_id, req.isolated, req.keep_local, &req.actor_id)
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(
            proto::fleet::memory::v1::GuildIsolationResponse {
                guild_id: res.guild_id,
                shared_memory_enabled: res.shared_memory_enabled,
                affected_entries: res.affected_entries,
            },
        ))
    }

    async fn get_guild_isolation(
        &self,
        request: tonic::Request<proto::fleet::memory::v1::GetGuildIsolationRequest>,
    ) -> Result<tonic::Response<proto::fleet::memory::v1::GuildIsolationResponse>, tonic::Status>
    {
        let identity = grpc_security::extract_caller_identity(&request)
            .map_err(tonic::Status::from)?
            .clone();
        let req = request.into_inner();
        grpc_security::verify_guild_scope(&identity, &req.guild_id).map_err(tonic::Status::from)?;
        let res = self
            .backend
            .get_guild_isolation(&req.guild_id)
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(
            proto::fleet::memory::v1::GuildIsolationResponse {
                guild_id: res.guild_id,
                shared_memory_enabled: res.shared_memory_enabled,
                affected_entries: res.affected_entries,
            },
        ))
    }
}

fn memory_to_proto(m: MemoryDto) -> proto::fleet::memory::v1::MemoryItem {
    proto::fleet::memory::v1::MemoryItem {
        id: m.id,
        scope: m.scope,
        bot_id: m.bot_id,
        kind: m.kind,
        text: m.text,
        pinned: m.pinned,
        source_guild_id: m.source_guild_id,
        source_user_id: m.source_user_id,
        review_status: m.review_status,
        created_at_unix: m.created_at_unix,
        last_recalled_at_unix: m.last_recalled_at_unix.unwrap_or(0),
    }
}

fn memory_from_proto(m: proto::fleet::memory::v1::MemoryItem) -> MemoryDto {
    MemoryDto {
        id: m.id,
        scope: m.scope,
        bot_id: m.bot_id,
        kind: m.kind,
        text: m.text,
        pinned: m.pinned,
        source_guild_id: m.source_guild_id,
        source_user_id: m.source_user_id,
        review_status: m.review_status,
        created_at_unix: m.created_at_unix,
        last_recalled_at_unix: (m.last_recalled_at_unix != 0).then_some(m.last_recalled_at_unix),
    }
}

fn profile_to_proto(p: ProfileDto) -> proto::fleet::memory::v1::ProfileCardDto {
    proto::fleet::memory::v1::ProfileCardDto {
        user_id: p.user_id,
        names: p.names,
        nicknames: p.nicknames,
        address_as: p.address_as.unwrap_or_default(),
        dialect: p.dialect.unwrap_or_default(),
        style_notes: p.style_notes,
        interests: p.interests,
        relationship_notes: p.relationship_notes.unwrap_or_default(),
        avatar_description: p.avatar_description.unwrap_or_default(),
        timezone: p.timezone.unwrap_or_default(),
        updated_at_unix: p.updated_at_unix,
    }
}

fn profile_from_proto(p: proto::fleet::memory::v1::ProfileCardDto) -> ProfileDto {
    ProfileDto {
        user_id: p.user_id,
        names: p.names,
        nicknames: p.nicknames,
        address_as: non_empty(p.address_as),
        dialect: non_empty(p.dialect),
        style_notes: p.style_notes,
        interests: p.interests,
        relationship_notes: non_empty(p.relationship_notes),
        avatar_description: non_empty(p.avatar_description),
        timezone: non_empty(p.timezone),
        updated_at_unix: p.updated_at_unix,
    }
}
