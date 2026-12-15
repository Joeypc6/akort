//! Multiplexed harness session pool: runtime classes, adapters and warm sessions.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use akort_proto::v1::CapabilitySupport;
use parking_lot::Mutex;

use akort_proto::v1;

use super::descriptor;
use crate::Io;
use crate::authz::CanonicalRole;
use crate::daemon::AkortDaemon;
use crate::mcp::advisories::{AdvisoryTracker, CommandSample, UsageSample};
use crate::process::{ProcessHost, ProcfsHost};

pub const LOW_MEMORY_CAPABILITY: usize = 8;

/// Turn events an adapter observes for the agent that owns a session.
pub trait TurnObserver: Send + Sync {
    fn on_usage<'a>(&'a self, agent_id: &'a str, sample: UsageSample) -> Io<'a, ()>;

    fn on_file_edit<'a>(&'a self, agent_id: &'a str, path: &'a str, changed_loc: u64)
    -> Io<'a, ()>;

    fn on_command<'a>(&'a self, agent_id: &'a str, sample: CommandSample) -> Io<'a, ()>;
}

/// Forwards adapter turn events to the gateway's advisory tracker and delivers the advisories it fires.
pub struct AdvisoryBridge {
    daemon: Arc<AkortDaemon>,
    tracker: Arc<AdvisoryTracker>,
}

impl AdvisoryBridge {
    pub fn new(daemon: Arc<AkortDaemon>, tracker: Arc<AdvisoryTracker>) -> Self {
        Self { daemon, tracker }
    }

    fn role_of(&self, agent_id: &str) -> Option<CanonicalRole> {
        self.daemon.read(|state| {
            let agent = state.get::<v1::Agent>(agent_id)?;
            CanonicalRole::parse(&agent.role_key)
        })
    }
}

