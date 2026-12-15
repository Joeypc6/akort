//! Ends dispatched turns: a runtime's terminal event becomes `settle_turn` on the pin generation the claim was authorized at.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;

use super::ProviderSignal;
use super::pool::{ToolCallEvent, TurnAttempt, TurnObserver, TurnOutcome};
use crate::Io;
use crate::daemon::AkortDaemon;
use crate::mcp::advisories::{CommandSample, UsageSample};

/// A delivered attempt awaiting its terminal event.
struct Expected {
    agent_id: String,
    attempt: TurnAttempt,
    pin_generation: u64,
    /// The outbox committed the dispatch, so the turn has started and may be settled.
    started: bool,
    /// A terminal event that arrived before the turn started; applied once it does.
    held: Option<TurnOutcome>,
}

/// Attempts the runner delivered, keyed by `intent_key`; in memory, so turns in flight across a restart are not settled here.
pub struct TurnLedger {
    daemon: Arc<AkortDaemon>,
    expected: Mutex<HashMap<String, Expected>>,
}

impl TurnLedger {
    pub fn new(daemon: Arc<AkortDaemon>) -> Self {
        Self {
            daemon,
            expected: Mutex::new(HashMap::new()),
        }
    }

    /// Recorded before `deliver_turn`, with the pin generation the claim was authorized at.
    pub fn expect(&self, agent_id: &str, attempt: &TurnAttempt, pin_generation: u64) {
        self.expected.lock().insert(
            attempt.intent_key.clone(),
            Expected {
                agent_id: agent_id.to_owned(),
                attempt: attempt.clone(),
                pin_generation,
                started: false,
                held: None,
            },
        );
    }

    /// The dispatch ended without the runtime owning the turn; any held terminal event is dropped.
    pub fn forget(&self, intent_key: &str) {
        self.expected.lock().remove(intent_key);
    }

    /// The outbox committed the dispatch; a terminal event already held is applied now.
    pub async fn started(&self, intent_key: &str) {
        let held = {
            let mut expected = self.expected.lock();
            let Some(entry) = expected.get_mut(intent_key) else {
                return;
            };
            entry.started = true;
            match entry.held.take() {
                Some(outcome) => expected.remove(intent_key).map(|entry| (entry, outcome)),
                None => None,
            }
        };
        if let Some((entry, outcome)) = held {
            self.apply(entry, outcome).await;
        }
    }

    async fn settled(&self, agent_id: &str, attempt: &TurnAttempt, outcome: TurnOutcome) {
        let ready = {
            let mut expected = self.expected.lock();
            match expected.get_mut(&attempt.intent_key) {
                Some(entry) if entry.agent_id == agent_id && entry.attempt == *attempt => {
                    if entry.started {
                        expected.remove(&attempt.intent_key)
                    } else {
                        entry.held = Some(outcome.clone());
                        None
                    }
                }
                _ => {
                    tracing::warn!(
                        agent_id,
                        ?attempt,
                        "terminal event for an attempt this daemon did not deliver; ignored"
                    );
                    None
                }
            }
        };
        if let Some(entry) = ready {
            self.apply(entry, outcome).await;
        }
    }

    /// Never retried: a stale or ownership-uncertain settle means the turn moved on without it.
    async fn apply(&self, entry: Expected, outcome: TurnOutcome) {
        if let TurnOutcome::Failed(reason) = &outcome {
            tracing::warn!(agent_id = %entry.agent_id, attempt = ?entry.attempt, %reason, "turn failed in the runtime");
        }
        if let Err(status) = self
            .daemon
            .settle_turn(
                &entry.agent_id,
                &entry.attempt.turn_id,
                entry.attempt.turn_generation,
                entry.pin_generation,
            )
            .await
        {
            tracing::warn!(agent_id = %entry.agent_id, attempt = ?entry.attempt, %status, "turn settle rejected");
        }
    }
}

