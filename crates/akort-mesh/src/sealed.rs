//! S9 sealing to a peer's `sealing_x25519` key (lane C1): HKDF `akort-seal-v1`, XChaCha.
//!
//! Vault lane: `keyring` calls block on D-Bus, so the daemon's vault must run every
//! keyring get/set/delete under `tokio::task::spawn_blocking`, never on a runtime worker.

use zeroize::Zeroizing;

pub const SEAL_INFO: &[u8] = b"akort-seal-v1";

#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error("not implemented yet")]
    Unsupported,
}

pub fn seal(
    _recipient_sealing_x25519: &[u8; 32],
    _header: &[u8],
    _plaintext: &[u8],
) -> Result<Vec<u8>, SealError> {
    Err(SealError::Unsupported)
}

pub fn open(
    _sealing_x25519_secret: &Zeroizing<[u8; 32]>,
    _header: &[u8],
    _sealed: &[u8],
) -> Result<Zeroizing<Vec<u8>>, SealError> {
    Err(SealError::Unsupported)
}
