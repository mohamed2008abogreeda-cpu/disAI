//! Authentication, authorization, and transport hardening for gRPC adapters.
//!
//! All gRPC server adapters fail closed unless a verified [`CallerIdentity`] is
//! injected into the request extensions by [`GrpcAuthInterceptor`].

use crate::ServiceError;
use std::fmt;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;
use tonic::metadata::{MetadataMap, MetadataValue};
use tonic::service::Interceptor;
use tonic::transport::{Channel, Endpoint, Server};
use tonic::{Request, Status};

/// Minimum length in bytes required for configured inter-service bearer tokens.
pub const MIN_SERVICE_TOKEN_LEN: usize = 32;

/// Default per-RPC timeout when connecting a gRPC client.
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(10);

/// Default TCP/HTTP2 connect timeout when connecting a gRPC client.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Default maximum decoding message size (4 MiB).
pub const DEFAULT_MAX_DECODING_MESSAGE_SIZE: usize = 4 * 1024 * 1024;

/// Default maximum encoding message size (4 MiB).
pub const DEFAULT_MAX_ENCODING_MESSAGE_SIZE: usize = 4 * 1024 * 1024;

/// Verified identity attached to gRPC requests by [`GrpcAuthInterceptor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerIdentity {
    /// Authenticated caller service identifier (e.g., `"dashboard-api"`, `"fleet"`).
    pub service_id: String,
    /// Authenticated actor identifier on whose behalf the call is made.
    pub actor_id: String,
    /// Optional guild restriction; when set, guild-scoped RPCs must match this ID.
    pub guild_scope: Option<String>,
}

/// Transport hardening settings shared by gRPC clients and servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcTransportConfig {
    /// Maximum duration allowed for an individual RPC.
    pub rpc_timeout: Duration,
    /// Maximum duration allowed to establish the underlying connection.
    pub connect_timeout: Duration,
    /// Maximum incoming protobuf frame size in bytes.
    pub max_decoding_message_size: usize,
    /// Maximum outgoing protobuf frame size in bytes.
    pub max_encoding_message_size: usize,
    /// Explicitly permits plaintext `http://` endpoints (dev/loopback tests only).
    pub allow_insecure_plaintext: bool,
}

impl Default for GrpcTransportConfig {
    fn default() -> Self {
        Self {
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            max_decoding_message_size: DEFAULT_MAX_DECODING_MESSAGE_SIZE,
            max_encoding_message_size: DEFAULT_MAX_ENCODING_MESSAGE_SIZE,
            allow_insecure_plaintext: false,
        }
    }
}

impl GrpcTransportConfig {
    /// Validates that timeouts and message-size limits are non-zero.
    pub fn validate(&self) -> Result<(), ServiceError> {
        if self.rpc_timeout.is_zero() {
            return Err(ServiceError::InvalidArgument(
                "grpc rpc_timeout must be greater than zero".to_owned(),
            ));
        }
        if self.connect_timeout.is_zero() {
            return Err(ServiceError::InvalidArgument(
                "grpc connect_timeout must be greater than zero".to_owned(),
            ));
        }
        if self.max_decoding_message_size == 0 {
            return Err(ServiceError::InvalidArgument(
                "grpc max_decoding_message_size must be greater than zero".to_owned(),
            ));
        }
        if self.max_encoding_message_size == 0 {
            return Err(ServiceError::InvalidArgument(
                "grpc max_encoding_message_size must be greater than zero".to_owned(),
            ));
        }
        Ok(())
    }

    /// Validates config and returns a `tonic` [`Server`] with `rpc_timeout` applied.
    pub fn server_builder(&self) -> Result<Server, ServiceError> {
        self.validate()?;
        Ok(Server::builder().timeout(self.rpc_timeout))
    }

    /// Validates endpoint scheme against [`Self::allow_insecure_plaintext`].
    ///
    /// Note: establishing real TLS connections for `https://` endpoints requires
    /// enabling `tonic`'s TLS feature in a follow-up `Cargo.lock` change.
    pub fn validate_endpoint(&self, endpoint: &str) -> Result<(), ServiceError> {
        let trimmed = endpoint.trim();
        if trimmed.is_empty() {
            return Err(ServiceError::InvalidArgument(
                "grpc endpoint must not be empty".to_owned(),
            ));
        }
        if trimmed.starts_with("https://") {
            return Ok(());
        }
        if trimmed.starts_with("http://") {
            if self.allow_insecure_plaintext {
                return Ok(());
            }
            return Err(ServiceError::InvalidArgument(
                "plaintext http:// gRPC endpoint rejected; use https:// or explicitly set allow_insecure_plaintext for dev/test".to_owned(),
            ));
        }
        Err(ServiceError::InvalidArgument(
            "grpc endpoint must use https:// (or http:// when allow_insecure_plaintext is true)"
                .to_owned(),
        ))
    }
}

