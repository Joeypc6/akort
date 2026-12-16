use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use akort_daemon::containment::ContainmentPolicy;
use akort_daemon::harness::adapters::claude::McpBridge;
use akort_daemon::harness::pool::AdapterConfigs;
use akort_daemon::{Actor, AkortDaemon, DaemonConfig, v1};

const POOL_SHUTDOWN: Duration = Duration::from_secs(5);
const SERVER_DRAIN: Duration = Duration::from_secs(5);

#[cfg(feature = "dev-insecure-plaintext")]
const USAGE: &str = "usage: akortd --state-dir <dir> [--listen 127.0.0.1:50051] [--seed-atlas] \
[--environment-id <id>] [--environment-name <name>] [--allow-uncontained-local-workers] \
[--workspace <id>=<dir>]... [--local-chat-workspace <dir>] [--mcp-bridge <cmd> [--mcp-bridge-arg <arg>]...] \
[--adapter-bin <adapter>=<path>]... [--allow-insecure-plaintext-remote]";

#[cfg(not(feature = "dev-insecure-plaintext"))]
const USAGE: &str = "usage: akortd --state-dir <dir> [--listen 127.0.0.1:50051] [--seed-atlas] \
[--environment-id <id>] [--environment-name <name>] [--allow-uncontained-local-workers] \
[--workspace <id>=<dir>]... [--local-chat-workspace <dir>] [--mcp-bridge <cmd> [--mcp-bridge-arg <arg>]...] \
[--adapter-bin <adapter>=<path>]...";

/// Path-list (`:`-separated on unix) of `<id>=<dir>` entries, merged with `--workspace`.
const WORKSPACES_ENV: &str = "AKORT_WORKSPACES";
const LOCAL_CHAT_WORKSPACE: &str = "Local Chat";
/// Command Claude sessions run as their stdio MCP server; overridden by `--mcp-bridge`.
const MCP_BRIDGE_ENV: &str = "AKORT_MCP_BRIDGE";

struct Args {
    listen: Option<SocketAddr>,
    state_dir: PathBuf,
    seed_atlas: bool,
    local_chat_workspace: Option<PathBuf>,
    environment_id: Option<String>,
    environment_name: Option<String>,
    allow_uncontained_local_workers: bool,
    workspaces: Vec<(String, PathBuf)>,
    mcp_bridge: Option<McpBridge>,
    adapter_bins: Vec<(String, PathBuf)>,
    #[cfg(feature = "dev-insecure-plaintext")]
    allow_insecure_plaintext_remote: bool,
}

/// Production adapter configs rooted at the daemon's (absolute) state dir; adapters missing required config refuse launches.
fn adapter_configs(args: &Args) -> Result<AdapterConfigs, String> {
    let state_dir = std::path::absolute(&args.state_dir)
        .map_err(|error| format!("--state-dir {}: {error}", args.state_dir.display()))?;
    let mut configs = AdapterConfigs::default();
    configs.claude.state_dir = Some(state_dir.clone());
    configs.claude.mcp_bridge = args.mcp_bridge.clone();
    configs.claude.containment = ContainmentPolicy::new()
        .with_allow_uncontained_local_workers(args.allow_uncontained_local_workers);
    configs.claude.egress_proxy = true;
    configs.acp.state_dir = Some(state_dir.clone());
    configs.codex.state_dir = state_dir.join("codex");
    configs.opencode.state_dir = state_dir.join("opencode");
    for (adapter, binary) in &args.adapter_bins {
        let slot = match adapter.as_str() {
            "claude" => &mut configs.claude.binary,
            "codex" => &mut configs.codex.binary,
            "opencode" => &mut configs.opencode.binary,
            "antigravity" => &mut configs.acp.binary,
            other => return Err(format!("--adapter-bin: no adapter {other:?} runs a binary")),
        };
        *slot = binary.clone();
    }
    Ok(configs)
}

fn workspace_entry(raw: &str, source: &str) -> Result<(String, PathBuf), String> {
    match raw.split_once('=') {
        Some((id, dir)) if !id.trim().is_empty() && !dir.is_empty() => {
            Ok((id.to_owned(), PathBuf::from(dir)))
        }
        _ => Err(format!("{source}: expected <id>=<dir>, got {raw:?}")),
    }
}

