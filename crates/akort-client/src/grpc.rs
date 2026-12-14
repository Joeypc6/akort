use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::RwLock;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use tonic::metadata::MetadataValue;
use tonic::transport::{Channel, Endpoint};
use zeroize::Zeroizing;

use crate::client::{AkortClient, Inbound, Rpc, for_each_unary_rpc};
use crate::{ClientError, v1};

pub const ACTOR_HEADER: &str = "x-akort-actor";
pub const DEVICE_HEADER: &str = "x-akort-device";
pub const CREDENTIAL_HEADER: &str = "x-akort-credential";
pub const DEFAULT_OWNER_ACTOR: &str = "owner";
pub const DEFAULT_DESKTOP_DEVICE_ID: &str = "desktop-local";
pub const SESSION_TOKEN_FILE: &str = "session.token";
pub const UNIX_SOCKET_FILE: &str = "akortd.sock";

struct CredentialState {
    value: Zeroizing<String>,
    generation: u64,
}

/// Per-request gRPC authentication metadata attached to every unary and streaming RPC.
#[derive(Clone)]
pub struct GrpcAuth {
    pub actor: String,
    pub device_id: String,
    credential: Arc<RwLock<CredentialState>>,
    token_path: Option<PathBuf>,
}

impl fmt::Debug for GrpcAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrpcAuth")
            .field("actor", &self.actor)
            .field("device_id", &self.device_id)
            .field("credential", &"[REDACTED]")
            .field("token_path", &self.token_path)
            .finish()
    }
}

impl PartialEq for GrpcAuth {
    fn eq(&self, other: &Self) -> bool {
        if self.actor != other.actor
            || self.device_id != other.device_id
            || self.token_path != other.token_path
        {
            return false;
        }
        if Arc::ptr_eq(&self.credential, &other.credential) {
            return true;
        }
        let lhs = self.credential.read().value.clone();
        let rhs = other.credential.read().value.clone();
        lhs.as_str() == rhs.as_str()
    }
}

impl Eq for GrpcAuth {}

fn read_token_file(path: &Path) -> Result<Zeroizing<String>, ClientError> {
    let raw = Zeroizing::new(std::fs::read_to_string(path).map_err(|error| {
        ClientError::Unauthorized(format!(
            "cannot read token file {}: {error}",
            path.display()
        ))
    })?);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ClientError::Unauthorized(format!(
            "token file {} is empty",
            path.display()
        )));
    }
    Ok(Zeroizing::new(trimmed.to_owned()))
}

impl GrpcAuth {
    pub fn new(
        actor: impl Into<String>,
        device_id: impl Into<String>,
        credential: impl Into<String>,
    ) -> Self {
        Self {
            actor: actor.into(),
            device_id: device_id.into(),
            credential: Arc::new(RwLock::new(CredentialState {
                value: Zeroizing::new(credential.into()),
                generation: 0,
            })),
            token_path: None,
        }
    }

    pub fn owner(device_id: impl Into<String>, credential: impl Into<String>) -> Self {
        Self::new(DEFAULT_OWNER_ACTOR, device_id, credential)
    }

    pub fn from_token_file(
        path: &Path,
        actor: impl Into<String>,
        device_id: impl Into<String>,
    ) -> Result<Self, ClientError> {
        let credential = read_token_file(path)?;
        Ok(Self {
            actor: actor.into(),
            device_id: device_id.into(),
            credential: Arc::new(RwLock::new(CredentialState {
                value: credential,
                generation: 0,
            })),
            token_path: Some(path.to_path_buf()),
        })
    }

    pub fn from_state_dir(state_dir: &Path) -> Result<Self, ClientError> {
        Self::from_token_file(
            &state_dir.join(SESSION_TOKEN_FILE),
            DEFAULT_OWNER_ACTOR,
            DEFAULT_DESKTOP_DEVICE_ID,
        )
    }

    pub fn for_unix_socket(socket_path: &Path) -> Result<Self, ClientError> {
        let token_path = sibling_token_path(socket_path).ok_or_else(|| {
            ClientError::Unauthorized(format!(
                "cannot resolve sibling {SESSION_TOKEN_FILE} for {}",
                socket_path.display()
            ))
        })?;
        Self::from_token_file(&token_path, DEFAULT_OWNER_ACTOR, DEFAULT_DESKTOP_DEVICE_ID)
    }

    pub fn credential(&self) -> Zeroizing<String> {
        self.credential.read().value.clone()
    }

    pub fn token_path(&self) -> Option<&Path> {
        self.token_path.as_deref()
    }