/// Configured bearer-token authentication policy for gRPC server adapters.
#[derive(Clone)]
pub struct GrpcAuthPolicy {
    tokens: Vec<(String, CallerIdentity)>,
}

impl fmt::Debug for GrpcAuthPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrpcAuthPolicy")
            .field("binding_count", &self.tokens.len())
            .field("tokens", &"<redacted>")
            .finish()
    }
}

impl GrpcAuthPolicy {
    /// Creates a new fail-closed auth policy from `(bearer_token, CallerIdentity)` pairs.
    pub fn new(bindings: Vec<(String, CallerIdentity)>) -> Result<Self, ServiceError> {
        if bindings.is_empty() {
            return Err(ServiceError::InvalidArgument(
                "grpc auth policy requires at least one bearer token binding".to_owned(),
            ));
        }

        let mut seen: Vec<&str> = Vec::with_capacity(bindings.len());
        for (token, identity) in &bindings {
            if token.len() < MIN_SERVICE_TOKEN_LEN {
                return Err(ServiceError::InvalidArgument(format!(
                    "grpc bearer token must be at least {MIN_SERVICE_TOKEN_LEN} bytes"
                )));
            }
            if token.bytes().any(|b| !b.is_ascii_graphic()) {
                return Err(ServiceError::InvalidArgument(
                    "grpc bearer token must contain only printable ASCII characters".to_owned(),
                ));
            }
            if identity.service_id.trim().is_empty() || identity.actor_id.trim().is_empty() {
                return Err(ServiceError::InvalidArgument(
                    "caller identity service_id and actor_id must not be empty".to_owned(),
                ));
            }
            if identity
                .guild_scope
                .as_deref()
                .is_some_and(|g| g.trim().is_empty())
            {
                return Err(ServiceError::InvalidArgument(
                    "caller identity guild_scope must not be empty or whitespace".to_owned(),
                ));
            }
            if seen
                .iter()
                .any(|existing| constant_time_eq(existing.as_bytes(), token.as_bytes()))
            {
                return Err(ServiceError::InvalidArgument(
                    "duplicate grpc bearer token in auth policy".to_owned(),
                ));
            }
            seen.push(token.as_str());
        }

        Ok(Self { tokens: bindings })
    }

    /// Verifies `authorization: Bearer <token>` in incoming gRPC metadata.
    ///
    /// Scans every configured binding with constant-time comparison so timing
    /// does not reveal which entry matched.
    pub fn verify_metadata(&self, metadata: &MetadataMap) -> Result<CallerIdentity, ServiceError> {
        let mut headers = metadata.get_all("authorization").iter();
        let header = headers.next().ok_or_else(|| {
            ServiceError::Unauthenticated("missing authorization metadata".to_owned())
        })?;
        if headers.next().is_some() {
            return Err(ServiceError::Unauthenticated(
                "multiple authorization headers are not allowed".to_owned(),
            ));
        }
        let raw = header.to_str().map_err(|_| {
            ServiceError::Unauthenticated("invalid authorization metadata encoding".to_owned())
        })?;
        let presented = raw.strip_prefix("Bearer ").ok_or_else(|| {
            ServiceError::Unauthenticated("authorization header must use Bearer scheme".to_owned())
        })?;
        if presented.is_empty() || presented.bytes().any(|b| !b.is_ascii_graphic()) {
            return Err(ServiceError::Unauthenticated(
                "malformed bearer token".to_owned(),
            ));
        }

        let mut matched_idx: Option<usize> = None;
        for (idx, (expected, _identity)) in self.tokens.iter().enumerate() {
            if constant_time_eq(expected.as_bytes(), presented.as_bytes()) {
                matched_idx = Some(idx);
            }
        }

        matched_idx
            .and_then(|idx| self.tokens.get(idx))
            .map(|(_, identity)| identity.clone())
            .ok_or_else(|| ServiceError::Unauthenticated("invalid bearer token".to_owned()))
    }
}

/// Tonic interceptor verifying bearer tokens and attaching [`CallerIdentity`].
#[derive(Debug, Clone)]
pub struct GrpcAuthInterceptor {
    policy: Arc<GrpcAuthPolicy>,
}

impl GrpcAuthInterceptor {
    /// Creates a new interceptor backed by `policy`.
    #[must_use]
    pub fn new(policy: Arc<GrpcAuthPolicy>) -> Self {
        Self { policy }
    }
}

impl Interceptor for GrpcAuthInterceptor {
    fn call(&mut self, mut request: Request<()>) -> Result<Request<()>, Status> {
        let identity = self
            .policy
            .verify_metadata(request.metadata())
            .map_err(Status::from)?;
        request.extensions_mut().insert(identity);
        Ok(request)
    }
}