fn parse(
    mut argv: impl Iterator<Item = String>,
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<Args, String> {
    let mut listen: Option<SocketAddr> = None;
    let mut state_dir = None;
    let mut seed_atlas = false;
    let mut local_chat_workspace = None;
    let mut environment_id = None;
    let mut environment_name = None;
    let mut allow_uncontained_local_workers = false;
    let mut workspaces = Vec::new();
    let mut bridge_command = env(MCP_BRIDGE_ENV)
        .map(|raw| {
            raw.into_string()
                .map_err(|raw| format!("{MCP_BRIDGE_ENV}: {raw:?} is not UTF-8"))
        })
        .transpose()?
        .filter(|command| !command.is_empty());
    let mut bridge_args = Vec::new();
    let mut adapter_bins = Vec::new();
    for entry in env(WORKSPACES_ENV).iter().flat_map(std::env::split_paths) {
        let raw = entry
            .to_str()
            .ok_or_else(|| format!("{WORKSPACES_ENV}: entry {entry:?} is not UTF-8"))?;
        if !raw.is_empty() {
            workspaces.push(workspace_entry(raw, WORKSPACES_ENV)?);
        }
    }
    #[cfg(feature = "dev-insecure-plaintext")]
    let mut allow_insecure_plaintext_remote = false;
    while let Some(arg) = argv.next() {
        let mut value = |name: &str| argv.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--listen" => {
                listen = Some(
                    value("--listen")?
                        .parse()
                        .map_err(|e| format!("--listen: {e}"))?,
                );
            }
            "--state-dir" => state_dir = Some(PathBuf::from(value("--state-dir")?)),
            "--seed-atlas" => seed_atlas = true,
            "--local-chat-workspace" => {
                local_chat_workspace = Some(PathBuf::from(value("--local-chat-workspace")?));
            }
            "--allow-uncontained-local-workers" => allow_uncontained_local_workers = true,
            #[cfg(feature = "dev-insecure-plaintext")]
            "--allow-insecure-plaintext-remote" => allow_insecure_plaintext_remote = true,
            #[cfg(not(feature = "dev-insecure-plaintext"))]
            "--allow-insecure-plaintext-remote" => {
                return Err(
                    "--allow-insecure-plaintext-remote is disabled in release builds (requires feature dev-insecure-plaintext)"
                        .to_owned(),
                );
            }
            "--environment-id" => environment_id = Some(value("--environment-id")?),
            "--environment-name" => environment_name = Some(value("--environment-name")?),
            "--workspace" => {
                workspaces.push(workspace_entry(&value("--workspace")?, "--workspace")?)
            }
            "--mcp-bridge" => bridge_command = Some(value("--mcp-bridge")?),
            "--mcp-bridge-arg" => bridge_args.push(value("--mcp-bridge-arg")?),
            "--adapter-bin" => {
                adapter_bins.push(workspace_entry(&value("--adapter-bin")?, "--adapter-bin")?)
            }
            "-h" | "--help" => return Err(USAGE.to_owned()),
            other => return Err(format!("unknown argument {other:?}\n{USAGE}")),
        }
    }
    #[cfg(not(unix))]
    let listen = match listen {
        Some(addr) => Some(addr),
        None => Some("127.0.0.1:50051".parse().map_err(|e| format!("{e}"))?),
    };
    let mcp_bridge = match (bridge_command, bridge_args.is_empty()) {
        (Some(command), _) => Some(McpBridge {
            command,
            args: bridge_args,
        }),
        (None, true) => None,
        (None, false) => return Err("--mcp-bridge-arg needs --mcp-bridge".to_owned()),
    };
    Ok(Args {
        listen,
        state_dir: state_dir.ok_or_else(|| format!("--state-dir is required\n{USAGE}"))?,
        seed_atlas,
        local_chat_workspace,
        environment_id,
        environment_name,
        allow_uncontained_local_workers,
        workspaces,
        mcp_bridge,
        adapter_bins,
        #[cfg(feature = "dev-insecure-plaintext")]
        allow_insecure_plaintext_remote,
    })
}