    fn snapshot(&self) -> (Zeroizing<String>, u64) {
        let guard = self.credential.read();
        (guard.value.clone(), guard.generation)
    }

    fn generation(&self) -> u64 {
        self.credential.read().generation
    }

    pub fn reload_from_disk(&self) -> Result<bool, ClientError> {
        let Some(path) = self.token_path.as_deref() else {
            return Ok(false);
        };
        let fresh = read_token_file(path)?;
        let mut guard = self.credential.write();
        if guard.value.as_str() == fresh.as_str() {
            return Ok(false);
        }
        guard.value = fresh;
        guard.generation = guard.generation.saturating_add(1);
        Ok(true)
    }
}

pub fn sibling_token_path(socket_path: &Path) -> Option<PathBuf> {
    socket_path.parent().map(|dir| dir.join(SESSION_TOKEN_FILE))
}

/// The only tonic-aware type: forwards generated payloads unchanged, with no retries on mutation stubs.
#[derive(Clone, Debug)]
pub struct GrpcTransport {
    channel: Channel,
    endpoint: String,
    auth: Option<GrpcAuth>,
}

impl GrpcTransport {
    /// Lazily connecting transport: a down daemon surfaces per call as a transport error, never a fallback.
    pub fn lazy(endpoint: &str) -> Result<Self, ClientError> {
        Self::lazy_with_auth(endpoint, None)
    }

    pub fn lazy_with_auth(endpoint: &str, auth: Option<GrpcAuth>) -> Result<Self, ClientError> {
        if let Some(path) = unix_socket_path(endpoint)? {
            let channel = connect_unix_lazy(path)?;
            return Ok(Self {
                channel,
                endpoint: endpoint.trim().to_owned(),
                auth,
            });
        }
        let uri = http_uri(endpoint)?;
        let channel = Endpoint::from_shared(uri.clone())
            .map_err(|error| ClientError::InvalidArgument(format!("{endpoint}: {error}")))?
            .connect_lazy();
        Ok(Self {
            channel,
            endpoint: uri,
            auth,
        })
    }

    /// Builds a transport and fails unless the endpoint accepts an HTTP/2 connection now.
    pub async fn connect(endpoint: &str) -> Result<Self, ClientError> {
        Self::connect_with_auth(endpoint, None).await
    }

    pub async fn connect_with_auth(
        endpoint: &str,
        auth: Option<GrpcAuth>,
    ) -> Result<Self, ClientError> {
        if let Some(path) = unix_socket_path(endpoint)? {
            let channel = connect_unix(path).await?;
            return Ok(Self {
                channel,
                endpoint: endpoint.trim().to_owned(),
                auth,
            });
        }
        let uri = http_uri(endpoint)?;
        let channel = Endpoint::from_shared(uri.clone())
            .map_err(|error| ClientError::InvalidArgument(format!("{endpoint}: {error}")))?
            .connect()
            .await
            .map_err(|error| ClientError::Transport(format!("{uri}: {error}")))?;
        Ok(Self {
            channel,
            endpoint: uri,
            auth,
        })
    }

    pub fn with_auth(mut self, auth: GrpcAuth) -> Self {
        self.auth = Some(auth);
        self
    }

    pub fn with_auth_parts(
        mut self,
        actor: impl Into<String>,
        device_id: impl Into<String>,
        credential: impl Into<String>,
    ) -> Self {
        self.auth = Some(GrpcAuth::new(actor, device_id, credential));
        self
    }

    pub fn with_token_file(
        mut self,
        path: &Path,
        actor: impl Into<String>,
        device_id: impl Into<String>,
    ) -> Result<Self, ClientError> {
        self.auth = Some(GrpcAuth::from_token_file(path, actor, device_id)?);
        Ok(self)
    }

