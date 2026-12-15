//! S2 RFC 9382 SPAKE2-P256-SHA256-HKDF-HMAC pairing and code codecs (lane T3).

use zeroize::Zeroizing;

use crate::canon::{CanonicalMessage, JoinerKind};

pub const SUITE: &str = "SPAKE2-P256-SHA256-HKDF-HMAC";

#[derive(Debug, thiserror::Error)]
pub enum PakeError {
    #[error("not implemented yet")]
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Joiner,
    Origin,
}

pub struct Spake2 {
    _role: Role,
}

pub struct PakeKeys {
    pub confirm_mine: [u8; 32],
    pub confirm_peer: [u8; 32],
    pub k_j2o: Zeroizing<[u8; 32]>,
    pub k_o2j: Zeroizing<[u8; 32]>,
    pub transcript_sha256: [u8; 32],
}

/// `LLLLLLLL-SSSSSSSSSS`: a 40-bit public locator and a 50-bit secret.
pub struct TypedCode {
    pub locator: String,
    pub secret: Zeroizing<Vec<u8>>,
}

pub fn identity_a(kind: JoinerKind) -> Vec<u8> {
    format!("akort-pair-v1/joiner/{}", kind.as_str()).into_bytes()
}

pub fn identity_b(origin_env_id: &str) -> Vec<u8> {
    format!("akort-pair-v1/origin/{origin_env_id}").into_bytes()
}

/// `w = wide_reduce(HKDF(secret, salt=pake_salt, "akort-pair-v1 w", 64))`.
pub struct PasswordScalar {
    _scalar: Zeroizing<[u8; 32]>,
}

pub fn password_scalar(_secret: &[u8], _pake_salt: &[u8]) -> Result<PasswordScalar, PakeError> {
    Err(PakeError::Unsupported)
}

impl Spake2 {
    /// Computes this side's share from `w` alone; a typed-code joiner learns
    /// `origin_env_id` (and so `identity_b`) only from `PairStartResponse`.
    pub fn start(_role: Role, _w: &PasswordScalar) -> Result<(Self, Vec<u8>), PakeError> {
        Err(PakeError::Unsupported)
    }

    /// Builds the RFC 9382 transcript over `A, B, pA, pB, K, w` and derives keys under `aad`.
    pub fn finish(
        self,
        _identity_a: &[u8],
        _identity_b: &[u8],
        _peer_share: &[u8],
        _aad: &CanonicalMessage,
    ) -> Result<PakeKeys, PakeError> {
        Err(PakeError::Unsupported)
    }
}

pub fn parse_typed_code(_code: &str) -> Result<TypedCode, PakeError> {
    Err(PakeError::Unsupported)
}

pub fn format_typed_code(_code: &TypedCode) -> Result<String, PakeError> {
    Err(PakeError::Unsupported)
}