/// Feeds runtime terminal events to the [`TurnLedger`].
pub struct SettlementBridge {
    ledger: Arc<TurnLedger>,
}

impl SettlementBridge {
    pub fn new(ledger: Arc<TurnLedger>) -> Self {
        Self { ledger }
    }
}

impl TurnObserver for SettlementBridge {
    fn on_usage<'a>(&'a self, _agent_id: &'a str, _sample: UsageSample) -> Io<'a, ()> {
        Box::pin(async {})
    }

    fn on_file_edit<'a>(
        &'a self,
        _agent_id: &'a str,
        _path: &'a str,
        _changed_loc: u64,
    ) -> Io<'a, ()> {
        Box::pin(async {})
    }

    fn on_command<'a>(&'a self, _agent_id: &'a str, _sample: CommandSample) -> Io<'a, ()> {
        Box::pin(async {})
    }

    fn on_turn_settled<'a>(
        &'a self,
        agent_id: &'a str,
        attempt: &'a TurnAttempt,
        outcome: TurnOutcome,
    ) -> Io<'a, ()> {
        Box::pin(self.ledger.settled(agent_id, attempt, outcome))
    }
}

/// Forwards every turn event to each observer in order.
pub struct FanOut(pub Vec<Arc<dyn TurnObserver>>);

impl TurnObserver for FanOut {
    fn on_usage<'a>(&'a self, agent_id: &'a str, sample: UsageSample) -> Io<'a, ()> {
        Box::pin(async move {
            for observer in &self.0 {
                observer.on_usage(agent_id, sample.clone()).await;
            }
        })
    }

    fn on_file_edit<'a>(
        &'a self,
        agent_id: &'a str,
        path: &'a str,
        changed_loc: u64,
    ) -> Io<'a, ()> {
        Box::pin(async move {
            for observer in &self.0 {
                observer.on_file_edit(agent_id, path, changed_loc).await;
            }
        })
    }

    fn on_command<'a>(&'a self, agent_id: &'a str, sample: CommandSample) -> Io<'a, ()> {
        Box::pin(async move {
            for observer in &self.0 {
                observer.on_command(agent_id, sample.clone()).await;
            }
        })
    }

    fn on_attempt_usage<'a>(
        &'a self,
        agent_id: &'a str,
        attempt: &'a TurnAttempt,
        sample: UsageSample,
    ) -> Io<'a, ()> {
        Box::pin(async move {
            for observer in &self.0 {
                observer
                    .on_attempt_usage(agent_id, attempt, sample.clone())
                    .await;
            }
        })
    }

    fn on_provider_error<'a>(
        &'a self,
        agent_id: &'a str,
        attempt: &'a TurnAttempt,
        signal: ProviderSignal,
    ) -> Io<'a, ()> {
        Box::pin(async move {
            for observer in &self.0 {
                observer
                    .on_provider_error(agent_id, attempt, signal.clone())
                    .await;
            }
        })
    }

    fn on_text<'a>(
        &'a self,
        agent_id: &'a str,
        attempt: &'a TurnAttempt,
        delta: &'a str,
    ) -> Io<'a, ()> {
        Box::pin(async move {
            for observer in &self.0 {
                observer.on_text(agent_id, attempt, delta).await;
            }
        })
    }

    fn on_tool_call<'a>(
        &'a self,
        agent_id: &'a str,
        attempt: &'a TurnAttempt,
        call: ToolCallEvent,
    ) -> Io<'a, ()> {
        Box::pin(async move {
            for observer in &self.0 {
                observer.on_tool_call(agent_id, attempt, call.clone()).await;
            }
        })
    }

    fn on_turn_settled<'a>(
        &'a self,
        agent_id: &'a str,
        attempt: &'a TurnAttempt,
        outcome: TurnOutcome,
    ) -> Io<'a, ()> {
        Box::pin(async move {
            for observer in &self.0 {
                observer
                    .on_turn_settled(agent_id, attempt, outcome.clone())
                    .await;
            }
        })
    }
}