impl TurnObserver for AdvisoryBridge {
    fn on_usage<'a>(&'a self, agent_id: &'a str, sample: UsageSample) -> Io<'a, ()> {
        Box::pin(async move {
            let Some(role) = self.role_of(agent_id) else {
                return;
            };
            for trigger in self.tracker.record_usage(agent_id, role, sample) {
                if let Err(err) = self.tracker.deliver(&self.daemon, &trigger).await {
                    tracing::warn!(agent_id, %err, "advisory delivery failed");
                }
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
            if let Some(role) = self.role_of(agent_id) {
                self.tracker
                    .record_file_edit(agent_id, role, path, changed_loc);
            }
        })
    }

    fn on_command<'a>(&'a self, agent_id: &'a str, sample: CommandSample) -> Io<'a, ()> {
        Box::pin(async move {
            if let Some(role) = self.role_of(agent_id) {
                self.tracker.record_command(agent_id, role, &sample);
            }
        })
    }
}

/// Account-scoped `session_handles` primary key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionKey {
    pub agent_id: String,
    pub harness_key: String,
    pub provider_key: String,
    pub account_key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeClass {
    PerSessionSubprocess,
    Multiplexed,
    InProcess,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchSpec {
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub env: BTreeMap<String, String>,
    /// Committed transcript the replacement session must be primed with instead of a native resume.
    pub handoff: Option<HandoffContext>,
}

/// A `handoff_packets` row: thread transcript ordinals `covered_from..=covered_to` not yet delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffContext {
    pub packet_id: String,
    pub thread_id: String,
    pub covered_from: i64,
    pub covered_to: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLaunch {
    pub pid: Option<u32>,
    pub start_identity: Option<String>,
    pub external_session_id: String,
    pub control_channel_uri: Option<String>,
    pub session_bind_token: String,
    pub process_group_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reattached {
    pub launch: SessionLaunch,
    pub session_gen: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminateOutcome {
    Signaled,
    /// Only the pidfd-verified leader was signalled; its descendants were not verified or signalled.
    SignaledLeaderOnly,
    NotRunning,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PoolError {
    #[error("{adapter_key}: {operation} is not wired yet")]
    NotWired {
        adapter_key: &'static str,
        operation: &'static str,
    },
    #[error("refusing to signal unverified process: {0}")]
    Unverified(String),
    #[error("unsupported on this platform: {0}")]
    Unsupported(&'static str),
    #[error("launch failed: {0}")]
    Launch(String),
    #[error("signal failed: {0}")]
    Signal(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReattachRefused {
    #[error("adapter has no reconnectable control channel")]
    NotReconnectable,
    #[error("{0}: reattach is not wired yet")]
    NotWired(&'static str),
    #[error("live session does not match the resume attempt")]
    Mismatch,
}

pub trait RuntimeAdapter: Send + Sync {
    fn adapter_key(&self) -> &'static str;

    fn runtime_class(&self) -> RuntimeClass;

    fn low_memory(&self) -> CapabilitySupport {
        descriptor(self.adapter_key()).capabilities[LOW_MEMORY_CAPABILITY]
    }

    /// Only multiplexed hosts expose a control channel a restarted daemon can reattach to.
    fn reconnectable(&self) -> bool {
        self.runtime_class() == RuntimeClass::Multiplexed
    }

    fn spawn<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
    ) -> Io<'a, Result<SessionLaunch, PoolError>>;

    fn resume<'a>(
        &'a self,
        key: &'a SessionKey,
        external_session_id: &'a str,
        resume_attempt_id: &'a str,
    ) -> Io<'a, Result<SessionLaunch, PoolError>>;

    fn reattach<'a>(
        &'a self,
        control_channel_uri: &'a str,
        resume_attempt_id: &'a str,
        session_bind_token: &'a str,
        expected_session_gen: i64,
    ) -> Io<'a, Result<Reattached, ReattachRefused>>;

    fn terminate<'a>(
        &'a self,
        launch: &'a SessionLaunch,
    ) -> Io<'a, Result<TerminateOutcome, PoolError>>;
}

/// Official `claude` CLI: one subprocess per session, never PID-adopted.
pub struct ClaudeCli {
    host: Arc<dyn ProcessHost>,
    observer: Option<Arc<dyn TurnObserver>>,
}

impl ClaudeCli {
    pub fn new(host: Arc<dyn ProcessHost>) -> Self {
        Self {
            host,
            observer: None,
        }
    }

    pub fn with_observer(mut self, observer: Arc<dyn TurnObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    /// The sink its stream reader reports turn events to once spawn is wired.
    pub fn observer(&self) -> Option<&Arc<dyn TurnObserver>> {
        self.observer.as_ref()
    }
}

impl RuntimeAdapter for ClaudeCli {
    fn adapter_key(&self) -> &'static str {
        "claude"
    }

    fn runtime_class(&self) -> RuntimeClass {
        RuntimeClass::PerSessionSubprocess
    }

    fn spawn<'a>(
        &'a self,
        _key: &'a SessionKey,
        _spec: &'a LaunchSpec,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async { Err(not_wired("claude", "spawn")) })
    }

    fn resume<'a>(
        &'a self,
        _key: &'a SessionKey,
        _external_session_id: &'a str,
        _resume_attempt_id: &'a str,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async { Err(not_wired("claude", "resume")) })
    }

    fn reattach<'a>(
        &'a self,
        _control_channel_uri: &'a str,
        _resume_attempt_id: &'a str,
        _session_bind_token: &'a str,
        _expected_session_gen: i64,
    ) -> Io<'a, Result<Reattached, ReattachRefused>> {
        Box::pin(async { Err(ReattachRefused::NotReconnectable) })
    }

    fn terminate<'a>(
        &'a self,
        launch: &'a SessionLaunch,
    ) -> Io<'a, Result<TerminateOutcome, PoolError>> {
        Box::pin(async move { terminate_verified(self.host.as_ref(), launch) })
    }
}

/// Shared multiplexed daemon (`codex app-server`, `opencode serve`, Antigravity ACP).
pub struct MultiplexedHost {
    adapter_key: &'static str,
    observer: Option<Arc<dyn TurnObserver>>,
}

impl MultiplexedHost {
    pub const CODEX_APP_SERVER: Self = Self {
        adapter_key: "codex",
        observer: None,
    };
    pub const OPENCODE_SERVE: Self = Self {
        adapter_key: "opencode",
        observer: None,
    };
    pub const ANTIGRAVITY_ACP: Self = Self {
        adapter_key: "antigravity",
        observer: None,
    };

    pub fn with_observer(mut self, observer: Arc<dyn TurnObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    /// The sink its event stream reports turn events to once spawn is wired.
    pub fn observer(&self) -> Option<&Arc<dyn TurnObserver>> {
        self.observer.as_ref()
    }
}

impl RuntimeAdapter for MultiplexedHost {
    fn adapter_key(&self) -> &'static str {
        self.adapter_key
    }

    fn runtime_class(&self) -> RuntimeClass {
        RuntimeClass::Multiplexed
    }

    fn spawn<'a>(
        &'a self,
        _key: &'a SessionKey,
        _spec: &'a LaunchSpec,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async { Err(not_wired(self.adapter_key, "spawn")) })
    }

    fn resume<'a>(
        &'a self,
        _key: &'a SessionKey,
        _external_session_id: &'a str,
        _resume_attempt_id: &'a str,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async { Err(not_wired(self.adapter_key, "resume")) })
    }

    fn reattach<'a>(
        &'a self,
        _control_channel_uri: &'a str,
        _resume_attempt_id: &'a str,
        _session_bind_token: &'a str,
        _expected_session_gen: i64,
    ) -> Io<'a, Result<Reattached, ReattachRefused>> {
        Box::pin(async { Err(ReattachRefused::NotWired(self.adapter_key)) })
    }

    fn terminate<'a>(
        &'a self,
        _launch: &'a SessionLaunch,
    ) -> Io<'a, Result<TerminateOutcome, PoolError>> {
        Box::pin(async { Err(not_wired(self.adapter_key, "terminate")) })
    }
}

