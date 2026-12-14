//! `AkortDaemon`: the single service object every transport handler, agent and Root watcher calls.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use akort_proto::v1;
use prost::Message;
use tokio::sync::{Notify, watch};
use tonic::Status;

use crate::clock::{Clock, SystemClock};
use crate::error::{DaemonError, unsupported};
use crate::paging::ReadCut;
use crate::state::DaemonState;
use crate::storage::{self, CommandEnvelope, Decision, OpenOptions, Store, Tx};
use crate::{fixture, harness, mission, plan_engine, process, remote, scheduler, staging};

pub struct DaemonConfig {
    pub state_dir: PathBuf,
    pub environment_id: Option<String>,
    pub environment_name: String,
    pub seed_atlas: bool,
    pub clock: Arc<dyn Clock>,
    pub trusted_local_device: Option<String>,
    /// Explicit opt-in to serve plaintext gRPC on a non-loopback address (credentials cross the wire unencrypted).
    pub allow_insecure_plaintext_remote: bool,
    /// Optional runtime runner wired to drain agent outbox intents (`Steer`, `RestartAgent`).
    pub agent_runner: Option<Arc<dyn mission::AgentRunner>>,
}

impl DaemonConfig {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            environment_id: None,
            environment_name: "Local".to_owned(),
            seed_atlas: false,
            clock: Arc::new(SystemClock),
            trusted_local_device: Some("desktop-local".to_owned()),
            allow_insecure_plaintext_remote: false,
            agent_runner: None,
        }
    }

    pub fn with_agent_runner(mut self, runner: Arc<dyn mission::AgentRunner>) -> Self {
        self.agent_runner = Some(runner);
        self
    }

    pub fn with_trusted_local_device(mut self, device: Option<String>) -> Self {
        self.trusted_local_device = device;
        self
    }

    pub fn with_insecure_plaintext_remote(mut self, allow: bool) -> Self {
        self.allow_insecure_plaintext_remote = allow;
        self
    }

    pub fn with_environment(mut self, id: impl Into<String>, name: impl Into<String>) -> Self {
        self.environment_id = Some(id.into());
        self.environment_name = name.into();
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Seeds the deterministic Atlas fixture once; defaults identity to the fixture's Local host.
    pub fn with_atlas_seed(mut self) -> Self {
        self.seed_atlas = true;
        if self.environment_id.is_none() {
            self.environment_id = Some(fixture::ids::ENV_LOCAL.to_owned());
        }
        self
    }
}

/// Authenticated principal and device for one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Actor {
    pub principal: String,
    pub device: String,
}

impl Actor {
    pub fn new(principal: impl Into<String>, device: impl Into<String>) -> Self {
        Self {
            principal: principal.into(),
            device: device.into(),
        }
    }

    pub fn owner() -> Self {
        Self::new("owner", "desktop-local")
    }
}

pub struct CommandIdentity {
    pub request_id: String,
    pub target: v1::Target,
    pub device: Option<String>,
}

/// A receipt-returning write: its canonical bytes, identity and pure decision.
pub trait Command: Message + Clone + Send + Sync + 'static {
    const METHOD: &'static str;
    fn identity(&self, env: &str) -> Result<CommandIdentity, Status>;
    fn decide(tx: &mut Tx, request: &Self) -> Decision;
    /// Canonical bytes persisted in the receipt ledger and compared on idempotent replay.
    fn ledger_bytes(&self) -> Vec<u8> {
        self.encode_to_vec()
    }
}

/// Swaps a device's secret key for its verifier fingerprint so the ledger never holds the secret.
fn redact_identity(identity: &mut Option<v1::DeviceIdentity>) {
    if let Some(identity) = identity.as_mut().filter(|i| !i.public_key.is_empty()) {
        identity.public_key = format!(
            "sha256:{}",
            credential_digest(&identity.device_id, &identity.public_key)
        );
    }
}