async fn ensure_local_chat_project(daemon: &AkortDaemon) -> Result<(), String> {
    let exists = daemon.read(|state| {
        state.rows::<v1::Project>().values().any(|project| {
            project
                .workspace_ref
                .as_ref()
                .is_some_and(|reference| reference.id == LOCAL_CHAT_WORKSPACE)
        })
    });
    if exists {
        return Ok(());
    }
    let environment_id = daemon.environment_id().to_owned();
    let owner = Actor::owner();
    let receipt = daemon
        .submit(
            &owner,
            v1::CreateProjectRequest {
                meta: Some(v1::CommandMeta {
                    client_request_id: uuid::Uuid::now_v7().to_string(),
                    device_id: owner.device.clone(),
                    target: Some(v1::Target {
                        environment_id: environment_id.clone(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                workspace_ref: Some(v1::Ref {
                    kind: "workspaces".into(),
                    id: LOCAL_CHAT_WORKSPACE.into(),
                    environment_id,
                    ..Default::default()
                }),
            },
        )
        .await
        .map_err(|error| error.to_string())?;
    if receipt.phase != Some(v1::ReceiptPhase::Completed as i32) {
        return Err("daemon rejected project creation".into());
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();
    let (mut args, adapter_configs) =
        match parse(std::env::args().skip(1), |name| std::env::var_os(name))
            .and_then(|args| adapter_configs(&args).map(|configs| (args, configs)))
        {
            Ok(parsed) => parsed,
            Err(message) => {
                eprintln!("{message}");
                return ExitCode::from(2);
            }
        };
    if adapter_configs.claude.mcp_bridge.is_none() {
        tracing::warn!("no --mcp-bridge / {MCP_BRIDGE_ENV}: claude sessions refuse to launch");
    }
    if let Some(directory) = args.local_chat_workspace.clone() {
        args.workspaces
            .push((LOCAL_CHAT_WORKSPACE.into(), directory));
    }
    let workspaces =
        match akort_daemon::harness::workspace::WorkspaceResolver::new(args.workspaces.clone()) {
            Ok(resolver) => std::sync::Arc::new(resolver),
            Err(error) => {
                eprintln!("akortd: {error}");
                return ExitCode::from(2);
            }
        };
    let mut config = DaemonConfig::new(&args.state_dir)
        .with_allow_uncontained_local_workers(args.allow_uncontained_local_workers);
    #[cfg(feature = "dev-insecure-plaintext")]
    {
        config = config.with_insecure_plaintext_remote(args.allow_insecure_plaintext_remote);
    }
    if let Some(id) = args.environment_id {
        config.environment_id = Some(id);
    }
    if let Some(name) = args.environment_name {
        config.environment_name = name;
    }
    if args.seed_atlas {
        config = config.with_atlas_seed();
    }
    if args.allow_uncontained_local_workers {
        tracing::warn!(
            audit = true,
            state_dir = %args.state_dir.display(),
            "akortd started with --allow-uncontained-local-workers (unsafe dev override)"
        );
    }
    let verify_config = config.verify.clone();
    let maintenance_interval = config.maintenance_interval;
    let daemon = match AkortDaemon::open(config) {
        Ok(daemon) => daemon,
        Err(error) => {
            eprintln!("akortd: cannot open {}: {error}", args.state_dir.display());
            return ExitCode::FAILURE;
        }
    };
    if args.local_chat_workspace.is_some()
        && let Err(error) = ensure_local_chat_project(&daemon).await
    {
        eprintln!("akortd: could not initialize the Local Chat project: {error}");
        daemon.shutdown();
        return ExitCode::FAILURE;
    }
    let mcp_authority = match akort_daemon::mcp::McpTokenAuthority::new() {
        Ok(authority) => authority,
        Err(error) => {
            eprintln!("akortd: cannot initialize MCP token authority: {error}");
            daemon.shutdown();
            return ExitCode::FAILURE;
        }
    };
    let mcp_pool = akort_daemon::mcp::ExternalMcpPool::with_config(
        akort_daemon::mcp::ExternalPoolConfig::from_daemon(&daemon)
            .with_workspaces(workspaces.clone()),
    );
    let mcp_gateway = akort_daemon::mcp::McpGateway::with_seams(
        daemon.clone(),
        std::sync::Arc::new(mcp_authority),
        std::sync::Arc::new(mcp_pool),
        akort_daemon::mcp::McpGatewayConfig::new(),
        std::sync::Arc::new(akort_daemon::mcp::advisories::AdvisoryTracker::new()),
        std::sync::Arc::new(akort_daemon::docs::DocHints::new(daemon.clone())),
    );
    let rotation_sink = std::sync::Arc::new(akort_daemon::mission::rotation::RotationSink::new(
        daemon.clone(),
    ));
    mcp_gateway
        .advisories()
        .set_context_sink(rotation_sink.clone());
    mcp_gateway.advisories().set_direct_work_sink(rotation_sink);
    let turn_ledger = std::sync::Arc::new(akort_daemon::harness::settle::TurnLedger::new(
        daemon.clone(),
    ));
    let turn_observer: std::sync::Arc<dyn akort_daemon::harness::pool::TurnObserver> =
        std::sync::Arc::new(akort_daemon::harness::settle::FanOut(vec![
            std::sync::Arc::new(akort_daemon::harness::pool::AdvisoryBridge::new(
                daemon.clone(),
                mcp_gateway.advisories().clone(),
            )),
            std::sync::Arc::new(akort_daemon::harness::settle::SettlementBridge::new(
                turn_ledger.clone(),
            )),
            std::sync::Arc::new(akort_daemon::harness::pool::UsageRecorder::new(
                daemon.clone(),
                std::sync::Arc::new(akort_daemon::telemetry::UsageCallWriter::new(
                    daemon.clone(),
                )),
            )),
        ]));
    let agent_sockets = akort_daemon::harness::agent_sockets::AgentSockets::new(
        adapter_configs
            .claude
            .state_dir
            .clone()
            .expect("adapter_configs roots claude at the absolute state dir"),
        mcp_gateway.clone(),
        Some(akort_daemon::containment::egress::EgressPolicy::new()),
    );
    let adapters = akort_daemon::harness::pool::AdapterRegistry::production_with(
        std::sync::Arc::new(akort_daemon::process::ProcfsHost),
        Some(turn_observer),
        adapter_configs,
    );
    let adapters = match adapters.get("claude") {
        Some(claude) => adapters.with(std::sync::Arc::new(
            akort_daemon::harness::agent_sockets::WithAgentSockets::new(
                claude,
                agent_sockets.clone(),
            ),
        )),
        None => adapters,
    };
    tracing::info!(
        adapters = ?adapters.adapter_keys().collect::<Vec<_>>(),
        "adapter turn events feed the advisory tracker and turn settlement"
    );
    let hibernator = std::sync::Arc::new(
        akort_daemon::harness::hibernation::Hibernator::new(
            daemon.clone(),
            akort_daemon::harness::memory::default_sampler(),
            std::sync::Arc::new(akort_daemon::clock::SystemClock),
            std::sync::Arc::new(akort_daemon::process::ProcfsHost),
        )
        .with_registry(&adapters)
        .with_launch_specs(workspaces.clone()),
    );
    let mcp_drain_consumer =
        akort_daemon::harness::spawn_mcp_drain_consumer(daemon.clone(), mcp_gateway.pool().clone());
    #[cfg(unix)]
    let (socket_path, uds_listener) = {
        let path = args.state_dir.join(akort_daemon::daemon::UNIX_SOCKET_FILE);
        match akort_daemon::server::bind_uds(&path).await {
            Ok(listener) => (path, listener),
            Err(error) => {
                eprintln!(
                    "akortd: cannot bind unix socket {}: {error}",
                    path.display()
                );
                daemon.shutdown();
                return ExitCode::FAILURE;
            }
        }
    };
    #[cfg(unix)]
    let (mcp_socket_path, mcp_uds_listener) = {
        let path = args.state_dir.join(akort_daemon::mcp::MCP_SOCKET_FILE);
        match akort_daemon::mcp::bind_mcp_uds(&path).await {
            Ok(listener) => (path, listener),
            Err(error) => {
                eprintln!(
                    "akortd: cannot bind MCP unix socket {}: {error}",
                    path.display()
                );
                let _ = std::fs::remove_file(&socket_path);
                daemon.shutdown();
                return ExitCode::FAILURE;
            }
        }
    };
    let tcp_listener = match args.listen {
        Some(addr) => {
            let listener = match tokio::net::TcpListener::bind(addr).await {
                Ok(listener) => listener,
                Err(error) => {
                    eprintln!("akortd: cannot listen on {addr}: {error}");
                    #[cfg(unix)]
                    {
                        let _ = std::fs::remove_file(&socket_path);
                        let _ = std::fs::remove_file(&mcp_socket_path);
                    }
                    daemon.shutdown();
                    return ExitCode::FAILURE;
                }
            };
            let bound = match listener.local_addr() {
                Ok(bound) => bound,
                Err(error) => {
                    eprintln!("akortd: cannot read listener address: {error}");
                    #[cfg(unix)]
                    {
                        let _ = std::fs::remove_file(&socket_path);
                        let _ = std::fs::remove_file(&mcp_socket_path);
                    }
                    daemon.shutdown();
                    return ExitCode::FAILURE;
                }
            };
            if let Err(error) = daemon.check_plaintext_listener(bound) {
                eprintln!("akortd: {error}");
                #[cfg(unix)]
                {
                    let _ = std::fs::remove_file(&socket_path);
                    let _ = std::fs::remove_file(&mcp_socket_path);
                }
                daemon.shutdown();
                return ExitCode::FAILURE;
            }
            Some((listener, bound))
        }
        None => None,
    };
    let boot = async {
        let adopted = mcp_gateway
            .pool()
            .reconcile_from_store(&daemon)
            .await
            .map_err(|error| format!("MCP pool reconciliation failed: {error}"))?;
        let settled = hibernator
            .reconcile_on_boot()
            .await
            .map_err(|error| format!("hibernation boot reconciliation failed: {error}"))?;
        akort_daemon::maintenance::boot_pass(&daemon, &verify_config)
            .await
            .map_err(|error| format!("maintenance boot pass failed: {error}"))?;
        tracing::info!(adopted, settled = settled.len(), "boot reconciliation");
        Ok::<(), String>(())
    };
    if let Err(message) = boot.await {
        eprintln!("akortd: {message}");
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(&socket_path);
            let _ = std::fs::remove_file(&mcp_socket_path);
        }
        mcp_drain_consumer.stop().await;
        daemon.shutdown();
        return ExitCode::FAILURE;
    }
    let outbox_worker = akort_daemon::harness::runner::spawn_outbox_worker(
        &daemon,
        &adapters,
        hibernator.clone(),
        turn_ledger.clone(),
    );
    let verify_worker = akort_daemon::plan_engine::verify::spawn_verify_worker(
        daemon.clone(),
        verify_config.clone(),
    );
    let revocation_worker =
        akort_daemon::process::revocation::spawn_revocation_worker(daemon.clone());
    let maintenance_task = akort_daemon::maintenance::spawn_maintenance(
        daemon.clone(),
        verify_config,
        maintenance_interval,
    );
    if outbox_worker.is_none() {
        tracing::warn!("agent outbox worker already active; not starting the pool runner");
    }
    #[cfg(unix)]
    match &tcp_listener {
        Some((_, bound)) => println!(
            "akortd ready environment={} epoch={} socket={} mcp_socket={} listen={bound}",
            daemon.environment_id(),
            daemon.stream_epoch(),
            socket_path.display(),
            mcp_socket_path.display()
        ),
        None => println!(
            "akortd ready environment={} epoch={} socket={} mcp_socket={}",
            daemon.environment_id(),
            daemon.stream_epoch(),
            socket_path.display(),
            mcp_socket_path.display()
        ),
    }
    #[cfg(not(unix))]
    if let Some((_, bound)) = &tcp_listener {
        println!(
            "akortd ready environment={} epoch={} listen={bound}",
            daemon.environment_id(),
            daemon.stream_epoch()
        );
    }

    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let hibernation_task = hibernator.clone().spawn_until(stop_rx.clone());
    let signal_task = tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("shutdown requested");
        let _ = stop_tx.send(true);
    });

    let mut stop_seen = stop_rx.clone();
    #[cfg(unix)]
    let serve = async {
        match tcp_listener {
            Some((tcp, _)) => {
                let mut rx_uds = stop_rx.clone();
                let mut rx_mcp = stop_rx.clone();
                let mut rx_tcp = stop_rx;
                let uds_fut = akort_daemon::server::serve_unix_listener_with_shutdown(
                    uds_listener,
                    daemon.clone(),
                    async move {
                        let _ = rx_uds.wait_for(|v| *v).await;
                    },
                );
                let mcp_fut = akort_daemon::mcp::serve_mcp_uds_with_shutdown(
                    mcp_uds_listener,
                    mcp_gateway.clone(),
                    async move {
                        let _ = rx_mcp.wait_for(|v| *v).await;
                    },
                );
                let tcp_fut = akort_daemon::serve_with_shutdown(tcp, daemon.clone(), async move {
                    let _ = rx_tcp.wait_for(|v| *v).await;
                });
                tokio::try_join!(uds_fut, mcp_fut, tcp_fut).map(|((), (), ())| ())
            }
            None => {
                let mut rx_uds = stop_rx.clone();
                let mut rx_mcp = stop_rx;
                let uds_fut = akort_daemon::server::serve_unix_listener_with_shutdown(
                    uds_listener,
                    daemon.clone(),
                    async move {
                        let _ = rx_uds.wait_for(|v| *v).await;
                    },
                );
                let mcp_fut = akort_daemon::mcp::serve_mcp_uds_with_shutdown(
                    mcp_uds_listener,
                    mcp_gateway.clone(),
                    async move {
                        let _ = rx_mcp.wait_for(|v| *v).await;
                    },
                );
                tokio::try_join!(uds_fut, mcp_fut).map(|((), ())| ())
            }
        }
    };

    #[cfg(not(unix))]
    let serve = async {
        match tcp_listener {
            Some((tcp, _)) => {
                let mut rx_tcp = stop_rx;
                akort_daemon::serve_with_shutdown(tcp, daemon.clone(), async move {
                    let _ = rx_tcp.wait_for(|v| *v).await;
                })
                .await
            }
            None => Ok(()),
        }
    };
    tokio::pin!(serve);

    let finished = tokio::select! {
        served = &mut serve => Some(served),
        _ = stop_seen.wait_for(|v| *v) => None,
    };
    let now = tokio::time::Instant::now();
    akort_daemon::harness::runner::shutdown_dispatch(
        &hibernator,
        outbox_worker,
        now + akort_daemon::harness::hibernation::RESUME_DRAIN,
        now + 2 * akort_daemon::harness::hibernation::RESUME_DRAIN,
    )
    .await;
    agent_sockets.shutdown().await;
    let pool_down = mcp_gateway
        .pool()
        .shutdown(tokio::time::Instant::now() + POOL_SHUTDOWN);
    let served = match finished {
        Some(served) => {
            pool_down.await;
            served
        }
        None => {
            let (_, bounded) =
                tokio::join!(pool_down, tokio::time::timeout(SERVER_DRAIN, &mut serve));
            bounded.unwrap_or_else(|_| {
                tracing::warn!("servers did not drain in time; shutting down anyway");
                Ok(())
            })
        }
    };
    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(&socket_path);
        let _ = std::fs::remove_file(&mcp_socket_path);
    }

    signal_task.abort();
    let _ = signal_task.await;
    mcp_drain_consumer.stop().await;
    let _ = hibernation_task.await;
    daemon.shutdown();
    let _ = tokio::join!(verify_worker, revocation_worker, maintenance_task);
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("akortd: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let vars: Vec<(String, OsString)> = vars
            .iter()
            .map(|(name, value)| ((*name).to_owned(), OsString::from(value)))
            .collect();
        move |name| {
            vars.iter()
                .find(|(var, _)| var == name)
                .map(|(_, value)| value.clone())
        }
    }

    fn no_env(_: &str) -> Option<OsString> {
        None
    }

    fn args(raw: &[&str]) -> impl Iterator<Item = String> {
        raw.iter()
            .map(|arg| (*arg).to_owned())
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn workspaces_merge_env_and_repeated_flags() {
        let joined = std::env::join_paths(["env-a=/srv/a", "", "env-b=/srv/b"]).unwrap();
        let parsed = parse(
            args(&["--state-dir", "/s", "--workspace", "cli=/srv/c=d"]),
            env(&[(WORKSPACES_ENV, joined.to_str().unwrap())]),
        )
        .unwrap();
        assert_eq!(
            parsed.workspaces,
            [
                ("env-a".to_owned(), PathBuf::from("/srv/a")),
                ("env-b".to_owned(), PathBuf::from("/srv/b")),
                ("cli".to_owned(), PathBuf::from("/srv/c=d")),
            ]
        );
    }

    #[test]
    fn malformed_workspace_entries_are_startup_errors() {
        for bad in ["nodir", "=/srv/x", " =/srv/x", "id="] {
            assert!(
                parse(args(&["--state-dir", "/s", "--workspace", bad]), no_env).is_err(),
                "{bad:?}"
            );
            assert!(
                parse(args(&["--state-dir", "/s"]), env(&[(WORKSPACES_ENV, bad)])).is_err(),
                "env {bad:?}"
            );
        }
        assert!(parse(args(&["--state-dir", "/s", "--workspace"]), no_env).is_err());
    }

    #[test]
    fn production_adapter_configs_are_rooted_at_the_state_dir() {
        let parsed = parse(
            args(&[
                "--state-dir",
                "/var/akort",
                "--allow-uncontained-local-workers",
                "--mcp-bridge",
                "/usr/bin/akort-mcp",
                "--mcp-bridge-arg",
                "--stdio",
                "--adapter-bin",
                "antigravity=/opt/ag/bin/antigravity",
            ]),
            no_env,
        )
        .unwrap();
        let configs = adapter_configs(&parsed).unwrap();
        let root = PathBuf::from("/var/akort");
        assert_eq!(configs.claude.state_dir, Some(root.clone()));
        assert_eq!(configs.acp.state_dir, Some(root.clone()));
        assert_eq!(configs.codex.state_dir, root.join("codex"));
        assert_eq!(configs.opencode.state_dir, root.join("opencode"));
        assert_eq!(
            configs.claude.mcp_bridge,
            Some(McpBridge {
                command: "/usr/bin/akort-mcp".into(),
                args: vec!["--stdio".into()],
            })
        );
        assert!(configs.claude.containment.allow_uncontained_local_workers);
        assert!(
            configs.claude.egress_proxy,
            "claude reaches its provider through the agent's egress proxy"
        );
        assert_eq!(configs.acp.binary, PathBuf::from("/opt/ag/bin/antigravity"));
    }

    #[test]
    fn mcp_bridge_comes_from_the_env_and_a_relative_state_dir_is_made_absolute() {
        let parsed = parse(
            args(&["--state-dir", "rel/state"]),
            env(&[(MCP_BRIDGE_ENV, "akort-mcp")]),
        )
        .unwrap();
        let configs = adapter_configs(&parsed).unwrap();
        assert_eq!(
            configs.claude.mcp_bridge.map(|bridge| bridge.command),
            Some("akort-mcp".to_owned())
        );
        let state_dir = configs.claude.state_dir.unwrap();
        assert!(state_dir.is_absolute() && state_dir.ends_with("rel/state"));
        assert!(!configs.claude.containment.allow_uncontained_local_workers);
    }

    #[test]
    fn without_a_bridge_claude_stays_unconfigured_and_bad_adapter_flags_fail_startup() {
        let parsed = parse(args(&["--state-dir", "/s"]), no_env).unwrap();
        assert_eq!(adapter_configs(&parsed).unwrap().claude.mcp_bridge, None);
        assert!(
            parse(
                args(&["--state-dir", "/s", "--mcp-bridge-arg", "x"]),
                no_env
            )
            .is_err()
        );
        let unknown = parse(
            args(&["--state-dir", "/s", "--adapter-bin", "local-v1=/x"]),
            no_env,
        )
        .unwrap();
        assert!(adapter_configs(&unknown).is_err());
    }
}