/// In-process OpenAI-compatible `/v1` streaming: a session is daemon state, never a child.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalOpenAiV1;

impl RuntimeAdapter for LocalOpenAiV1 {
    fn adapter_key(&self) -> &'static str {
        "local-v1"
    }

    fn runtime_class(&self) -> RuntimeClass {
        RuntimeClass::InProcess
    }

    fn spawn<'a>(
        &'a self,
        _key: &'a SessionKey,
        _spec: &'a LaunchSpec,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async { Ok(in_process_launch(uuid::Uuid::now_v7().to_string())) })
    }

    fn resume<'a>(
        &'a self,
        _key: &'a SessionKey,
        external_session_id: &'a str,
        _resume_attempt_id: &'a str,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async move { Ok(in_process_launch(external_session_id.to_owned())) })
    }

    fn reattach<'a>(
        &'a self,
        _control_channel_uri: &'a str,
        _resume_attempt_id: &'a str,
        _session_bind_token: &'a str,
        _expected_session_gen: i64,
    ) -> Io<'a, Result<Reattached, ReattachRefused>> {
        Box::pin(async { Err(ReattachRefused::NotReconnectable) })
    }

    fn terminate<'a>(
        &'a self,
        _launch: &'a SessionLaunch,
    ) -> Io<'a, Result<TerminateOutcome, PoolError>> {
        Box::pin(async { Ok(TerminateOutcome::NotRunning) })
    }
}

fn in_process_launch(external_session_id: String) -> SessionLaunch {
    SessionLaunch {
        pid: None,
        start_identity: None,
        external_session_id,
        control_channel_uri: None,
        session_bind_token: uuid::Uuid::now_v7().to_string(),
        process_group_token: None,
    }
}

fn not_wired(adapter_key: &'static str, operation: &'static str) -> PoolError {
    PoolError::NotWired {
        adapter_key,
        operation,
    }
}

pub fn process_group_token(pgid: u32) -> String {
    format!("pgid:{pgid}")
}

/// SIGTERMs the leader via a pidfd opened before the identity check; never a numeric PGID.
pub fn terminate_verified(
    host: &dyn ProcessHost,
    launch: &SessionLaunch,
) -> Result<TerminateOutcome, PoolError> {
    let (Some(pid), Some(start_identity)) = (launch.pid, launch.start_identity.as_deref()) else {
        return Err(PoolError::Unverified(
            "launch has no pid and start identity".into(),
        ));
    };
    signal_leader(host, pid, start_identity)
}

#[cfg(target_os = "linux")]
fn signal_leader(
    host: &dyn ProcessHost,
    pid: u32,
    start_identity: &str,
) -> Result<TerminateOutcome, PoolError> {
    use crate::process::Liveness;
    use rustix::io::Errno;
    use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

    let typed_pid = i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| PoolError::Unverified(format!("invalid pid {pid}")))?;
    let pidfd = match pidfd_open(typed_pid, PidfdFlags::empty()) {
        Ok(fd) => fd,
        Err(Errno::SRCH) => return Ok(TerminateOutcome::NotRunning),
        Err(Errno::NOSYS) => return Err(PoolError::Unsupported("kernel lacks pidfd_open")),
        Err(err) => return Err(PoolError::Signal(format!("pidfd_open({pid}): {err}"))),
    };
    match host.inspect(pid, start_identity) {
        Liveness::Exited | Liveness::Reused => return Ok(TerminateOutcome::NotRunning),
        Liveness::Alive => {}
        Liveness::Unknown => {
            return Err(PoolError::Unverified(format!(
                "liveness of pid {pid} unknown"
            )));
        }
    }
    match pidfd_send_signal(&pidfd, Signal::TERM) {
        Ok(()) => Ok(TerminateOutcome::SignaledLeaderOnly),
        Err(Errno::SRCH) => Ok(TerminateOutcome::NotRunning),
        Err(err) => Err(PoolError::Signal(err.to_string())),
    }
}

#[cfg(not(target_os = "linux"))]
fn signal_leader(
    _host: &dyn ProcessHost,
    _pid: u32,
    _start_identity: &str,
) -> Result<TerminateOutcome, PoolError> {
    Err(PoolError::Unsupported(
        "race-free signalling needs Linux pidfds",
    ))
}

