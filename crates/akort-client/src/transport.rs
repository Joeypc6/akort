use std::sync::Arc;

use crate::shadow::{ShadowBackend, ShadowControls};
use crate::{AkortClient, ClientError, GrpcTransport};

/// Selects the single `AkortClient` implementation at construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendMode {
    Shadow,
    Grpc { endpoint: String },
}

impl BackendMode {
    /// Parses the desktop `--backend shadow|grpc://host:port` flag.
    pub fn parse(flag: &str) -> Result<Self, ClientError> {
        let flag = flag.trim();
        if flag == "shadow" {
            return Ok(Self::Shadow);
        }
        if flag.starts_with("grpc://") || flag.starts_with("grpcs://") {
            return Ok(Self::Grpc {
                endpoint: flag.to_owned(),
            });
        }
        Err(ClientError::InvalidArgument(format!(
            "expected `shadow` or `grpc://host:port`, got `{flag}`"
        )))
    }
}

/// A connected backend. `shadow` is present only for the in-memory peer and never in production RPCs.
#[derive(Clone)]
pub struct ConnectedClient {
    pub client: Arc<dyn AkortClient>,
    pub shadow: Option<ShadowControls>,
}

/// Constructs the backend for `mode`. A gRPC endpoint that is down never falls back to Shadow.
pub async fn connect(mode: BackendMode) -> Result<ConnectedClient, ClientError> {
    match mode {
        BackendMode::Shadow => {
            let (backend, controls) = ShadowBackend::atlas();
            Ok(ConnectedClient {
                client: Arc::new(backend),
                shadow: Some(controls),
            })
        }
        BackendMode::Grpc { endpoint } => Ok(ConnectedClient {
            client: Arc::new(GrpcTransport::lazy(&endpoint)?),
            shadow: None,
        }),
    }
}
