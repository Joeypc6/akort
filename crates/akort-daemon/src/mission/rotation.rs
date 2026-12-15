//! Lead context rotation: threshold observation, durable fenced intents and their application.
// stub until Track D (D2)
#![allow(dead_code)]

use std::sync::Arc;

use akort_proto::v1;
use tonic::Status;

use crate::authz::CanonicalRole;
use crate::daemon::AkortDaemon;
use crate::mcp::advisories::LeadDelegationNudge;
use crate::state::DaemonState;

/// Receives each usage sample's context size from `AdvisoryTracker::record_usage`.
pub trait ContextSink: Send + Sync {
    fn observe(&self, agent_id: &str, role: CanonicalRole, context_tokens: u64);
}

/// The existing lead direct-work telemetry seam; `RotationSink` writes `lead_direct_work_counters`.
pub use crate::mcp::advisories::DirectWorkTelemetry as DirectWorkSink;

/// Daemon-backed `ContextSink` and `DirectWorkSink`.
pub struct RotationSink {
    daemon: Arc<AkortDaemon>,
}

impl RotationSink {
    pub fn new(daemon: Arc<AkortDaemon>) -> Self {
        Self { daemon }
    }
}

impl ContextSink for RotationSink {
    fn observe(&self, _agent_id: &str, _role: CanonicalRole, _context_tokens: u64) {}
}

impl DirectWorkSink for RotationSink {
    fn lead_direct_work(&self, _nudge: &LeadDelegationNudge) {}
}

/// Critical preamble line for a `rotation_seed:<gen>` transcript marker.
pub fn seed_line(_state: &DaemonState, _item: &v1::TranscriptItem) -> Option<String> {
    None
}

impl AkortDaemon {
    /// Applies a Pending rotation intent once the turn settled (harness hook H3).
    pub async fn apply_rotation(&self, _agent_id: &str, _rotation_gen: u64) -> Result<(), Status> {
        Ok(())
    }
}
