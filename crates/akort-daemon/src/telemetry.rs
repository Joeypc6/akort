//! ROI telemetry writers (migration 0007 tables) and the server-side `GetMissionRoiSummary`.
// stub until Track E (E1)
#![allow(dead_code)]

use std::sync::Arc;

use akort_proto::v1;
use chrono::{DateTime, Utc};
use rusqlite::Connection;

use crate::daemon::AkortDaemon;
use crate::error::{DaemonError, Rejection, unsupported};
use crate::storage::Tx;

pub use crate::error::{GuardrailEvent, GuardrailKind};

/// `review_telemetry.review_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewKind {
    SpecInitial,
    SpecDelta,
    CodeInitial,
    CodeRereview,
}

impl ReviewKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SpecInitial => "spec_initial",
            Self::SpecDelta => "spec_delta",
            Self::CodeInitial => "code_initial",
            Self::CodeRereview => "code_rereview",
        }
    }
}

/// One `review_telemetry` row.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewRecord {
    pub review_id: String,
    pub mission_id: String,
    pub plan_id: Option<String>,
    pub plan_node_id: Option<String>,
    pub review_kind: ReviewKind,
    pub review_slot_id: Option<String>,
    /// The review round.
    pub slot_use_ordinal: u32,
    pub reviewer_agent_id: String,
    pub verdict: v1::Verdict,
    pub blocking_count: u64,
    pub followup_count: u64,
    pub changed_files_count: Option<u64>,
    pub review_input_tokens: u64,
    pub review_cost_micros: Option<u64>,
    /// The previous round's `review_id`.
    pub baseline_review_id: Option<String>,
    pub fix_round_cost_micros: Option<u64>,
}

/// One `usage_calls` row (harness hook H1).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageCall {
    pub event_id: String,
    pub mission_id: String,
    pub agent_id: String,
    pub parent_agent_id: Option<String>,
    pub plan_node_id: Option<String>,
    pub role_key: String,
    pub is_coordinator: bool,
    pub account_key: String,
    pub harness_key: String,
    pub model_key: String,
    pub call_ordinal: u64,
    pub uncached_in_tokens: u64,
    pub cached_read_tokens: u64,
    pub cache_write_5m_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub context_window_tokens: u64,
    pub long_ctx_tier_hit: bool,
    pub compaction_occurred: bool,
    pub pre_compact_tokens: Option<u64>,
    pub cost_micros: Option<u64>,
    pub root_model_cost_micros: Option<u64>,
    pub occurred_at: DateTime<Utc>,
}

/// Receives per-call usage from the harness (hook H1).
pub trait UsageCallSink: Send + Sync {
    fn record_usage_call(&self, call: &UsageCall);
}

/// Daemon-backed `UsageCallSink` writing `usage_calls`.
pub struct UsageCallWriter {
    daemon: Arc<AkortDaemon>,
}

impl UsageCallWriter {
    pub fn new(daemon: Arc<AkortDaemon>) -> Self {
        Self { daemon }
    }
}

impl UsageCallSink for UsageCallWriter {
    fn record_usage_call(&self, _call: &UsageCall) {}
}

/// Writes one `review_telemetry` row in the deciding tx.
pub fn record_review(_tx: &mut Tx, _review: &ReviewRecord) -> Result<(), Rejection> {
    Ok(())
}

/// Writes one `guardrail_events` row in the deciding tx (accepted decisions).
pub fn record_guardrail(_tx: &mut Tx, _event: &GuardrailEvent) -> Result<(), Rejection> {
    Ok(())
}

/// The receipt identity a command is deduplicated on (`receipts` uniqueness).
#[derive(Debug, Clone, Copy)]
pub struct ReceiptKey<'a> {
    pub actor: &'a str,
    pub device_id: &'a str,
    pub environment_id: &'a str,
    pub request_id: &'a str,
}

/// Writes a rejected decision's guardrail in the outer receipt tx; idempotent per receipt key and kind.
pub fn record_rejected_guardrail(
    _sql: &Connection,
    _event: &GuardrailEvent,
    _key: &ReceiptKey<'_>,
) -> Result<(), DaemonError> {
    Ok(())
}

/// `GetMissionRoiSummary` for the mission in `target`.
pub fn roi_summary(
    _sql: &Connection,
    _target: &v1::Target,
) -> Result<v1::MissionRoiSummary, DaemonError> {
    Err(unsupported().into())
}
