//! Open string-keyed harness registry, adapter descriptors, capability matrix projection, Local /v1
//! discovery and the one-time provider error classifier. There is no provider enum anywhere.

use akort_proto::v1;
use akort_proto::v1::{CapabilitySupport, ErrorClass, HarnessConnection, IssueCode};
use tonic::Status;

use crate::Io;
use crate::clock::ts;
use crate::daemon::AkortDaemon;
use crate::error::{invalid, issue, not_found};
use crate::mission::{bump, enum_field, required, revision, target};
use crate::state::{CapabilityRow, DaemonState};
use crate::storage::{Accepted, Decision, Tx};

pub const CAPABILITY_KEYS: [&str; 9] = [
    "tools",
    "mcp",
    "images",
    "plan",
    "resume",
    "subagents",
    "effort",
    "cost",
    "low_memory",
];

/// Protocol family of an adapter implementation; harness identities stay open strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterFamily {
    NativeCli,
    LocalOpenAiCompatible,
    CustomAcp,
    Generic,
}

#[derive(Debug, Clone, Copy)]
pub struct AdapterDescriptor {
    pub adapter_key: &'static str,
    pub label: &'static str,
    pub family: AdapterFamily,
    pub capabilities: [CapabilitySupport; 9],
}

use CapabilitySupport::{Partial as P, Supported as S, Unavailable as U, Unknown as Q};

/// The four launch adapters; each must pass the same capability, queue, session, error and ownership cases.
pub const LAUNCH_ADAPTERS: [AdapterDescriptor; 4] = [
    AdapterDescriptor {
        adapter_key: "claude",
        label: "Claude",
        family: AdapterFamily::NativeCli,
        capabilities: [S, S, S, S, S, S, S, S, U],
    },
    AdapterDescriptor {
        adapter_key: "antigravity",
        label: "Antigravity",
        family: AdapterFamily::NativeCli,
        capabilities: [S, S, S, S, P, S, S, P, S],
    },
    AdapterDescriptor {
        adapter_key: "opencode",
        label: "OpenCode",
        family: AdapterFamily::NativeCli,
        capabilities: [S, S, P, S, S, P, P, P, S],
    },
    AdapterDescriptor {
        adapter_key: "codex",
        label: "Codex",
        family: AdapterFamily::NativeCli,
        capabilities: [S, S, S, S, S, S, S, S, S],
    },
];

pub const LOCAL_V1: AdapterDescriptor = AdapterDescriptor {
    adapter_key: "local-v1",
    label: "Local /v1",
    family: AdapterFamily::LocalOpenAiCompatible,
    capabilities: [S, S, P, P, P, S, U, P, S],
};

pub const CUSTOM_ACP: AdapterDescriptor = AdapterDescriptor {
    adapter_key: "acp",
    label: "Custom ACP",
    family: AdapterFamily::CustomAcp,
    capabilities: [S, P, Q, P, P, Q, Q, Q, P],
};

pub fn descriptor(adapter_key: &str) -> AdapterDescriptor {
    LAUNCH_ADAPTERS
        .iter()
        .chain([&LOCAL_V1, &CUSTOM_ACP])
        .find(|d| d.adapter_key == adapter_key)
        .copied()
        .unwrap_or(AdapterDescriptor {
            adapter_key: "generic",
            label: "Adapter",
            family: AdapterFamily::Generic,
            capabilities: [Q; 9],
        })
}

fn low_memory_reason(adapter_key: &str) -> &'static str {
    match adapter_key {
        "claude" => {
            "Spawns one Bun/Node CLI process per active agent (~350–800 MB each); cannot multiplex sessions in one process."
        }
        "codex" => "Single shared codex app-server multiplexes concurrent threads in one process.",
        "opencode" => "Single shared opencode serve daemon serves unlimited concurrent sessions.",
        "antigravity" => "Single shared ACP server per account multiplexes concurrent sessions.",
        "local-v1" => {
            "Direct Rust HTTP streaming (~1 MB/agent in akortd; zero per-agent CLI subprocess)."
        }
        "acp" => "Depends on whether the custom ACP binary multiplexes sessions.",
        _ => "",
    }
}

pub(crate) fn new_harness(
    tx: &Tx,
    harness_key: &str,
    label: &str,
    adapter_key: &str,
    connection: HarnessConnection,
) -> v1::Harness {
    v1::Harness {
        r#ref: Some(tx.make_ref("harnesses", harness_key, 1)),
        harness_key: harness_key.to_owned(),
        label: label.to_owned(),
        adapter_key: adapter_key.to_owned(),
        connection: Some(connection as i32),
        handshake_verified: false,
        permission_reviewed: false,
        model_count: 0,
        account_count: 0,
    }
}