/// Extracts the verified [`CallerIdentity`] injected by [`GrpcAuthInterceptor`].
///
/// Always fails closed with `UNAUTHENTICATED` when missing.
pub fn extract_caller_identity<T>(request: &Request<T>) -> Result<&CallerIdentity, ServiceError> {
    request
        .extensions()
        .get::<CallerIdentity>()
        .ok_or_else(|| ServiceError::Unauthenticated("missing verified caller identity".to_owned()))
}

/// Extracts the verified [`CallerIdentity`] and inner payload without cloning.
///
/// Always fails closed with `UNAUTHENTICATED` when missing.
pub fn extract_identity_and_inner<T>(
    request: Request<T>,
) -> Result<(CallerIdentity, T), ServiceError> {
    let (_metadata, mut extensions, inner) = request.into_parts();
    let identity = extensions.remove::<CallerIdentity>().ok_or_else(|| {
        ServiceError::Unauthenticated("missing verified caller identity".to_owned())
    })?;
    Ok((identity, inner))
}

/// Enforces `identity.guild_scope` for RPCs targeting a specific guild.
pub fn verify_guild_scope(identity: &CallerIdentity, guild_id: &str) -> Result<(), ServiceError> {
    if guild_id.trim().is_empty() {
        return Err(ServiceError::InvalidArgument(
            "guild_id must not be empty or whitespace".to_owned(),
        ));
    }
    if let Some(allowed) = identity.guild_scope.as_deref() {
        if !constant_time_eq(allowed.as_bytes(), guild_id.as_bytes()) {
            return Err(ServiceError::PermissionDenied(
                "caller identity is not authorized for target guild".to_owned(),
            ));
        }
    }
    Ok(())
}

/// Enforces `identity.guild_scope` for RPCs with an optional guild identifier.
pub fn verify_optional_guild_scope(
    identity: &CallerIdentity,
    guild_id: Option<&str>,
) -> Result<(), ServiceError> {
    if let Some(target) = guild_id {
        if target.trim().is_empty() {
            return Err(ServiceError::InvalidArgument(
                "guild_id must not be empty or whitespace".to_owned(),
            ));
        }
    }
    if let Some(allowed) = identity.guild_scope.as_deref() {
        let Some(target) = guild_id else {
            return Err(ServiceError::PermissionDenied(
                "guild-scoped caller must specify its authorized guild".to_owned(),
            ));
        };
        if !constant_time_eq(allowed.as_bytes(), target.as_bytes()) {
            return Err(ServiceError::PermissionDenied(
                "caller identity is not authorized for target guild".to_owned(),
            ));
        }
    }
    Ok(())
}

/// Rejects guild-scoped callers from invoking global/cross-guild mutations.
pub fn require_global_scope(identity: &CallerIdentity) -> Result<(), ServiceError> {
    if identity.guild_scope.is_some() {
        return Err(ServiceError::PermissionDenied(
            "guild-scoped caller is not authorized for global operation".to_owned(),
        ));
    }
    Ok(())
}

/// Constant-time byte-slice comparison using XOR accumulation over full length.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let lhs = a.get(i).copied().unwrap_or(0);
        let rhs = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(lhs ^ rhs);
    }
    black_box(diff) == 0
}

/// Validates a client bearer token before attaching it to outgoing requests.
pub(crate) fn validate_bearer_token(token: &str) -> Result<(), ServiceError> {
    if token.is_empty() || token.bytes().any(|b| !b.is_ascii_graphic()) {
        return Err(ServiceError::InvalidArgument(
            "grpc bearer token must be non-empty printable ASCII".to_owned(),
        ));
    }
    Ok(())
}

/// Builds a `tonic::Request` with optional `authorization: Bearer <token>` metadata.
pub(crate) fn prepare_request<T>(
    payload: T,
    bearer_token: Option<&str>,
) -> Result<Request<T>, ServiceError> {
    let mut req = Request::new(payload);
    if let Some(token) = bearer_token {
        validate_bearer_token(token)?;
        let header_value = format!("Bearer {token}");
        let meta = MetadataValue::try_from(header_value)
            .map_err(|_| ServiceError::InvalidArgument("invalid bearer token header".to_owned()))?;
        req.metadata_mut().insert("authorization", meta);
    }
    Ok(req)
}

/// Connects a hardened `tonic` channel applying config validation, scheme checks, and timeouts.
pub(crate) async fn connect_endpoint(
    endpoint: &str,
    config: &GrpcTransportConfig,
) -> Result<Channel, ServiceError> {
    config.validate()?;
    let trimmed = endpoint.trim();
    config.validate_endpoint(trimmed)?;
    Endpoint::from_shared(trimmed.to_owned())
        .map_err(|e| ServiceError::InvalidArgument(e.to_string()))?
        .connect_timeout(config.connect_timeout)
        .timeout(config.rpc_timeout)
        .connect()
        .await
        .map_err(|e| ServiceError::Transport(e.to_string()))
}
