//! S1 pinned TLS 1.3 (lane T2): leaf, SPKI-rollover verifier, RFC 9266 exporter.

use std::sync::Arc;

use zeroize::Zeroizing;

pub const ALPN_H2: &[u8] = b"h2";
pub const ALPN_MESH: &[u8] = b"akort-mesh/1";
pub const EXPORTER_LABEL: &[u8] = b"EXPORTER-Channel-Binding";

#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    #[error("not implemented yet")]
    Unsupported,
}

pub struct LeafIdentity {
    pub cert_der: Vec<u8>,
    pub key_der: Zeroizing<Vec<u8>>,
    pub spki_sha256: [u8; 32],
}

/// Decides whether a presented SPKI digest is currently covered by a signed rotation record.
pub trait SpkiPolicy: Send + Sync + std::fmt::Debug {
    fn accepts(&self, spki_sha256: &[u8; 32], now_ms: u64) -> bool;
}

/// The single ring `CryptoProvider` every mesh TLS config uses; aws-lc is excluded.
pub fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    // rustls 0.23.48 deprecates ring only for lacking post-quantum key exchange.
    #[allow(deprecated)]
    Arc::new(rustls::crypto::ring::default_provider())
}

pub fn generate_leaf(_subject_alt_names: &[String]) -> Result<LeafIdentity, TlsError> {
    Err(TlsError::Unsupported)
}

pub fn spki_sha256(_cert_der: &[u8]) -> Result<[u8; 32], TlsError> {
    Err(TlsError::Unsupported)
}

pub fn server_config(
    _leaf: &LeafIdentity,
    _alpn: &[&[u8]],
) -> Result<Arc<rustls::ServerConfig>, TlsError> {
    Err(TlsError::Unsupported)
}

pub fn pinned_client_config(
    _policy: Arc<dyn SpkiPolicy>,
    _alpn: &[&[u8]],
) -> Result<Arc<rustls::ClientConfig>, TlsError> {
    Err(TlsError::Unsupported)
}

/// RFC 9266 `tls-exporter` channel binding (32 bytes).
pub fn tls_exporter<D>(_conn: &rustls::ConnectionCommon<D>) -> Result<[u8; 32], TlsError> {
    Err(TlsError::Unsupported)
}
