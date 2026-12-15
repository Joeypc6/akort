//! `AgentRunner` backed by the harness pool's runtime adapters: the outbox worker's production runner.

use std::collections::BTreeMap;
use std::sync::Arc;

use akort_proto::v1;

use super::hibernation::Hibernator;
use super::pool::{AdapterRegistry, LaunchSpec, PoolError, RuntimeAdapter, SessionKey};
use super::session_store as store;
use crate::Io;
use crate::daemon::AkortDaemon;
use crate::mission::{AgentDispatch, AgentRunner, DispatchAck, DispatchError, OutboxRetry};

/// Reason recorded when an adapter proves it never started the provider runtime.
pub const NOT_WIRED_REASON: &str = "provider runtime not wired";

/// Dispatches through the adapter of the session the claim was authorized against, or the live pin's harness.
pub struct PoolRunner {
    daemon: Arc<AkortDaemon>,
    adapters: BTreeMap<String, Arc<dyn RuntimeAdapter>>,
}

impl PoolRunner {
    pub fn new(daemon: Arc<AkortDaemon>, registry: &AdapterRegistry) -> Self {
        let adapters = registry
            .adapter_keys()
            .filter_map(|key| registry.get(key).map(|adapter| (key.to_owned(), adapter)))
            .collect();
        Self { daemon, adapters }
    }

    /// The authorized session, else a new key on the live pin's `(harness, account)`; `None` without a pin.
    fn session_for(&self, intent: &AgentDispatch) -> Option<(SessionKey, bool)> {
        if let Some(key) = intent
            .authorization
            .as_ref()
            .and_then(|auth| auth.key.clone())
        {
            return Some((key, true));
        }
        let pin = self
            .daemon
            .read(|state| state.get::<v1::Pin>(&intent.agent_id).cloned())?;
        let harness_key = pin.route.map(|route| route.harness_key)?;
        Some((
            SessionKey {
                agent_id: intent.agent_id.clone(),
                provider_key: harness_key.clone(),
                harness_key,
                account_key: pin.account_key,
            },
            false,
        ))
    }

    async fn launch(
        &self,
        adapter: &Arc<dyn RuntimeAdapter>,
        key: &SessionKey,
    ) -> Result<(), DispatchError> {
        let launch = match adapter.spawn(key, &LaunchSpec::default()).await {
            Ok(launch) => launch,
            Err(PoolError::NotWired { .. }) => {
                return Err(DispatchError::NotExecuted(NOT_WIRED_REASON.into()));
            }
            Err(error) => return Err(DispatchError::Permanent(error.to_string())),
        };
        let (target, recorded) = (key.clone(), launch.clone());
        let now_ms = self.daemon.now().timestamp_millis();
        if let Err(error) = store::write(&self.daemon, move |tx| {
            store::create_warm(tx, &target, &recorded, now_ms)
        })
        .await
        {
            if let Err(terminate) = adapter.terminate(&launch).await {
                tracing::warn!(?key, %terminate, "could not terminate an unrecorded launch");
            }
            return Err(DispatchError::NotExecuted(format!(
                "session launch not recorded: {error}"
            )));
        }
        Ok(())
    }
}

impl AgentRunner for PoolRunner {
    fn dispatch(&self, intent: AgentDispatch) -> Io<'_, Result<DispatchAck, DispatchError>> {
        Box::pin(async move {
            let Some((key, warm)) = self.session_for(&intent) else {
                return Err(DispatchError::NotExecuted("agent has no route pin".into()));
            };
            let Some(adapter) = self.adapters.get(&key.harness_key).cloned() else {
                return Err(DispatchError::NotExecuted(format!(
                    "no runtime adapter for harness {}",
                    key.harness_key
                )));
            };
            if !warm {
                self.launch(&adapter, &key).await?;
            }
            // RuntimeAdapter has no turn-delivery operation yet, so no adapter can start this turn.
            Err(DispatchError::NotExecuted(NOT_WIRED_REASON.into()))
        })
    }
}

/// The outbox worker's stop sender and task.
pub type OutboxWorker = (
    tokio::sync::watch::Sender<bool>,
    tokio::task::JoinHandle<()>,
);

/// akortd's dispatch wiring: a `PoolRunner` over `registry` behind the hibernator's gate.
pub fn spawn_outbox_worker(
    daemon: &Arc<AkortDaemon>,
    registry: &AdapterRegistry,
    gate: Arc<Hibernator>,
) -> Option<OutboxWorker> {
    let runner = Arc::new(PoolRunner::new(daemon.clone(), registry));
    daemon.spawn_stoppable_gated_outbox_worker(runner, gate, OutboxRetry::default())
}

/// Shutdown order: close claim admission, stop and join the outbox worker, then drain in-flight resumes.
pub async fn shutdown_dispatch(
    hibernator: &Hibernator,
    worker: Option<OutboxWorker>,
    deadline: tokio::time::Instant,
    late_deadline: tokio::time::Instant,
) {
    hibernator.close_admission();
    if let Some((stop, task)) = worker {
        let _ = stop.send(true);
        let _ = task.await;
    }
    hibernator.drain(deadline, late_deadline).await;
}
