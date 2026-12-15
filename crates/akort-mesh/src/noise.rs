//! S1 Noise IK stream (lane T1). Handshake payloads must be empty; no XX fallback.

use tokio::io::{AsyncRead, AsyncWrite};
use zeroize::Zeroizing;

pub const NOISE_PARAMS: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";

#[derive(Debug, thiserror::Error)]
pub enum NoiseError {
    #[error("not implemented yet")]
    Unsupported,
}

pub struct StaticKeypair {
    pub private: Zeroizing<[u8; 32]>,
    pub public: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeHash(pub [u8; 32]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoiseSession {
    pub remote_static: [u8; 32],
    pub handshake_hash: HandshakeHash,
}

pub struct NoiseStream<S> {
    inner: S,
}

impl<S> NoiseStream<S> {
    pub fn get_ref(&self) -> &S {
        &self.inner
    }
}

pub async fn initiate<S: AsyncRead + AsyncWrite + Unpin>(
    _io: S,
    _local: &StaticKeypair,
    _remote_static: &[u8; 32],
) -> Result<(NoiseStream<S>, NoiseSession), NoiseError> {
    Err(NoiseError::Unsupported)
}

pub async fn respond<S: AsyncRead + AsyncWrite + Unpin>(
    _io: S,
    _local: &StaticKeypair,
) -> Result<(NoiseStream<S>, NoiseSession), NoiseError> {
    Err(NoiseError::Unsupported)
}
