//! C2 · S9 leases and fences: `LeaseStore::checkout` is the only API that returns token bytes.

use std::sync::Arc;

use zeroize::Zeroizing;

use super::ConnCtx;
use crate::Io;
use crate::daemon::AkortDaemon;
use crate::error::DaemonError;
use crate::v1;

/// Token bytes valid for one use; produced only by `LeaseStore::checkout` after the fence re-check.
#[derive(Debug)]
pub struct LeaseGuard {
    token: Zeroizing<Vec<u8>>,
}

impl LeaseGuard {
    pub fn token(&self) -> &[u8] {
        &self.token
    }
}

#[derive(Debug, Default)]
pub struct LeaseStore;

impl LeaseStore {
    pub fn new() -> Self {
        Self
    }

    /// Re-validates `(owner_epoch, grant_generation, token_generation)` and tombstones under the account lock.
    pub fn checkout<'a>(
        &'a self,
        _account_key: &'a str,
        _purpose: &'a str,
    ) -> Io<'a, Result<LeaseGuard, DaemonError>> {
        Box::pin(async { Err(DaemonError::Unsupported("checkout".into())) })
    }
}

pub async fn push_credential_lease(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::PushCredentialLeaseRequest,
) -> Result<v1::Receipt, DaemonError> {
    Err(DaemonError::Unsupported("push_credential_lease".into()))
}

pub async fn request_access_token(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::RequestAccessTokenRequest,
) -> Result<v1::RequestAccessTokenResponse, DaemonError> {
    Err(DaemonError::Unsupported("request_access_token".into()))
}

pub async fn revoke_token_lease(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::RevokeTokenLeaseRequest,
) -> Result<v1::Receipt, DaemonError> {
    Err(DaemonError::Unsupported("revoke_token_lease".into()))
}

pub async fn set_credential_share(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::SetCredentialShareRequest,
) -> Result<v1::Receipt, DaemonError> {
    Err(DaemonError::Unsupported("set_credential_share".into()))
}

pub async fn list_credential_grants(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::ListCredentialGrantsRequest,
) -> Result<v1::ListCredentialGrantsResponse, DaemonError> {
    Err(DaemonError::Unsupported("list_credential_grants".into()))
}
