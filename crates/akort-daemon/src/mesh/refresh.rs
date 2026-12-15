//! C3 · S9 account lock, refresh marker, `RequestAccessToken` brokering and owner transfer.

use std::sync::Arc;

use super::ConnCtx;
use crate::daemon::AkortDaemon;
use crate::error::DaemonError;
use crate::v1;

/// Serializes refresh, lease issuance and transfer per account.
#[derive(Debug, Default)]
pub struct AccountLocks;

impl AccountLocks {
    pub fn new() -> Self {
        Self
    }
}

pub async fn refresh_account(
    _daemon: &Arc<AkortDaemon>,
    _locks: &AccountLocks,
    _account_key: &str,
) -> Result<(), DaemonError> {
    Err(DaemonError::Unsupported("refresh_account".into()))
}

pub async fn transfer_credential_owner(
    _daemon: &Arc<AkortDaemon>,
    _locks: &AccountLocks,
    _request: v1::TransferCredentialOwnerRequest,
) -> Result<v1::Receipt, DaemonError> {
    Err(DaemonError::Unsupported("transfer_credential_owner".into()))
}

pub async fn activate_credential_owner(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _locks: &AccountLocks,
    _request: v1::ActivateCredentialOwnerRequest,
) -> Result<v1::Receipt, DaemonError> {
    Err(DaemonError::Unsupported("activate_credential_owner".into()))
}