fn meta_identity(meta: Option<&v1::CommandMeta>, env: &str) -> Result<CommandIdentity, Status> {
    let meta = meta.ok_or_else(|| Status::invalid_argument("meta is required"))?;
    akort_proto::parse_request_id("meta.client_request_id", &meta.client_request_id)
        .map_err(|error| Status::invalid_argument(error.to_string()))?;
    let target = meta
        .target
        .clone()
        .ok_or_else(|| Status::invalid_argument("meta.target is required"))?;
    if target.environment_id != env {
        return Err(Status::not_found(format!(
            "environment {:?} is not served by this host",
            target.environment_id
        )));
    }
    Ok(CommandIdentity {
        request_id: meta.client_request_id.clone(),
        target,
        device: (!meta.device_id.is_empty()).then(|| meta.device_id.clone()),
    })
}

fn not_served<R>(_tx: &mut Tx, _request: &R) -> Decision {
    Err(unsupported())
}

macro_rules! commands {
    ($($ty:ident => $decide:path $(, redact $secret:ident)?;)*) => {
        $(
            impl Command for v1::$ty {
                const METHOD: &'static str = stringify!($ty);
                fn identity(&self, env: &str) -> Result<CommandIdentity, Status> {
                    meta_identity(self.meta.as_ref(), env)
                }
                fn decide(tx: &mut Tx, request: &Self) -> Decision {
                    $decide(tx, request)
                }
                $(fn ledger_bytes(&self) -> Vec<u8> {
                    let mut redacted = self.clone();
                    redact_identity(&mut redacted.$secret);
                    redacted.encode_to_vec()
                })?
            }
        )*
    };
}

commands! {
    StageBatchRequest => staging::stage_batch;
    CreateProjectRequest => mission::create_project;
    PreviewImportRequest => not_served;
    StageImportRequest => not_served;
    CommitImportRequest => not_served;
    CancelImportRequest => not_served;
    RemoveImportRequest => not_served;
    CreateMissionRequest => mission::create_mission;
    ArchiveMissionRequest => mission::archive_mission;
    SendRequest => mission::send;
    QueueRequest => mission::queue;
    EditQueueRequest => mission::edit_queue;
    SteerRequest => mission::steer;
    AnswerRequestRequest => mission::answer_request;
    UpdateStageRequest => not_served;
    UpdateTodoRequest => mission::update_todo;
    AskParentRequest => not_served;
    EscalateRequest => not_served;
    SetPermissionsRequest => not_served;

    SpawnRequest => scheduler::spawn;
    StopAgentRequest => mission::stop_agent;
    StopSubtreeRequest => mission::stop_subtree;
    StopAllRequest => mission::stop_all;
    ResumeAgentRequest => mission::resume_agent;
    RestartAgentRequest => mission::restart_agent;
    PauseTreeRequest => mission::pause_tree;
    ResumeTreeRequest => mission::resume_tree;
    SetWatcherRequest => mission::set_watcher;
    KillProcessRequest => process::kill_process;

    EditNodeRequest => plan_engine::edit_node;
    ReviewDeltaRequest => not_served;
    RunReadyRequest => plan_engine::run_ready;
    GrantFilesRequest => plan_engine::grant_files;
    ReleaseFilesRequest => plan_engine::release_files;
    PublishContractRequest => not_served;
    PlanVerifyLaneRequest => plan_engine::plan_verify_lane;
    ReviewSubmitRequest => plan_engine::review_submit;
    TriageFindingRequest => plan_engine::triage_finding;
    UpdateFindingRequest => plan_engine::update_finding;
    MarkDoneRequest => plan_engine::mark_done;
    LandLaneRequest => plan_engine::land_lane;
    RetryLandingRequest => plan_engine::retry_landing;
    CompactPlanRequest => plan_engine::compact_plan;

    LinkPrRequest => plan_engine::link_pr;
    UnlinkPrRequest => not_served;
    WatchPrRequest => plan_engine::watch_pr;
    GenerateGuideRequest => not_served;
    ReplyRequest => plan_engine::reply;
    ResolveThreadRequest => plan_engine::resolve_thread;
    ApprovePrRequest => plan_engine::approve_pr;
    WithdrawMergeRequest => not_served;

    RegisterHarnessRequest => harness::register_harness;
    DiscoverModelsRequest => harness::discover_models;
    ConnectAccountRequest => scheduler::connect_account;
    SetFallbackPolicyRequest => scheduler::set_fallback_policy;
    FailbackRequest => scheduler::failback;
    UpdateRoleRequest => not_served;
    SetMcpServerRequest => harness::set_mcp_server;
    SetAgentRouteRequest => scheduler::set_agent_route;

    BeginPairingRequest => remote::begin_pairing, redact identity;
    PairDeviceRequest => remote::pair_device, redact identity;
    RevokeDeviceRequest => remote::revoke_device;
    LinkEnvironmentRequest => remote::link_environment;
    UnlinkEnvironmentRequest => remote::unlink_environment;
    DispatchBranchRequest => not_served;
    HandoffMissionRequest => remote::handoff_mission;
    PrepareTransferRequest => remote::prepare_transfer;
    DeliverPeerMessageRequest => remote::deliver_peer_message;
    AcquireLeaseRequest => process::acquire_lease;
    ReleaseLeaseRequest => process::release_lease;
    CancelWaitRequest => process::cancel_wait;
    ForceReleaseRequest => process::force_release;
}

