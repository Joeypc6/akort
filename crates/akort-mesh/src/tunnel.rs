//! Coordination v3 tunnel client with S4 delivery rules (lane T9).

use zeroize::Zeroizing;

#[derive(Debug, thiserror::Error)]
pub enum TunnelError {
    #[error("not implemented yet")]
    Unsupported,
}

pub struct TunnelConfig {
    pub url: String,
    pub environment_id: String,
    pub node_signing_key: Zeroizing<[u8; 32]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelEvent {
    Welcome {
        relay_instance_id: String,
    },
    Data {
        session_id: String,
        source_node: String,
        seq: u64,
        ciphertext: Vec<u8>,
    },
    Closed,
}

pub struct TunnelClient {
    _config: TunnelConfig,
}

impl TunnelClient {
    pub async fn connect(_config: TunnelConfig) -> Result<Self, TunnelError> {
        Err(TunnelError::Unsupported)
    }

    pub async fn send_data(
        &mut self,
        _session_id: &str,
        _dest_node: &str,
        _ciphertext: &[u8],
    ) -> Result<(), TunnelError> {
        Err(TunnelError::Unsupported)
    }

    pub async fn ack(&mut self, _seq: u64) -> Result<(), TunnelError> {
        Err(TunnelError::Unsupported)
    }

    pub async fn recv(&mut self) -> Result<TunnelEvent, TunnelError> {
        Err(TunnelError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio_tungstenite::tungstenite::Error;

    #[tokio::test]
    async fn tunnel_wss_is_supported_with_ring_rustls() {
        let config = rustls::ClientConfig::builder_with_provider(crate::tls::crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("ring supports TLS 1.3")
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        let connector = tokio_tungstenite::Connector::Rustls(Arc::new(config));
        let err = tokio_tungstenite::connect_async_tls_with_config(
            "wss://127.0.0.1:1/v3/tunnel",
            None,
            false,
            Some(connector),
        )
        .await
        .expect_err("nothing listens on port 1");
        assert!(
            matches!(err, Error::Io(_)),
            "wss must reach the socket: {err:?}"
        );
    }
}
