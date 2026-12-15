//! S9 host secret storage (C1): memory and keyring vaults with confirmed delete.

use zeroize::Zeroizing;

use super::SecretVault;
use crate::Io;
use crate::error::DaemonError;

/// OS keyring-backed vault; `get` after a confirmed `delete` returns `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyringVault {
    pub service: String,
}

impl KeyringVault {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }
}

fn unavailable() -> DaemonError {
    DaemonError::VaultUnavailable("keyring vault not yet implemented".into())
}

impl SecretVault for KeyringVault {
    fn put<'a>(&'a self, _key: &'a str, _secret: &'a [u8]) -> Io<'a, Result<(), DaemonError>> {
        Box::pin(async { Err(unavailable()) })
    }

    fn get<'a>(&'a self, _key: &'a str) -> Io<'a, Result<Option<Zeroizing<Vec<u8>>>, DaemonError>> {
        Box::pin(async { Err(unavailable()) })
    }

    fn delete<'a>(&'a self, _key: &'a str) -> Io<'a, Result<(), DaemonError>> {
        Box::pin(async { Err(unavailable()) })
    }
}