impl Command for v1::SetAccountStatusRequest {
    const METHOD: &'static str = "SetAccountStatusRequest";

    /// The explicit envelope's idempotency key doubles as the client request ID.
    fn identity(&self, env: &str) -> Result<CommandIdentity, Status> {
        akort_proto::parse_request_id("idempotency_key", &self.idempotency_key)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(CommandIdentity {
            request_id: self.idempotency_key.clone(),
            target: v1::Target {
                environment_id: env.to_owned(),
                entity_id: Some(self.account_id.clone()),
                ..Default::default()
            },
            device: None,
        })
    }

    fn decide(tx: &mut Tx, request: &Self) -> Decision {
        scheduler::set_account_status(tx, request)
    }
}

pub struct AkortDaemon {
    pub(crate) store: Store,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) outbox_notify: Arc<Notify>,
    pub(crate) shutdown_tx: watch::Sender<bool>,
    pub(crate) active_outbox_workers: Arc<AtomicUsize>,
    pub(crate) agent_runner: Option<Arc<dyn mission::AgentRunner>>,
    trusted_local_device: Option<String>,
    allow_insecure_plaintext_remote: bool,
}

/// Verifier stored for a paired device: hex `SHA-256("akort-auth-v1:" || device_id || ":" || credential)`.
pub fn credential_digest(device_id: &str, credential: &str) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"akort-auth-v1:");
    hasher.update(device_id.as_bytes());
    hasher.update(b":");
    hasher.update(credential.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn credential_matches(stored_digest: &str, device_id: &str, presented: &str) -> bool {
    use subtle::ConstantTimeEq;
    let presented = credential_digest(device_id, presented);
    stored_digest.len() == presented.len()
        && bool::from(stored_digest.as_bytes().ct_eq(presented.as_bytes()))
}

impl AkortDaemon {
    /// Opens the state directory: migrations, machine identity, projection load, self-registration
    /// and (when configured) the one-time Atlas seed, all before any listener is served.
    pub fn open(config: DaemonConfig) -> Result<Arc<Self>, DaemonError> {
        let name = config.environment_name.clone();
        let seed = config.seed_atlas;
        let outbox_notify = Arc::new(Notify::new());
        let (shutdown_tx, _) = watch::channel(false);
        let store = Store::open(
            OpenOptions {
                state_dir: &config.state_dir,
                environment_id: config.environment_id.as_deref(),
                clock: config.clock.clone(),
                outbox_notify: outbox_notify.clone(),
            },
            move |writer| {
                writer
                    .internal(|tx| {
                        remote::register_self(tx, &name)?;
                        storage::scrub_legacy_pairing_credentials(tx)?;
                        plan_engine::backfill_outbox_targets(tx)?;
                        remote::backfill_reservations(tx)?;
                        Ok(())
                    })?
                    .map_err(|issue| DaemonError::Invalid(format!("boot rejected: {issue:?}")))?;
                if writer.credential_scrub_pending()? {
                    writer.compact_after_scrub()?;
                }
                if seed {
                    writer.internal(fixture::seed)?.map_err(|issue| {
                        DaemonError::Invalid(format!("seed rejected: {issue:?}"))
                    })?;
                }
                Ok(())
            },
        )?;
        tracing::info!(environment = %store.env, path = %store.path.display(), "akortd state opened");
        Ok(Arc::new(Self {
            store,
            clock: config.clock,
            outbox_notify,
            shutdown_tx,
            active_outbox_workers: Arc::new(AtomicUsize::new(0)),
            agent_runner: config.agent_runner,
            trusted_local_device: config.trusted_local_device,
            allow_insecure_plaintext_remote: config.allow_insecure_plaintext_remote,
        }))
    }

    pub fn trusted_local_device(&self) -> Option<&str> {
        self.trusted_local_device.as_deref()
    }

    /// Plaintext listeners stay on loopback unless the operator explicitly opted in.
    pub fn check_plaintext_listener(&self, addr: std::net::SocketAddr) -> Result<(), DaemonError> {
        if addr.ip().to_canonical().is_loopback() || self.allow_insecure_plaintext_remote {
            return Ok(());
        }
        Err(DaemonError::InsecureListener(addr))
    }

    pub fn is_device_revoked(&self, device_id: &str) -> bool {
        self.read(|state| {
            state
                .get::<v1::Device>(device_id)
                .is_some_and(|device| device.revoked)
        })
    }

    /// Trusted local needs loopback plus the configured device; every other device presents its paired credential.
    pub fn authenticate(
        &self,
        actor_header: Option<&str>,
        device_header: Option<&str>,
        credential_header: Option<&str>,
        is_loopback: bool,
    ) -> Result<Actor, Status> {
        let actor_header = actor_header.filter(|v| !v.is_empty());
        let credential_header = credential_header.filter(|v| !v.is_empty());
        let local_device = self.trusted_local_device.as_deref();
        let device_id = match device_header.filter(|v| !v.is_empty()) {
            Some(device_id) => device_id,
            None if is_loopback => local_device
                .ok_or_else(|| Status::unauthenticated("device credentials required"))?,
            None => return Err(Status::unauthenticated("device credentials required")),
        };
        if is_loopback && local_device == Some(device_id) && credential_header.is_none() {
            if self.is_device_revoked(device_id) {
                return Err(Status::permission_denied("device revoked"));
            }
            if actor_header.is_some_and(|claimed| claimed != "owner") {
                return Err(Status::unauthenticated(
                    "actor does not match trusted local principal",
                ));
            }
            return Ok(Actor::new("owner", device_id));
        }
        let (device, stored, requires_repair) = self.read(|s| {
            (
                s.get::<v1::Device>(device_id).cloned(),
                s.internal.device_credentials.get(device_id).cloned(),
                s.internal.devices_requiring_repair.contains(device_id),
            )
        });
        let Some(device) = device else {
            return Err(Status::unauthenticated("unknown device"));
        };
        let Some(stored) = stored else {
            if requires_repair {
                return Err(Status::unauthenticated(
                    "device credential requires re-pairing",
                ));
            }
            return Err(Status::unauthenticated("unknown device"));
        };
        let presented = credential_header
            .ok_or_else(|| Status::unauthenticated("device credential required"))?;
        if !credential_matches(&stored, device_id, presented) {
            return Err(Status::unauthenticated("device credential rejected"));
        }
        if device.revoked {
            return Err(Status::permission_denied("device revoked"));
        }
        let principal = if device.principal_id.is_empty() {
            "owner".to_owned()
        } else {
            device.principal_id.clone()
        };
        if actor_header.is_some_and(|claimed| claimed != principal) {
            return Err(Status::unauthenticated(
                "actor does not match registered device principal",
            ));
        }
        Ok(Actor::new(principal, device_id))
    }

    pub fn environment_id(&self) -> &str {
        &self.store.env
    }

    pub fn stream_epoch(&self) -> &str {
        &self.store.epoch
    }

    pub fn database_path(&self) -> &std::path::Path {
        &self.store.path
    }

    pub fn head(&self) -> u64 {
        self.store.head()
    }

    pub fn now(&self) -> chrono::DateTime<chrono::Utc> {
        self.clock.now()
    }

    pub(crate) fn cut(&self) -> ReadCut {
        ReadCut {
            env: self.store.env.clone(),
            epoch: self.store.epoch.clone(),
            head: self.store.head(),
        }
    }

    /// Runs a short read against the live projection. Never await inside `read`.
    pub fn read<R>(&self, read: impl FnOnce(&DaemonState) -> R) -> R {
        read(&self.store.state.read())
    }

    pub async fn submit<C: Command>(
        &self,
        actor: &Actor,
        request: C,
    ) -> Result<v1::Receipt, Status> {
        if self.is_device_revoked(&actor.device) {
            return Err(Status::permission_denied("device revoked"));
        }
        let identity = request.identity(&self.store.env)?;
        if identity
            .device
            .as_deref()
            .is_some_and(|device| device != actor.device)
        {
            return Err(Status::permission_denied(
                "meta.device_id does not match the authenticated device",
            ));
        }
        let envelope = CommandEnvelope {
            method: C::METHOD,
            actor: actor.principal.clone(),
            device: actor.device.clone(),
            request_id: identity.request_id,
            target: Some(identity.target),
            request: request.ledger_bytes(),
        };
        let receipt = self
            .store
            .run(move |writer| writer.command(&envelope, |tx| C::decide(tx, &request)))
            .await??;
        Ok(receipt)
    }

    /// Host-internal transition (observation, supervisor edge, adapter result) through the same writer.
    pub async fn host<R: Send + 'static>(
        &self,
        decide: impl FnOnce(&mut Tx) -> Result<R, crate::error::Rejection> + Send + 'static,
    ) -> Result<Result<R, crate::error::Rejection>, Status> {
        Ok(self
            .store
            .run(move |writer| writer.internal(decide))
            .await??)
    }

    pub async fn get_receipt(
        &self,
        actor: &Actor,
        query: v1::ReceiptQuery,
    ) -> Result<v1::ReceiptLookup, Status> {
        if self.is_device_revoked(&actor.device)
            || (!query.device_id.is_empty() && self.is_device_revoked(&query.device_id))
        {
            return Err(Status::permission_denied("device revoked"));
        }
        if query.environment_id != self.store.env {
            return Err(Status::not_found("environment is not served by this host"));
        }
        let env = self.store.env.clone();
        let principal = actor.principal.clone();
        let request_id = query.client_request_id.clone();
        let found = self
            .store
            .read_sql(move |conn| storage::lookup_receipt(conn, &principal, &env, &request_id))
            .await?;
        Ok(v1::ReceiptLookup {
            lookup: Some(match found {
                Some(receipt) => v1::receipt_lookup::Lookup::Receipt(receipt),
                None => v1::receipt_lookup::Lookup::Absent(v1::ReceiptAbsent {
                    client_request_id: query.client_request_id,
                }),
            }),
        })
    }

    /// Read-only SQL against the durable ledger on a separate connection, off the async executor.
    pub async fn query_ledger<R: Send + 'static>(
        &self,
        read: impl FnOnce(&rusqlite::Connection) -> Result<R, DaemonError> + Send + 'static,
    ) -> Result<R, Status> {
        Ok(self.store.read_sql(read).await?)
    }

    /// Stops the writer after draining queued commits; further submissions fail.
    pub fn shutdown(&self) {
        self.shutdown_tx.send_replace(true);
        self.outbox_notify.notify_waiters();
        self.store.shutdown();
    }
}