pub struct AdapterRegistry {
    adapters: BTreeMap<&'static str, Arc<dyn RuntimeAdapter>>,
}

impl AdapterRegistry {
    pub fn empty() -> Self {
        Self {
            adapters: BTreeMap::new(),
        }
    }

    pub fn production(host: Arc<dyn ProcessHost>) -> Self {
        Self::empty()
            .with(Arc::new(ClaudeCli::new(host)))
            .with(Arc::new(MultiplexedHost::CODEX_APP_SERVER))
            .with(Arc::new(MultiplexedHost::OPENCODE_SERVE))
            .with(Arc::new(MultiplexedHost::ANTIGRAVITY_ACP))
            .with(Arc::new(LocalOpenAiV1))
    }

    /// `production` with `observer` attached to every adapter that reports turn events.
    pub fn production_observed(
        host: Arc<dyn ProcessHost>,
        observer: Arc<dyn TurnObserver>,
    ) -> Self {
        let multiplexed = |host: MultiplexedHost| Arc::new(host.with_observer(observer.clone()));
        Self::empty()
            .with(Arc::new(
                ClaudeCli::new(host).with_observer(observer.clone()),
            ))
            .with(multiplexed(MultiplexedHost::CODEX_APP_SERVER))
            .with(multiplexed(MultiplexedHost::OPENCODE_SERVE))
            .with(multiplexed(MultiplexedHost::ANTIGRAVITY_ACP))
            .with(Arc::new(LocalOpenAiV1))
    }

    pub fn with(mut self, adapter: Arc<dyn RuntimeAdapter>) -> Self {
        self.adapters.insert(adapter.adapter_key(), adapter);
        self
    }

    pub fn get(&self, adapter_key: &str) -> Option<Arc<dyn RuntimeAdapter>> {
        self.adapters.get(adapter_key).cloned()
    }

    pub fn adapter_keys(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.adapters.keys().copied()
    }
}

