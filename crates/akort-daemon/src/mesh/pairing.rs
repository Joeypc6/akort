//! T5 · S2 pairing: the in-memory `PairingTable` and the one-bearer-per-offer atomic consumption.

use std::sync::Arc;

use super::ConnCtx;
use crate::daemon::AkortDaemon;
use crate::error::DaemonError;
use crate::v1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferState {
    Fresh,
    Started,
    Finishing,
    Consumed,
    Burned,
}

/// Live offers keyed by `offer_id` and `locator`; offers never persist, so a restart burns them.
#[derive(Debug, Default)]
pub struct PairingTable;

impl PairingTable {
    pub fn new() -> Self {
        Self
    }

    pub async fn create_offer(
        &self,
        _daemon: &Arc<AkortDaemon>,
        _request: v1::CreatePairingOfferRequest,
    ) -> Result<v1::CreatePairingOfferResponse, DaemonError> {
        Err(DaemonError::Unsupported("create_offer".into()))
    }

    pub async fn pair_start(
        &self,
        _daemon: &Arc<AkortDaemon>,
        _ctx: &ConnCtx,
        _request: v1::PairStartRequest,
    ) -> Result<v1::PairStartResponse, DaemonError> {
        Err(DaemonError::Unsupported("pair_start".into()))
    }

    pub async fn pair_finish(
        &self,
        _daemon: &Arc<AkortDaemon>,
        _ctx: &ConnCtx,
        _request: v1::PairFinishRequest,
    ) -> Result<v1::PairFinishResponse, DaemonError> {
        Err(DaemonError::Unsupported("pair_finish".into()))
    }
}

pub async fn get_host_pins(
    _daemon: &Arc<AkortDaemon>,
    _request: v1::GetHostPinsRequest,
) -> Result<v1::GetHostPinsResponse, DaemonError> {
    Err(DaemonError::Unsupported("get_host_pins".into()))
}