    pub fn auth(&self) -> Option<&GrpcAuth> {
        self.auth.as_ref()
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

pub fn unix_socket_path(endpoint: &str) -> Result<Option<PathBuf>, ClientError> {
    let trimmed = endpoint.trim();
    let Some(raw) = trimmed.strip_prefix("unix://") else {
        return Ok(None);
    };
    if raw.is_empty() || raw.starts_with('@') || raw.contains('\0') {
        return Err(ClientError::InvalidArgument(format!(
            "invalid unix socket endpoint: {endpoint}"
        )));
    }
    Ok(Some(PathBuf::from(raw)))
}

#[cfg(unix)]
fn connect_unix_lazy(socket_path: PathBuf) -> Result<Channel, ClientError> {
    let endpoint = Endpoint::try_from("http://[::]:50051")
        .map_err(|error| ClientError::InvalidArgument(format!("unix endpoint: {error}")))?;
    Ok(endpoint.connect_with_connector_lazy(tower::service_fn(
        move |_uri: tonic::transport::Uri| {
            let path = socket_path.clone();
            async move {
                let stream = tokio::net::UnixStream::connect(path).await?;
                Ok::<_, std::io::Error>(hyper_util::rt::TokioIo::new(stream))
            }
        },
    )))
}

#[cfg(not(unix))]
fn connect_unix_lazy(_socket_path: PathBuf) -> Result<Channel, ClientError> {
    Err(ClientError::InvalidArgument(
        "unix domain sockets are only supported on unix targets".into(),
    ))
}

#[cfg(unix)]
async fn connect_unix(socket_path: PathBuf) -> Result<Channel, ClientError> {
    let display = socket_path.display().to_string();
    let endpoint = Endpoint::try_from("http://[::]:50051")
        .map_err(|error| ClientError::InvalidArgument(format!("unix endpoint: {error}")))?;
    endpoint
        .connect_with_connector(tower::service_fn(move |_uri: tonic::transport::Uri| {
            let path = socket_path.clone();
            async move {
                let stream = tokio::net::UnixStream::connect(path).await?;
                Ok::<_, std::io::Error>(hyper_util::rt::TokioIo::new(stream))
            }
        }))
        .await
        .map_err(|error| ClientError::Transport(format!("unix://{display}: {error}")))
}

#[cfg(not(unix))]
async fn connect_unix(_socket_path: PathBuf) -> Result<Channel, ClientError> {
    Err(ClientError::InvalidArgument(
        "unix domain sockets are only supported on unix targets".into(),
    ))
}

fn attach_auth<T>(
    auth: Option<&GrpcAuth>,
    payload: T,
) -> Result<(tonic::Request<T>, u64), ClientError> {
    let mut request = tonic::Request::new(payload);
    let mut generation = 0u64;
    if let Some(auth) = auth {
        let (credential, cred_gen) = auth.snapshot();
        generation = cred_gen;
        for (name, value) in [
            (ACTOR_HEADER, auth.actor.as_str()),
            (DEVICE_HEADER, auth.device_id.as_str()),
        ] {
            if value.is_empty() {
                continue;
            }
            let parsed = MetadataValue::try_from(value)
                .map_err(|error| ClientError::InvalidArgument(format!("{name}: {error}")))?;
            request.metadata_mut().insert(name, parsed);
        }
        if !credential.is_empty() {
            let mut parsed = MetadataValue::try_from(credential.as_str()).map_err(|error| {
                ClientError::InvalidArgument(format!("{CREDENTIAL_HEADER}: {error}"))
            })?;
            parsed.set_sensitive(true);
            request.metadata_mut().insert(CREDENTIAL_HEADER, parsed);
        }
    }
    Ok((request, generation))
}

/// Maps the desktop `grpc://host:port` form to tonic's `http://host:port`.
pub fn http_uri(endpoint: &str) -> Result<String, ClientError> {
    let trimmed = endpoint.trim();
    if let Some(rest) = trimmed.strip_prefix("grpc://") {
        return Ok(format!("http://{rest}"));
    }
    if let Some(rest) = trimmed.strip_prefix("grpcs://") {
        return Ok(format!("https://{rest}"));
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Ok(trimmed.to_owned());
    }
    Err(ClientError::InvalidArgument(format!(
        "unsupported endpoint scheme: {endpoint}"
    )))
}

macro_rules! impl_grpc_client {
    ($( $module:ident :: $client:ident { $( $method:ident ( $req:ident ) -> $resp:ident ; )* } )*) => {
        impl AkortClient for GrpcTransport {
            $($(
                fn $method(&self, request: v1::$req) -> Rpc<v1::$resp> {
                    let mut stub = v1::$module::$client::new(self.channel.clone());
                    let auth = self.auth.clone();
                    Box::pin(async move {
                        let retry_payload = auth
                            .as_ref()
                            .filter(|a| a.token_path().is_some())
                            .map(|_| request.clone());
                        let (req, sent_gen) = attach_auth(auth.as_ref(), request)?;
                        match stub.$method(req).await {
                            Ok(response) => Ok(response.into_inner()),
                            Err(status)
                                if status.code() == tonic::Code::Unauthenticated
                                    && retry_payload.is_some() =>
                            {
                                let auth_ref = auth.as_ref().expect("retry_payload implies auth");
                                let reloaded = auth_ref.reload_from_disk().unwrap_or(false);
                                if reloaded || auth_ref.generation() != sent_gen {
                                    let payload = retry_payload.expect("checked is_some");
                                    let (retry_req, _) = attach_auth(Some(auth_ref), payload)?;
                                    stub.$method(retry_req)
                                        .await
                                        .map(tonic::Response::into_inner)
                                        .map_err(ClientError::from)
                                } else {
                                    Err(ClientError::from(status))
                                }
                            }
                            Err(status) => Err(ClientError::from(status)),
                        }
                    })
                }
            )*)*

            fn sync_events(&self, outbound: ReceiverStream<v1::ClientFrame>) -> Rpc<Inbound> {
                let mut stub =
                    v1::event_stream_service_client::EventStreamServiceClient::new(self.channel.clone());
                let auth = self.auth.clone();
                Box::pin(async move {
                    if let Some(auth_ref) = auth.as_ref() {
                        let _ = auth_ref.reload_from_disk();
                    }
                    let (request, _) = attach_auth(auth.as_ref(), outbound)?;
                    let inbound = stub
                        .sync_events(request)
                        .await
                        .map_err(ClientError::from)?
                        .into_inner()
                        .map(|frame| frame.map_err(ClientError::from));
                    Ok(Box::pin(inbound) as Inbound)
                })
            }
        }
    };
}
for_each_unary_rpc!(impl_grpc_client);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_socket_path_parses_and_rejects_abstract_or_empty() {
        assert_eq!(
            unix_socket_path("unix:///tmp/akort/akortd.sock").unwrap(),
            Some(PathBuf::from("/tmp/akort/akortd.sock"))
        );
        assert_eq!(unix_socket_path("grpc://127.0.0.1:50051").unwrap(), None);
        assert!(unix_socket_path("unix://").is_err());
        assert!(unix_socket_path("unix://@abstract").is_err());
        assert!(unix_socket_path("unix:///tmp/bad\0sock").is_err());
    }

    #[test]
    fn attach_auth_sets_all_three_headers_and_marks_credential_sensitive() {
        let auth = GrpcAuth::owner("desktop-local", "secret-token");
        let (req, _) = attach_auth(Some(&auth), ()).unwrap();
        assert_eq!(
            req.metadata()
                .get(ACTOR_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("owner")
        );
        assert_eq!(
            req.metadata()
                .get(DEVICE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("desktop-local")
        );
        let cred = req.metadata().get(CREDENTIAL_HEADER).expect("credential");
        assert_eq!(cred.to_str().ok(), Some("secret-token"));
        assert!(cred.is_sensitive(), "credential metadata must be sensitive");
    }

    #[test]
    fn grpc_auth_debug_redacts_credential() {
        let secret = "super-secret-bearer-token-987654";
        let auth = GrpcAuth::owner("desktop-local", secret);
        let formatted = format!("{auth:?}");
        assert!(
            !formatted.contains(secret),
            "Debug output must never leak credential: {formatted}"
        );
        assert!(
            formatted.contains("[REDACTED]"),
            "Debug output should include [REDACTED]: {formatted}"
        );
    }

    #[test]
    fn grpc_auth_loads_trimmed_session_token_reloads_and_rejects_empty() {
        let dir = std::env::temp_dir().join(format!("akort-auth-test-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let token_path = dir.join(SESSION_TOKEN_FILE);
        std::fs::write(&token_path, "  tok-12345 \n").unwrap();

        let from_dir = GrpcAuth::from_state_dir(&dir).unwrap();
        assert_eq!(from_dir.actor, DEFAULT_OWNER_ACTOR);
        assert_eq!(from_dir.device_id, DEFAULT_DESKTOP_DEVICE_ID);
        assert_eq!(from_dir.credential().as_str(), "tok-12345");
        assert_eq!(from_dir.token_path(), Some(token_path.as_path()));

        let from_sock = GrpcAuth::for_unix_socket(&dir.join(UNIX_SOCKET_FILE)).unwrap();
        assert_eq!(from_sock, from_dir);

        assert!(!from_dir.reload_from_disk().unwrap());
        std::fs::write(&token_path, "tok-rotated-999\n").unwrap();
        assert!(from_dir.reload_from_disk().unwrap());
        assert_eq!(from_dir.credential().as_str(), "tok-rotated-999");

        std::fs::write(&token_path, "   \n").unwrap();
        assert!(matches!(
            GrpcAuth::from_state_dir(&dir),
            Err(ClientError::Unauthorized(_))
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