/// Production adapter backed by `/proc` identity; `None` for adapters without a runtime (e.g. `acp`).
pub fn adapter_for(adapter_key: &str) -> Option<Arc<dyn RuntimeAdapter>> {
    static REGISTRY: OnceLock<AdapterRegistry> = OnceLock::new();
    REGISTRY
        .get_or_init(|| AdapterRegistry::production(Arc::new(ProcfsHost)))
        .get(adapter_key)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmSession {
    pub adapter_key: String,
    pub launch: SessionLaunch,
    pub last_activity_ms: i64,
}

/// In-memory warm sessions keyed by the full account-scoped [`SessionKey`].
#[derive(Debug, Default)]
pub struct HarnessPool {
    sessions: Mutex<BTreeMap<SessionKey, WarmSession>>,
}

impl HarnessPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, key: SessionKey, session: WarmSession) -> Option<WarmSession> {
        self.sessions.lock().insert(key, session)
    }

    pub fn get(&self, key: &SessionKey) -> Option<WarmSession> {
        self.sessions.lock().get(key).cloned()
    }

    pub fn remove(&self, key: &SessionKey) -> Option<WarmSession> {
        self.sessions.lock().remove(key)
    }

    pub fn touch(&self, key: &SessionKey, now_ms: i64) -> bool {
        match self.sessions.lock().get_mut(key) {
            Some(session) => {
                session.last_activity_ms = now_ms;
                true
            }
            None => false,
        }
    }

    pub fn len(&self) -> usize {
        self.sessions.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.lock().is_empty()
    }

    /// Keys ordered least recently active first (ties broken by key).
    pub fn lru_keys(&self) -> Vec<SessionKey> {
        let sessions = self.sessions.lock();
        let mut keys: Vec<_> = sessions
            .iter()
            .map(|(key, session)| (session.last_activity_ms, key.clone()))
            .collect();
        keys.sort();
        keys.into_iter().map(|(_, key)| key).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeCall {
    Spawn(SessionKey),
    Resume {
        key: SessionKey,
        external_session_id: String,
        resume_attempt_id: String,
    },
    Reattach {
        control_channel_uri: String,
        resume_attempt_id: String,
        session_bind_token: String,
        expected_session_gen: i64,
    },
    Terminate(String),
}

struct FakeState {
    calls: Vec<FakeCall>,
    specs: Vec<(SessionKey, LaunchSpec)>,
    live: BTreeMap<String, SessionKey>,
    next_id: u32,
    launch_failure: Option<PoolError>,
    reattach: Result<Reattached, ReattachRefused>,
}

/// Scriptable adapter for tests: records calls and counts live native sessions per key.
pub struct FakeAdapter {
    adapter_key: &'static str,
    class: RuntimeClass,
    state: Mutex<FakeState>,
    observer: Option<Arc<dyn TurnObserver>>,
}

impl FakeAdapter {
    pub fn new(adapter_key: &'static str, class: RuntimeClass) -> Self {
        Self {
            adapter_key,
            class,
            state: Mutex::new(FakeState {
                calls: Vec::new(),
                specs: Vec::new(),
                live: BTreeMap::new(),
                next_id: 1,
                launch_failure: None,
                reattach: Err(ReattachRefused::Mismatch),
            }),
            observer: None,
        }
    }

    pub fn with_observer(mut self, observer: Arc<dyn TurnObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    /// Reports usage for `key`'s agent through the observer; a no-op without one.
    pub async fn emit_usage(&self, key: &SessionKey, sample: UsageSample) {
        if let Some(observer) = &self.observer {
            observer.on_usage(&key.agent_id, sample).await;
        }
    }

    pub async fn emit_file_edit(&self, key: &SessionKey, path: &str, changed_loc: u64) {
        if let Some(observer) = &self.observer {
            observer
                .on_file_edit(&key.agent_id, path, changed_loc)
                .await;
        }
    }

    pub async fn emit_command(&self, key: &SessionKey, sample: CommandSample) {
        if let Some(observer) = &self.observer {
            observer.on_command(&key.agent_id, sample).await;
        }
    }

    /// The next `spawn` or `resume` fails with `error` without creating a session.
    pub fn fail_next_launch(&self, error: PoolError) {
        self.state.lock().launch_failure = Some(error);
    }

    /// Outcome for `reattach`; non-multiplexed fakes refuse regardless.
    pub fn script_reattach(&self, outcome: Result<Reattached, ReattachRefused>) {
        self.state.lock().reattach = outcome;
    }

    pub fn calls(&self) -> Vec<FakeCall> {
        self.state.lock().calls.clone()
    }

    /// Every `LaunchSpec` passed to `spawn`, in order.
    pub fn spawn_specs(&self) -> Vec<(SessionKey, LaunchSpec)> {
        self.state.lock().specs.clone()
    }

    pub fn live_sessions(&self, key: &SessionKey) -> usize {
        self.state
            .lock()
            .live
            .values()
            .filter(|k| *k == key)
            .count()
    }

    pub fn total_live_sessions(&self) -> usize {
        self.state.lock().live.len()
    }

    fn launch(
        &self,
        key: &SessionKey,
        external_session_id: Option<&str>,
    ) -> Result<SessionLaunch, PoolError> {
        let mut state = self.state.lock();
        if let Some(error) = state.launch_failure.take() {
            return Err(error);
        }
        let n = state.next_id;
        state.next_id += 1;
        let external_session_id =
            external_session_id.map_or_else(|| format!("fake-session-{n}"), str::to_owned);
        state.live.insert(external_session_id.clone(), key.clone());
        let pid = 100_000 + n;
        let subprocess = self.class == RuntimeClass::PerSessionSubprocess;
        Ok(SessionLaunch {
            pid: subprocess.then_some(pid),
            start_identity: subprocess.then(|| format!("fake:{n}")),
            external_session_id,
            control_channel_uri: (self.class == RuntimeClass::Multiplexed)
                .then(|| format!("fake://{}/{n}", self.adapter_key)),
            session_bind_token: format!("fake-bind-{n}"),
            process_group_token: subprocess.then(|| process_group_token(pid)),
        })
    }
}

impl RuntimeAdapter for FakeAdapter {
    fn adapter_key(&self) -> &'static str {
        self.adapter_key
    }

    fn runtime_class(&self) -> RuntimeClass {
        self.class
    }

    fn spawn<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async move {
            let mut state = self.state.lock();
            state.calls.push(FakeCall::Spawn(key.clone()));
            state.specs.push((key.clone(), spec.clone()));
            drop(state);
            self.launch(key, None)
        })
    }

    fn resume<'a>(
        &'a self,
        key: &'a SessionKey,
        external_session_id: &'a str,
        resume_attempt_id: &'a str,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async move {
            self.state.lock().calls.push(FakeCall::Resume {
                key: key.clone(),
                external_session_id: external_session_id.to_owned(),
                resume_attempt_id: resume_attempt_id.to_owned(),
            });
            self.launch(key, Some(external_session_id))
        })
    }

    fn reattach<'a>(
        &'a self,
        control_channel_uri: &'a str,
        resume_attempt_id: &'a str,
        session_bind_token: &'a str,
        expected_session_gen: i64,
    ) -> Io<'a, Result<Reattached, ReattachRefused>> {
        Box::pin(async move {
            let mut state = self.state.lock();
            state.calls.push(FakeCall::Reattach {
                control_channel_uri: control_channel_uri.to_owned(),
                resume_attempt_id: resume_attempt_id.to_owned(),
                session_bind_token: session_bind_token.to_owned(),
                expected_session_gen,
            });
            if !self.reconnectable() {
                return Err(ReattachRefused::NotReconnectable);
            }
            state.reattach.clone()
        })
    }

    fn terminate<'a>(
        &'a self,
        launch: &'a SessionLaunch,
    ) -> Io<'a, Result<TerminateOutcome, PoolError>> {
        Box::pin(async move {
            let mut state = self.state.lock();
            state
                .calls
                .push(FakeCall::Terminate(launch.external_session_id.clone()));
            Ok(match state.live.remove(&launch.external_session_id) {
                Some(_) => TerminateOutcome::Signaled,
                None => TerminateOutcome::NotRunning,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::CAPABILITY_KEYS;
    use CapabilitySupport::{Supported, Unavailable};

    fn key(account: &str) -> SessionKey {
        SessionKey {
            agent_id: "agent-1".into(),
            harness_key: "h".into(),
            provider_key: "anthropic".into(),
            account_key: account.into(),
        }
    }

    fn warm(id: &str, at: i64) -> WarmSession {
        WarmSession {
            adapter_key: "claude".into(),
            launch: in_process_launch(id.into()),
            last_activity_ms: at,
        }
    }

    #[test]
    fn low_memory_index_names_low_memory() {
        assert_eq!(CAPABILITY_KEYS[LOW_MEMORY_CAPABILITY], "low_memory");
    }

    #[test]
    fn adapters_match_runtime_class_table() {
        let expected = [
            (
                "claude",
                RuntimeClass::PerSessionSubprocess,
                Unavailable,
                false,
            ),
            ("codex", RuntimeClass::Multiplexed, Supported, true),
            ("opencode", RuntimeClass::Multiplexed, Supported, true),
            ("antigravity", RuntimeClass::Multiplexed, Supported, true),
            ("local-v1", RuntimeClass::InProcess, Supported, false),
        ];
        let registry = AdapterRegistry::production(Arc::new(ProcfsHost));
        assert_eq!(registry.adapter_keys().count(), expected.len());
        for (adapter_key, class, low_memory, reconnectable) in expected {
            let adapter = adapter_for(adapter_key).unwrap();
            assert_eq!(adapter.adapter_key(), adapter_key);
            assert_eq!(adapter.runtime_class(), class, "{adapter_key}");
            assert_eq!(adapter.low_memory(), low_memory, "{adapter_key}");
            assert_eq!(
                adapter.low_memory(),
                descriptor(adapter_key).capabilities[LOW_MEMORY_CAPABILITY]
            );
            assert_eq!(adapter.reconnectable(), reconnectable, "{adapter_key}");
        }
        assert!(adapter_for("acp").is_none());
    }

    #[tokio::test]
    async fn non_reconnectable_adapters_refuse_reattach() {
        for adapter_key in ["claude", "local-v1"] {
            let refused = adapter_for(adapter_key)
                .unwrap()
                .reattach("uri", "attempt", "bind", 1)
                .await;
            assert_eq!(refused, Err(ReattachRefused::NotReconnectable));
        }
    }

    #[tokio::test]
    async fn local_v1_runs_in_process() {
        let adapter = adapter_for("local-v1").unwrap();
        let launch = adapter
            .spawn(&key("a"), &LaunchSpec::default())
            .await
            .unwrap();
        assert_eq!(
            (launch.pid, launch.control_channel_uri.as_deref()),
            (None, None)
        );
        let resumed = adapter
            .resume(&key("a"), &launch.external_session_id, "attempt")
            .await
            .unwrap();
        assert_eq!(resumed.external_session_id, launch.external_session_id);
        assert_eq!(
            adapter.terminate(&launch).await,
            Ok(TerminateOutcome::NotRunning)
        );
    }

    #[test]
    fn terminate_refuses_bare_pid() {
        let launch = SessionLaunch {
            pid: Some(1),
            start_identity: None,
            ..in_process_launch("x".into())
        };
        assert!(matches!(
            terminate_verified(&ProcfsHost, &launch),
            Err(PoolError::Unverified(_))
        ));
    }

    #[cfg(target_os = "linux")]
    mod live_process {
        use std::os::unix::process::{CommandExt, ExitStatusExt};
        use std::process::{Child, Command};

        use super::*;
        use crate::process::Liveness;

        struct ReusedHost;
        impl ProcessHost for ReusedHost {
            fn inspect(&self, _pid: u32, _start_identity: &str) -> Liveness {
                Liveness::Reused
            }
        }

        struct Sleeper(Child);
        impl Drop for Sleeper {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        fn sleeper(group: i32) -> Sleeper {
            Sleeper(
                Command::new("sleep")
                    .arg("30")
                    .process_group(group)
                    .spawn()
                    .unwrap(),
            )
        }

        fn launch_of(child: &Sleeper, group_token: Option<String>) -> SessionLaunch {
            let pid = child.0.id();
            SessionLaunch {
                pid: Some(pid),
                start_identity: ProcfsHost::start_identity(pid),
                process_group_token: group_token,
                ..in_process_launch("s".into())
            }
        }

        fn leader_and_member() -> (Sleeper, Sleeper) {
            let leader = sleeper(0);
            let member = sleeper(i32::try_from(leader.0.id()).unwrap());
            (leader, member)
        }

        fn term_status(child: &mut Sleeper) -> Option<i32> {
            child.0.wait().unwrap().signal()
        }

        #[test]
        fn terminate_signals_only_the_leader_and_records_group_unverified() {
            let (mut leader, mut member) = leader_and_member();
            let token = process_group_token(leader.0.id());
            assert_eq!(
                terminate_verified(&ProcfsHost, &launch_of(&leader, Some(token))),
                Ok(TerminateOutcome::SignaledLeaderOnly)
            );
            assert_eq!(term_status(&mut leader), Some(15));
            assert!(member.0.try_wait().unwrap().is_none());
        }

        #[test]
        fn terminate_never_signals_a_reused_pgid() {
            let (mut other_leader, mut other_member) = leader_and_member();
            let reused_token = Some(process_group_token(other_leader.0.id()));
            let mut dead = sleeper(0);
            let dead_launch = launch_of(&dead, reused_token.clone());
            dead.0.kill().unwrap();
            dead.0.wait().unwrap();
            assert_eq!(
                terminate_verified(&ProcfsHost, &dead_launch),
                Ok(TerminateOutcome::NotRunning)
            );
            let mut live = sleeper(0);
            assert_eq!(
                terminate_verified(&ProcfsHost, &launch_of(&live, reused_token)),
                Ok(TerminateOutcome::SignaledLeaderOnly)
            );
            assert_eq!(term_status(&mut live), Some(15));
            assert!(other_leader.0.try_wait().unwrap().is_none());
            assert!(other_member.0.try_wait().unwrap().is_none());
        }

        #[test]
        fn terminate_refuses_identity_mismatch() {
            let mut child = sleeper(0);
            let token = process_group_token(child.0.id());
            let stale = SessionLaunch {
                start_identity: Some("procfs:0".into()),
                ..launch_of(&child, Some(token.clone()))
            };
            assert_eq!(
                terminate_verified(&ProcfsHost, &stale),
                Ok(TerminateOutcome::NotRunning)
            );
            assert_eq!(
                terminate_verified(&ReusedHost, &launch_of(&child, Some(token))),
                Ok(TerminateOutcome::NotRunning)
            );
            assert!(child.0.try_wait().unwrap().is_none());
        }

        #[test]
        fn terminate_reports_exited_process_as_not_running() {
            let mut child = sleeper(0);
            let launch = launch_of(&child, None);
            child.0.kill().unwrap();
            child.0.wait().unwrap();
            assert_eq!(
                terminate_verified(&ProcfsHost, &launch),
                Ok(TerminateOutcome::NotRunning)
            );
        }
    }

    #[test]
    fn pool_keeps_accounts_apart() {
        let pool = HarnessPool::new();
        assert!(pool.insert(key("acct-a"), warm("a", 20)).is_none());
        assert!(pool.insert(key("acct-b"), warm("b", 10)).is_none());
        assert_eq!(pool.len(), 2);
        assert_eq!(
            pool.get(&key("acct-a")).unwrap().launch.external_session_id,
            "a"
        );
        assert_eq!(
            pool.get(&key("acct-b")).unwrap().launch.external_session_id,
            "b"
        );
        assert_eq!(pool.lru_keys(), vec![key("acct-b"), key("acct-a")]);
        assert!(pool.touch(&key("acct-b"), 30));
        assert_eq!(pool.lru_keys(), vec![key("acct-a"), key("acct-b")]);
        assert_eq!(
            pool.remove(&key("acct-a"))
                .unwrap()
                .launch
                .external_session_id,
            "a"
        );
        assert!(pool.get(&key("acct-b")).is_some());
        assert!(!pool.touch(&key("acct-a"), 40));
    }

    #[tokio::test]
    async fn fake_adapter_counts_live_sessions_per_key() {
        let fake = FakeAdapter::new("claude", RuntimeClass::PerSessionSubprocess);
        let a = fake.spawn(&key("a"), &LaunchSpec::default()).await.unwrap();
        let b = fake.spawn(&key("b"), &LaunchSpec::default()).await.unwrap();
        assert!(a.pid.is_some() && a.start_identity.is_some());
        assert_eq!(
            (fake.live_sessions(&key("a")), fake.total_live_sessions()),
            (1, 2)
        );
        assert_eq!(fake.terminate(&a).await, Ok(TerminateOutcome::Signaled));
        assert_eq!(fake.terminate(&a).await, Ok(TerminateOutcome::NotRunning));
        assert_eq!(fake.live_sessions(&key("a")), 0);

        fake.fail_next_launch(PoolError::Launch("boom".into()));
        assert!(
            fake.resume(&key("b"), &b.external_session_id, "r1")
                .await
                .is_err()
        );
        assert_eq!(fake.live_sessions(&key("b")), 1);
        fake.script_reattach(Ok(Reattached {
            launch: b,
            session_gen: 2,
        }));
        assert_eq!(
            fake.reattach("u", "r1", "t", 2).await,
            Err(ReattachRefused::NotReconnectable)
        );
        assert_eq!(fake.calls().len(), 6);
    }

    #[tokio::test]
    async fn fake_usage_over_150k_advises_the_parent_lead_once_per_crossing() {
        use crate::clock::ManualClock;
        use crate::daemon::DaemonConfig;
        use crate::fixture::{at, ids};
        use crate::harness::session_store::test_support::TempDir;
        use crate::mcp::advisories::{ADVISORY_MARKER_PREFIX, AdvisoryKind, HIGH_CONTEXT_TOKENS};

        let dir = TempDir::new("usage-bridge");
        let daemon = AkortDaemon::open(
            DaemonConfig::new(&dir.0)
                .with_clock(Arc::new(ManualClock::new(at(10, 50))))
                .with_atlas_seed(),
        )
        .unwrap();
        daemon
            .host(|tx| {
                for (id, parent, role) in [
                    ("agent-usage-lead", ids::AGENT_COORDINATOR, "lead"),
                    ("agent-usage-worker", "agent-usage-lead", "implementer"),
                ] {
                    tx.put(v1::Agent {
                        r#ref: Some(tx.make_ref("agents", id, 1)),
                        parent_id: Some(parent.into()),
                        thread_id: format!("thread-{id}"),
                        role_key: role.into(),
                        state: Some(v1::AgentState::Running as i32),
                        ..Default::default()
                    });
                }
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();

        let bridge = AdvisoryBridge::new(daemon.clone(), Arc::new(AdvisoryTracker::new()));
        let fake = FakeAdapter::new("claude", RuntimeClass::PerSessionSubprocess)
            .with_observer(Arc::new(bridge));
        let worker = SessionKey {
            agent_id: "agent-usage-worker".into(),
            ..key("a")
        };
        let usage = |context_tokens| UsageSample {
            context_tokens,
            ..UsageSample::default()
        };
        let advisories = || {
            let marker = format!(
                "{ADVISORY_MARKER_PREFIX}{}:agent-usage-worker",
                AdvisoryKind::HighContext.as_str()
            );
            daemon.read(|state| {
                state
                    .rows::<v1::TranscriptItem>()
                    .values()
                    .filter(|item| item.thread_id == "thread-agent-usage-lead")
                    .filter(|item| {
                        matches!(&item.body, Some(v1::transcript_item::Body::Marker(m)) if m.marker_id == marker)
                    })
                    .count()
            })
        };

        fake.emit_usage(&worker, usage(HIGH_CONTEXT_TOKENS)).await;
        assert_eq!(advisories(), 0);
        fake.emit_usage(&worker, usage(HIGH_CONTEXT_TOKENS + 1_000))
            .await;
        assert_eq!(advisories(), 1);
        fake.emit_usage(&worker, usage(HIGH_CONTEXT_TOKENS + 50_000))
            .await;
        assert_eq!(advisories(), 1);
        daemon.shutdown();
    }

    #[tokio::test]
    async fn fake_multiplexed_reattach_is_scriptable() {
        let fake = FakeAdapter::new("codex", RuntimeClass::Multiplexed);
        let launch = fake.spawn(&key("a"), &LaunchSpec::default()).await.unwrap();
        let uri = launch.control_channel_uri.clone().unwrap();
        assert_eq!(
            fake.reattach(&uri, "r1", "t", 1).await,
            Err(ReattachRefused::Mismatch)
        );
        let reattached = Reattached {
            launch,
            session_gen: 1,
        };
        fake.script_reattach(Ok(reattached.clone()));
        assert_eq!(fake.reattach(&uri, "r1", "t", 1).await, Ok(reattached));
        assert_eq!(fake.live_sessions(&key("a")), 1);
        assert_eq!(
            fake.calls().last(),
            Some(&FakeCall::Reattach {
                control_channel_uri: uri,
                resume_attempt_id: "r1".into(),
                session_bind_token: "t".into(),
                expected_session_gen: 1,
            })
        );
    }
}
