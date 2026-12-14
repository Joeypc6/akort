use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::grpc::{
    DEFAULT_DESKTOP_DEVICE_ID, DEFAULT_OWNER_ACTOR, GrpcAuth, UNIX_SOCKET_FILE, sibling_token_path,
    unix_socket_path,
};
use crate::shadow::{ShadowBackend, ShadowControls};
use crate::{AkortClient, ClientError, GrpcTransport};

/// Selects the single `AkortClient` implementation at construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendMode {
    Shadow,
    Grpc { endpoint: String },
    Unix { path: PathBuf },
}

impl BackendMode {
    /// Builds the local daemon Unix domain socket endpoint inside `state_dir`.
    pub fn local_unix(state_dir: &Path) -> Self {
        Self::Unix {
            path: state_dir.join(UNIX_SOCKET_FILE),
        }
    }

    /// Parses the desktop `--backend shadow|unix:///path/to/akortd.sock|grpc://host:port` flag.
    pub fn parse(flag: &str) -> Result<Self, ClientError> {
        let flag = flag.trim();
        if flag == "shadow" {
            return Ok(Self::Shadow);
        }
        if let Some(path) = unix_socket_path(flag)? {
            return Ok(Self::Unix { path });
        }
        if flag.starts_with("grpc://") || flag.starts_with("grpcs://") {
            return Ok(Self::Grpc {
                endpoint: flag.to_owned(),
            });
        }
        Err(ClientError::InvalidArgument(format!(
            "expected `shadow`, `unix:///path/to/akortd.sock`, or `grpc://host:port`, got `{flag}`"
        )))
    }

    /// Connects this backend, loading `token_file` or a sibling `session.token` for UDS.
    pub async fn connect_with_token_file(
        self,
        token_file: Option<&Path>,
        actor: &str,
        device_id: &str,
    ) -> Result<ConnectedClient, ClientError> {
        let auth = match (&self, token_file) {
            (Self::Shadow, _) => Some(GrpcAuth::new(actor, device_id, "")),
            (_, Some(path)) => Some(GrpcAuth::from_token_file(path, actor, device_id)?),
            (Self::Unix { path }, None) => match sibling_token_path(path) {
                Some(sibling) if sibling.exists() => {
                    Some(GrpcAuth::from_token_file(&sibling, actor, device_id)?)
                }
                _ => None,
            },
            (Self::Grpc { .. }, None) => None,
        };
        connect_with_auth(self, auth).await
    }
}

/// A connected backend. `shadow` is present only for the in-memory peer and never in production RPCs.
#[derive(Clone)]
pub struct ConnectedClient {
    pub client: Arc<dyn AkortClient>,
    pub shadow: Option<ShadowControls>,
}

/// Constructs the backend for `mode` with optional per-request gRPC auth headers.
pub async fn connect_with_auth(
    mode: BackendMode,
    auth: Option<GrpcAuth>,
) -> Result<ConnectedClient, ClientError> {
    match mode {
        BackendMode::Shadow => {
            let (mut backend, controls) = ShadowBackend::atlas();
            if let Some(auth) = auth
                && !auth.device_id.is_empty()
            {
                backend = backend.with_device_id(auth.device_id);
            }
            Ok(ConnectedClient {
                client: Arc::new(backend),
                shadow: Some(controls),
            })
        }
        BackendMode::Grpc { endpoint } => Ok(ConnectedClient {
            client: Arc::new(GrpcTransport::lazy_with_auth(&endpoint, auth)?),
            shadow: None,
        }),
        BackendMode::Unix { path } => {
            let endpoint = format!("unix://{}", path.display());
            Ok(ConnectedClient {
                client: Arc::new(GrpcTransport::connect_with_auth(&endpoint, auth).await?),
                shadow: None,
            })
        }
    }
}

/// Constructs the backend for `mode`. A gRPC endpoint that is down never falls back to Shadow.
pub async fn connect(mode: BackendMode) -> Result<ConnectedClient, ClientError> {
    mode.connect_with_token_file(None, DEFAULT_OWNER_ACTOR, DEFAULT_DESKTOP_DEVICE_ID)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_mode_parses_shadow_unix_and_grpc() {
        assert_eq!(BackendMode::parse("shadow").unwrap(), BackendMode::Shadow);
        assert_eq!(
            BackendMode::parse("unix:///tmp/akort/akortd.sock").unwrap(),
            BackendMode::Unix {
                path: PathBuf::from("/tmp/akort/akortd.sock"),
            }
        );
        assert_eq!(
            BackendMode::local_unix(Path::new("/var/lib/akort")),
            BackendMode::Unix {
                path: PathBuf::from("/var/lib/akort/akortd.sock"),
            }
        );
        assert_eq!(
            BackendMode::parse("grpc://127.0.0.1:50051").unwrap(),
            BackendMode::Grpc {
                endpoint: "grpc://127.0.0.1:50051".to_owned(),
            }
        );
        assert!(BackendMode::parse("unix://").is_err());
        assert!(BackendMode::parse("unix://@abstract").is_err());
        assert!(BackendMode::parse("http://127.0.0.1:50051").is_err());
    }
}