/// Registry presence grants nothing: custom ACP waits for handshake and permission review, Local /v1
/// for discovery, every other adapter for a connected account.
pub(crate) fn register_harness(tx: &mut Tx, request: &v1::RegisterHarnessRequest) -> Decision {
    let config = request.config_ref.clone().ok_or_else(invalid)?;
    if config.id.is_empty() || config.kind.is_empty() {
        return Err(invalid());
    }
    if tx.get::<v1::Harness>(&config.id).is_some() {
        return Err(issue(IssueCode::RevisionConflict));
    }
    let label = descriptor(&config.kind).label;
    let harness = new_harness(
        tx,
        &config.id,
        &format!("{label} · {}", config.id),
        &config.kind,
        HarnessConnection::Available,
    );
    let result = harness.r#ref.clone();
    tx.put(harness);
    project_capabilities(tx, &config.id);
    Ok(Accepted::completed(1, result))
}

pub(crate) fn complete_handshake(
    tx: &mut Tx,
    harness_key: &str,
    verified: bool,
    permissions_reviewed: bool,
) -> Result<v1::Harness, crate::error::Rejection> {
    let mut harness = tx
        .get::<v1::Harness>(harness_key)
        .cloned()
        .ok_or_else(not_found)?;
    harness.handshake_verified = verified;
    harness.permission_reviewed = permissions_reviewed;
    if descriptor(&harness.adapter_key).family == AdapterFamily::CustomAcp
        && verified
        && permissions_reviewed
    {
        harness.connection = Some(HarnessConnection::Connected as i32);
    }
    bump(&mut harness.r#ref);
    tx.put(harness.clone());
    project_capabilities(tx, harness_key);
    Ok(harness)
}

pub(crate) fn discover_models(tx: &mut Tx, request: &v1::DiscoverModelsRequest) -> Decision {
    let harness_key = required(target(&request.meta)?.entity_id.as_ref())?;
    let harness = tx
        .get::<v1::Harness>(&harness_key)
        .cloned()
        .ok_or_else(not_found)?;
    tx.enqueue(
        format!(
            "discover:{harness_key}:{}",
            tx.request_id.unwrap_or_default()
        ),
        "discover_models",
        ("harnesses", &harness_key),
        Vec::new(),
    );
    Ok(Accepted::intent(
        crate::mission::revision(&harness.r#ref),
        harness.r#ref,
    ))
}

fn harness_effective(harness: &v1::Harness) -> Result<(), &'static str> {
    let connection = harness
        .connection
        .and_then(|raw| HarnessConnection::try_from(raw).ok());
    if connection != Some(HarnessConnection::Connected) {
        return Err("harness_not_connected");
    }
    match descriptor(&harness.adapter_key).family {
        AdapterFamily::CustomAcp if !harness.handshake_verified => Err("acp_handshake_pending"),
        AdapterFamily::CustomAcp if !harness.permission_reviewed => {
            Err("acp_permission_review_pending")
        }
        AdapterFamily::LocalOpenAiCompatible if !harness.handshake_verified => {
            Err("local_discovery_pending")
        }
        _ => Ok(()),
    }
}

/// Capability matrix: adapter support ∩ harness connection/handshake/review ∩ discovered model.
pub fn effective_capabilities(
    state: &DaemonState,
    harness_key: &str,
    model_key: &str,
) -> Vec<v1::Capability> {
    let Some(harness) = state.get::<v1::Harness>(harness_key) else {
        return Vec::new();
    };
    let adapter = descriptor(&harness.adapter_key);
    let model_known = model_key.is_empty()
        || state
            .tables
            .models
            .values()
            .any(|model| model.harness_key == harness_key && model.model_key == model_key);
    let gate = harness_effective(harness).and(if model_known {
        Ok(())
    } else {
        Err("model_not_discovered")
    });
    CAPABILITY_KEYS
        .iter()
        .zip(adapter.capabilities)
        .map(|(key, support)| {
            let (support, reason) = match gate {
                Ok(()) => (
                    support,
                    if *key == "low_memory" {
                        low_memory_reason(adapter.adapter_key).to_owned()
                    } else {
                        String::new()
                    },
                ),
                Err(reason) => (CapabilitySupport::Unavailable, reason.to_owned()),
            };
            v1::Capability {
                key: (*key).to_owned(),
                support: Some(support as i32),
                reason,
                effective_at: None,
                revision: crate::mission::revision(&harness.r#ref),
            }
        })
        .collect()
}

pub(crate) fn set_mcp_server(tx: &mut Tx, request: &v1::SetMcpServerRequest) -> Decision {
    use v1::McpServerAction as A;
    let action: A = enum_field("action", request.action)?;
    let key = request
        .config_ref
        .as_ref()
        .map(|r| r.id.as_str())
        .filter(|id| !id.is_empty())
        .or_else(|| {
            target(&request.meta)
                .ok()
                .and_then(|t| t.entity_id.as_deref())
                .filter(|id| !id.is_empty())
        })
        .ok_or_else(invalid)?
        .to_owned();
    let transport_from = |config: &v1::Ref| -> Option<String> {
        (!config.kind.is_empty()
            && !matches!(
                config.kind.as_str(),
                "mcp_config" | "mcp_servers" | "mcp_server"
            ))
        .then(|| config.kind.clone())
    };
    match action {
        A::Add => {
            let config = request.config_ref.clone().ok_or_else(invalid)?;
            if tx.get::<v1::McpServer>(&key).is_some() {
                return Err(issue(IssueCode::RevisionConflict));
            }
            let transport_key = transport_from(&config).unwrap_or_else(|| "stdio".to_owned());
            let server = v1::McpServer {
                r#ref: Some(tx.make_ref("mcp_servers", &key, 1)),
                server_key: key.clone(),
                label: key,
                transport_key,
                state: Some(v1::McpServerState::Enabled as i32),
                tool_count: 0,
                config_ref: Some(config),
            };
            let result = server.r#ref.clone();
            tx.put(server);
            Ok(Accepted::completed(1, result))
        }
        A::Update => {
            let config = request.config_ref.clone().ok_or_else(invalid)?;
            let mut server = tx
                .get::<v1::McpServer>(&key)
                .cloned()
                .ok_or_else(not_found)?;
            if let Some(transport) = transport_from(&config) {
                server.transport_key = transport;
            }
            server.config_ref = Some(config);
            let rev = bump(&mut server.r#ref);
            let result = server.r#ref.clone();
            tx.put(server);
            Ok(Accepted::completed(rev, result))
        }
        A::Enable | A::Disable => {
            let mut server = tx
                .get::<v1::McpServer>(&key)
                .cloned()
                .ok_or_else(not_found)?;
            server.state = Some(if action == A::Enable {
                v1::McpServerState::Enabled
            } else {
                v1::McpServerState::Disabled
            } as i32);
            let rev = bump(&mut server.r#ref);
            let result = server.r#ref.clone();
            tx.put(server);
            Ok(Accepted::completed(rev, result))
        }
        A::Remove => {
            let removed = tx.remove::<v1::McpServer>(&key).ok_or_else(not_found)?;
            let rev = revision(&removed.r#ref) + 1;
            Ok(Accepted::completed(
                rev,
                Some(tx.make_ref("mcp_servers", &key, 0)),
            ))
        }
    }
}

pub(crate) fn project_capabilities(tx: &mut Tx, harness_key: &str) {
    let models: Vec<String> = std::iter::once(String::new())
        .chain(
            tx.rows::<v1::Model>()
                .values()
                .filter(|model| model.harness_key == harness_key)
                .map(|model| model.model_key.clone()),
        )
        .collect();
    for model_key in models {
        for mut capability in effective_capabilities(tx.state(), harness_key, &model_key) {
            capability.effective_at = Some(ts(tx.now));
            let key = format!("{harness_key}|{model_key}|{}", capability.key);
            let unchanged = tx.get::<CapabilityRow>(&key).is_some_and(|row| {
                row.capability
                    .as_ref()
                    .map(|c| (c.support, &c.reason, c.revision))
                    == Some((capability.support, &capability.reason, capability.revision))
            });
            if !unchanged {
                tx.put(CapabilityRow {
                    key,
                    harness_key: harness_key.to_owned(),
                    model_key: model_key.clone(),
                    capability: Some(capability),
                });
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredModel {
    pub model_key: String,
    pub label: String,
}

/// Local /v1 discovery seam (`GET /v1/models` on the owning host).
pub trait ModelDiscovery: Send + Sync {
    fn discover(
        &self,
        harness_key: &str,
        host_environment_id: &str,
    ) -> Io<'_, Result<Vec<DiscoveredModel>, v1::ProviderError>>;
}

/// Deterministic discovery adapter used by the fixture and tests.
pub struct StaticDiscovery(pub Vec<DiscoveredModel>);

impl ModelDiscovery for StaticDiscovery {
    fn discover(
        &self,
        _harness_key: &str,
        _host: &str,
    ) -> Io<'_, Result<Vec<DiscoveredModel>, v1::ProviderError>> {
        let models = self.0.clone();
        Box::pin(async move { Ok(models) })
    }
}

pub(crate) fn install_models(
    tx: &mut Tx,
    harness_key: &str,
    host_environment_id: &str,
    models: &[DiscoveredModel],
) -> Result<v1::Harness, crate::error::Rejection> {
    let mut harness = tx
        .get::<v1::Harness>(harness_key)
        .cloned()
        .ok_or_else(not_found)?;
    for model in models {
        let id = format!("{harness_key}/{}", model.model_key);
        tx.put(v1::Model {
            r#ref: Some(tx.make_ref("models", &id, 1)),
            harness_key: harness_key.to_owned(),
            model_key: model.model_key.clone(),
            label: model.label.clone(),
            host_environment_id: host_environment_id.to_owned(),
            discovered_at: Some(ts(tx.now)),
        });
    }
    harness.model_count = tx
        .rows::<v1::Model>()
        .values()
        .filter(|model| model.harness_key == harness_key)
        .count() as u64;
    if descriptor(&harness.adapter_key).family == AdapterFamily::LocalOpenAiCompatible
        && !models.is_empty()
    {
        harness.handshake_verified = true;
        harness.connection = Some(HarnessConnection::Connected as i32);
    }
    bump(&mut harness.r#ref);
    tx.put(harness.clone());
    project_capabilities(tx, harness_key);
    Ok(harness)
}

impl AkortDaemon {
    /// Runs discovery outside the writer, then commits the catalog and capability projection.
    pub async fn run_discovery(
        &self,
        harness_key: &str,
        host_environment_id: &str,
        discovery: &dyn ModelDiscovery,
    ) -> Result<v1::Harness, Status> {
        let host = host_environment_id.to_owned();
        let models = discovery
            .discover(harness_key, &host)
            .await
            .map_err(|error| Status::unavailable(error.reason_code))?;
        let key = harness_key.to_owned();
        self.host(move |tx| install_models(tx, &key, &host, &models))
            .await?
            .map_err(|_| Status::not_found("harness"))
    }
}

/// Raw adapter observation of a failed provider interaction, before classification.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderSignal {
    pub http_status: Option<u16>,
    pub network_failure: bool,
    pub quota_window: Option<QuotaWindowKind>,
    pub retry_after_ms: Option<u64>,
    pub resets_at: Option<chrono::DateTime<chrono::Utc>>,
    pub session_missing: bool,
    pub credential_rejected: bool,
    pub unknown_model: bool,
    pub invalid_route: bool,
    pub reason_code: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaWindowKind {
    Burst,
    FiveHour,
    Weekly,
}

/// Classifies once; confirmed macro exhaustion needs a five-hour/weekly window and a reset time.
pub fn classify(signal: &ProviderSignal) -> ErrorClass {
    if signal.credential_rejected || signal.unknown_model || signal.invalid_route {
        return ErrorClass::FatalConfig;
    }
    if signal.session_missing {
        return ErrorClass::SessionLost;
    }
    match signal.http_status {
        Some(429) => match (signal.quota_window, signal.resets_at) {
            (Some(QuotaWindowKind::FiveHour | QuotaWindowKind::Weekly), Some(_)) => {
                ErrorClass::MacroQuotaExhausted
            }
            _ => ErrorClass::MicroRateLimit,
        },
        Some(401 | 403) => ErrorClass::FatalConfig,
        Some(status) if (500..600).contains(&status) || status == 529 => ErrorClass::ProviderOutage,
        _ => ErrorClass::TransientNetwork,
    }
}

pub fn provider_error(signal: &ProviderSignal, route_ref: Option<v1::Ref>) -> v1::ProviderError {
    v1::ProviderError {
        class: Some(classify(signal) as i32),
        retry_after_ms: signal.retry_after_ms,
        resets_at: signal.resets_at.map(ts),
        route_ref,
        diagnostic_ref: None,
        reason_code: signal.reason_code.clone(),
    }
}
