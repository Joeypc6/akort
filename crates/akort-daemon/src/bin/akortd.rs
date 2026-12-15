use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use akort_daemon::{AkortDaemon, DaemonConfig};

const POOL_SHUTDOWN: Duration = Duration::from_secs(5);
const SERVER_DRAIN: Duration = Duration::from_secs(5);

#[cfg(feature = "dev-insecure-plaintext")]
const USAGE: &str = "usage: akortd --state-dir <dir> [--listen 127.0.0.1:50051] [--seed-atlas] \
[--environment-id <id>] [--environment-name <name>] [--allow-uncontained-local-workers] \
[--allow-insecure-plaintext-remote]";

#[cfg(not(feature = "dev-insecure-plaintext"))]
const USAGE: &str = "usage: akortd --state-dir <dir> [--listen 127.0.0.1:50051] [--seed-atlas] \
[--environment-id <id>] [--environment-name <name>] [--allow-uncontained-local-workers]";

struct Args {
    listen: Option<SocketAddr>,
    state_dir: PathBuf,
    seed_atlas: bool,
    environment_id: Option<String>,
    environment_name: Option<String>,
    allow_uncontained_local_workers: bool,
    #[cfg(feature = "dev-insecure-plaintext")]
    allow_insecure_plaintext_remote: bool,
}

fn parse(mut argv: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut listen: Option<SocketAddr> = None;
    let mut state_dir = None;
    let mut seed_atlas = false;
    let mut environment_id = None;
    let mut environment_name = None;
    let mut allow_uncontained_local_workers = false;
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
            "-h" | "--help" => return Err(USAGE.to_owned()),
            other => return Err(format!("unknown argument {other:?}\n{USAGE}")),
        }
    }
    #[cfg(not(unix))]
    let listen = match listen {
        Some(addr) => Some(addr),
        None => Some("127.0.0.1:50051".parse().map_err(|e| format!("{e}"))?),
    };
    Ok(Args {
        listen,
        state_dir: state_dir.ok_or_else(|| format!("--state-dir is required\n{USAGE}"))?,
        seed_atlas,
        environment_id,
        environment_name,
        allow_uncontained_local_workers,
        #[cfg(feature = "dev-insecure-plaintext")]
        allow_insecure_plaintext_remote,
    })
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
    let args = match parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}");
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
    let mcp_authority = match akort_daemon::mcp::McpTokenAuthority::new() {
        Ok(authority) => authority,
        Err(error) => {
            eprintln!("akortd: cannot initialize MCP token authority: {error}");
            daemon.shutdown();
            return ExitCode::FAILURE;
        }
    };
    let mcp_pool = akort_daemon::mcp::ExternalMcpPool::with_config(
        akort_daemon::mcp::ExternalPoolConfig::from_daemon(&daemon),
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
    let turn_observer = std::sync::Arc::new(akort_daemon::harness::pool::AdvisoryBridge::new(
        daemon.clone(),
        mcp_gateway.advisories().clone(),
    ));
    let adapters = akort_daemon::harness::pool::AdapterRegistry::production_observed(
        std::sync::Arc::new(akort_daemon::process::ProcfsHost),
        turn_observer,
    );
    tracing::info!(
        adapters = ?adapters.adapter_keys().collect::<Vec<_>>(),
        "adapter turn events feed the gateway advisory tracker"
    );
    let hibernator = std::sync::Arc::new(
        akort_daemon::harness::hibernation::Hibernator::new(
            daemon.clone(),
            akort_daemon::harness::memory::default_sampler(),
            std::sync::Arc::new(akort_daemon::clock::SystemClock),
            std::sync::Arc::new(akort_daemon::process::ProcfsHost),
        )
        .with_registry(&adapters),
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
    let outbox_worker =
        akort_daemon::harness::runner::spawn_outbox_worker(&daemon, &adapters, hibernator.clone());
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
