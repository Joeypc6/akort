use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use akort_daemon::mesh::coord_tunnel::{CoordConfig, WakePrivacy};
use akort_daemon::{AkortDaemon, DaemonConfig};
use base64::Engine;

const POOL_SHUTDOWN: Duration = Duration::from_secs(5);
const SERVER_DRAIN: Duration = Duration::from_secs(5);

#[cfg(feature = "dev-insecure-plaintext")]
const USAGE: &str = "usage: akortd --state-dir <dir> [--listen 127.0.0.1:50051] [--listen-tls 0.0.0.0:50443] \
[--seed-atlas] [--environment-id <id>] [--environment-name <name>] [--allow-uncontained-local-workers] \
[--coord-url https://<relay>] [--coord-operator-pub <b64url>] [--coord-generic-wake] [--coord-ca <pem>] \
[--allow-insecure-plaintext-remote]";

#[cfg(not(feature = "dev-insecure-plaintext"))]
const USAGE: &str = "usage: akortd --state-dir <dir> [--listen 127.0.0.1:50051] [--listen-tls 0.0.0.0:50443] \
[--seed-atlas] [--environment-id <id>] [--environment-name <name>] [--allow-uncontained-local-workers] \
[--coord-url https://<relay>] [--coord-operator-pub <b64url>] [--coord-generic-wake] [--coord-ca <pem>] [--mesh-lanes [--mesh-work-root <dir>]]";

struct Args {
    listen: Option<SocketAddr>,
    listen_tls: Option<SocketAddr>,
    state_dir: PathBuf,
    seed_atlas: bool,
    environment_id: Option<String>,
    environment_name: Option<String>,
    allow_uncontained_local_workers: bool,
    /// Contained git and lanes (origin dispatch and peer); needs exclusive cgroup v2 delegation.
    mesh_lanes: bool,
    mesh_work_root: Option<PathBuf>,
    coord: Coord,
    #[cfg(feature = "dev-insecure-plaintext")]
    allow_insecure_plaintext_remote: bool,
}

/// Mode 2 settings; without `url` Mode 2 is off and nothing leaves the host.
#[derive(Debug, Default)]
struct Coord {
    url: Option<String>,
    operator_pub: Option<[u8; 32]>,
    generic_wake: bool,
    ca: Option<PathBuf>,
}

impl Coord {
    fn config(self) -> Result<CoordConfig, String> {
        let tls = match &self.url {
            Some(_) => Some(coord_tls(self.ca.as_deref())?),
            None => None,
        };
        Ok(CoordConfig {
            enabled: self.url.is_some(),
            coordination_url: self.url.unwrap_or_default(),
            operator_pub: self.operator_pub,
            wake_privacy: match self.generic_wake {
                true => WakePrivacy::Generic,
                false => WakePrivacy::Typed,
            },
            tls,
        })
    }
}

/// Web PKI roots by default; `--coord-ca` replaces them for a relay behind a private CA.
fn coord_tls(ca: Option<&std::path::Path>) -> Result<std::sync::Arc<rustls::ClientConfig>, String> {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    let mut roots = rustls::RootCertStore::empty();
    match ca {
        None => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
        Some(path) => {
            for cert in CertificateDer::pem_file_iter(path)
                .map_err(|e| format!("--coord-ca {}: {e}", path.display()))?
            {
                let cert = cert.map_err(|e| format!("--coord-ca {}: {e}", path.display()))?;
                roots
                    .add(cert)
                    .map_err(|e| format!("--coord-ca {}: {e}", path.display()))?;
            }
            if roots.is_empty() {
                return Err(format!("--coord-ca {}: no certificates", path.display()));
            }
        }
    }
    let config = rustls::ClientConfig::builder_with_provider(akort_mesh::tls::crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("coordination TLS: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(std::sync::Arc::new(config))
}

/// `env_coord_url` is `AKORT_COORD_URL`; `--coord-url` overrides it.
fn parse(
    mut argv: impl Iterator<Item = String>,
    env_coord_url: Option<String>,
) -> Result<Args, String> {
    let mut listen: Option<SocketAddr> = None;
    let mut listen_tls: Option<SocketAddr> = None;
    let mut state_dir = None;
    let mut seed_atlas = false;
    let mut environment_id = None;
    let mut environment_name = None;
    let mut allow_uncontained_local_workers = false;
    let mut mesh_lanes = false;
    let mut mesh_work_root = None;
    let mut coord = Coord {
        url: env_coord_url.filter(|url| !url.trim().is_empty()),
        ..Coord::default()
    };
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
            "--listen-tls" => {
                listen_tls = Some(
                    value("--listen-tls")?
                        .parse()
                        .map_err(|e| format!("--listen-tls: {e}"))?,
                );
            }
            "--state-dir" => state_dir = Some(PathBuf::from(value("--state-dir")?)),
            "--seed-atlas" => seed_atlas = true,
            "--mesh-lanes" => mesh_lanes = true,
            "--mesh-work-root" => mesh_work_root = Some(PathBuf::from(value("--mesh-work-root")?)),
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
            "--coord-url" => coord.url = Some(value("--coord-url")?),
            "--coord-operator-pub" => {
                let raw = value("--coord-operator-pub")?;
                let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(raw.trim_end_matches('='))
                    .map_err(|e| format!("--coord-operator-pub: {e}"))?;
                coord.operator_pub = Some(bytes.try_into().map_err(|_| {
                    "--coord-operator-pub: expected a 32-byte Ed25519 key".to_owned()
                })?);
            }
            "--coord-generic-wake" => coord.generic_wake = true,
            "--coord-ca" => coord.ca = Some(PathBuf::from(value("--coord-ca")?)),
            "-h" | "--help" => return Err(USAGE.to_owned()),
            other => return Err(format!("unknown argument {other:?}\n{USAGE}")),
        }
    }
    if let Some(url) = &coord.url {
        akort_daemon::mesh::coord_tunnel::tunnel_url(url)
            .map_err(|e| format!("--coord-url: {e}"))?;
    } else if coord.operator_pub.is_some() || coord.generic_wake || coord.ca.is_some() {
        return Err(
            "--coord-operator-pub, --coord-generic-wake and --coord-ca need --coord-url".into(),
        );
    }
    #[cfg(not(unix))]
    let listen = match listen {
        Some(addr) => Some(addr),
        None => Some("127.0.0.1:50051".parse().map_err(|e| format!("{e}"))?),
    };
    Ok(Args {
        listen,
        listen_tls,
        state_dir: state_dir.ok_or_else(|| format!("--state-dir is required\n{USAGE}"))?,
        seed_atlas,
        environment_id,
        environment_name,
        allow_uncontained_local_workers,
        mesh_lanes,
        mesh_work_root,
        coord,
        #[cfg(feature = "dev-insecure-plaintext")]
        allow_insecure_plaintext_remote,
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("__lane-shim") {
        return akort_daemon::mesh::lane_process::shim_main(std::env::args().skip(2));
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();
    let args = match parse(
        std::env::args().skip(1),
        std::env::var("AKORT_COORD_URL").ok(),
    ) {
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
    if let Some(root) = args.mesh_work_root.clone() {
        if !args.mesh_lanes {
            eprintln!("--mesh-work-root needs --mesh-lanes");
            return ExitCode::from(2);
        }
        config = config.with_mesh_work_root(root);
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
    let daemon = match AkortDaemon::open(config) {
        Ok(daemon) => daemon,
        Err(error) => {
            eprintln!("akortd: cannot open {}: {error}", args.state_dir.display());
            return ExitCode::FAILURE;
        }
    };
    let _mesh_lanes = if args.mesh_lanes {
        use akort_daemon::mesh::dispatch::{MeshLanesConfig, boot_mesh_lanes};
        match boot_mesh_lanes(&daemon, MeshLanesConfig::production()).await {
            Ok(lanes) => Some(lanes),
            Err(error) => {
                eprintln!("--mesh-lanes: {error}");
                daemon.shutdown();
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    let mesh_sweep = akort_daemon::mesh::host_keys::start(&daemon);
    // Held for the daemon's lifetime: dropping the handle turns Mode 2 off.
    let _mode2 = match args.coord.config().and_then(|config| {
        akort_daemon::mesh::coord_tunnel::start(&daemon, config).map_err(|e| e.to_string())
    }) {
        Ok(mode2) => mode2,
        Err(error) => {
            eprintln!("akortd: cannot start Mode 2: {error}");
            daemon.shutdown();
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
    let mcp_gateway = akort_daemon::mcp::McpGateway::new(daemon.clone(), mcp_authority, mcp_pool);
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
    let tls_listener = match args.listen_tls {
        Some(addr) => {
            let bound = async {
                let listener = tokio::net::TcpListener::bind(addr).await?;
                let bound = listener.local_addr()?;
                Ok::<_, std::io::Error>((listener, bound))
            };
            match bound.await {
                Ok(bound) => Some(bound),
                Err(error) => {
                    eprintln!("akortd: cannot listen for TLS on {addr}: {error}");
                    #[cfg(unix)]
                    {
                        let _ = std::fs::remove_file(&socket_path);
                        let _ = std::fs::remove_file(&mcp_socket_path);
                    }
                    daemon.shutdown();
                    return ExitCode::FAILURE;
                }
            }
        }
        None => None,
    };
    let tls_note = tls_listener
        .as_ref()
        .map(|(_, bound)| format!(" listen_tls={bound}"))
        .unwrap_or_default();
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
    if outbox_worker.is_none() {
        tracing::warn!("agent outbox worker already active; not starting the pool runner");
    }
    #[cfg(unix)]
    match &tcp_listener {
        Some((_, bound)) => println!(
            "akortd ready environment={} epoch={} socket={} mcp_socket={} listen={bound}{tls_note}",
            daemon.environment_id(),
            daemon.stream_epoch(),
            socket_path.display(),
            mcp_socket_path.display()
        ),
        None => println!(
            "akortd ready environment={} epoch={} socket={} mcp_socket={}{tls_note}",
            daemon.environment_id(),
            daemon.stream_epoch(),
            socket_path.display(),
            mcp_socket_path.display()
        ),
    }
    #[cfg(not(unix))]
    match &tcp_listener {
        Some((_, bound)) => println!(
            "akortd ready environment={} epoch={} listen={bound}{tls_note}",
            daemon.environment_id(),
            daemon.stream_epoch()
        ),
        None => println!(
            "akortd ready environment={} epoch={}{tls_note}",
            daemon.environment_id(),
            daemon.stream_epoch()
        ),
    }

    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let hibernation_task = hibernator.clone().spawn_until(stop_rx.clone());
    let signal_task = tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("shutdown requested");
        let _ = stop_tx.send(true);
    });

    let mut stop_seen = stop_rx.clone();
    let stopped = |mut rx: tokio::sync::watch::Receiver<bool>| async move {
        let _ = rx.wait_for(|v| *v).await;
    };
    let tcp_fut = async {
        match tcp_listener {
            Some((tcp, _)) => {
                akort_daemon::serve_with_shutdown(tcp, daemon.clone(), stopped(stop_rx.clone()))
                    .await
            }
            None => Ok(()),
        }
    };
    let tls_fut = async {
        match tls_listener {
            Some((tls, _)) => {
                akort_daemon::mesh::transport::serve_tls_listener_with_shutdown(
                    daemon.clone(),
                    tls,
                    stopped(stop_rx.clone()),
                )
                .await
            }
            None => Ok(()),
        }
    };
    #[cfg(unix)]
    let serve = async {
        let uds_fut = akort_daemon::server::serve_unix_listener_with_shutdown(
            uds_listener,
            daemon.clone(),
            stopped(stop_rx.clone()),
        );
        let mcp_fut = akort_daemon::mcp::serve_mcp_uds_with_shutdown(
            mcp_uds_listener,
            mcp_gateway.clone(),
            stopped(stop_rx.clone()),
        );
        tokio::try_join!(uds_fut, mcp_fut, tcp_fut, tls_fut).map(|((), (), (), ())| ())
    };
    #[cfg(not(unix))]
    let serve = async { tokio::try_join!(tcp_fut, tls_fut).map(|((), ())| ()) };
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
    let _ = mesh_sweep.await;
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

    fn args(list: &[&str], env: Option<&str>) -> Result<Args, String> {
        parse(
            list.iter().map(|arg| (*arg).to_owned()),
            env.map(str::to_owned),
        )
    }

    #[test]
    fn without_coord_url_mode2_is_off() {
        let parsed = args(&["--state-dir", "/tmp/s"], None).expect("parse");
        let config = parsed.coord.config().expect("config");
        assert!(!config.enabled);
        assert!(config.tls.is_none(), "no TLS config, no egress");
        let blank = args(&["--state-dir", "/tmp/s"], Some(" ")).expect("parse");
        assert!(!blank.coord.config().expect("config").enabled);
    }

    struct CountingConnector(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl akort_daemon::mesh::coord_tunnel::TunnelConnector for CountingConnector {
        type Link = akort_mesh::tunnel::TunnelClient;

        fn connect(
            &self,
            _: akort_mesh::tunnel::DeliveryCursor,
        ) -> impl Future<Output = Result<Self::Link, akort_mesh::tunnel::TunnelError>> + Send
        {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::future::pending()
        }
    }

    struct CountingHttp(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl akort_daemon::mesh::coord_tunnel::CoordHttp for CountingHttp {
        fn send(
            &self,
            _: akort_daemon::mesh::coord_tunnel::HttpRequest,
        ) -> impl Future<
            Output = Result<
                akort_daemon::mesh::coord_tunnel::HttpReply,
                akort_daemon::error::DaemonError,
            >,
        > + Send {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::future::pending()
        }
    }

    #[tokio::test]
    async fn without_coord_url_akortd_attempts_no_connection() {
        let dir = std::env::temp_dir().join(format!("akortd-mode2-off-{}", std::process::id()));
        let daemon = AkortDaemon::open(DaemonConfig::new(&dir)).expect("daemon");
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let config = || {
            args(&["--state-dir", "/tmp/s"], None)
                .expect("parse")
                .coord
                .config()
                .expect("config")
        };
        let tunnel = akort_daemon::mesh::coord_tunnel::start_with(
            &daemon,
            &config(),
            CountingConnector(attempts.clone()),
            CountingHttp(attempts.clone()),
        )
        .expect("off");
        assert!(tunnel.is_none());
        let production = akort_daemon::mesh::coord_tunnel::start(&daemon, config()).expect("off");
        assert!(production.is_none());
        tokio::task::yield_now().await;
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 0);
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn coord_url_must_be_https() {
        for url in [
            "http://relay.example",
            "relay.example",
            "https://",
            "https://r.example/?x",
        ] {
            assert!(
                args(&["--state-dir", "/tmp/s", "--coord-url", url], None).is_err(),
                "{url}"
            );
            assert!(
                args(&["--state-dir", "/tmp/s"], Some(url)).is_err(),
                "env {url}"
            );
        }
    }

    #[test]
    fn coord_flags_build_an_enabled_config() {
        let key = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([4u8; 32]);
        let parsed = args(
            &[
                "--state-dir",
                "/tmp/s",
                "--coord-url",
                "https://relay.example",
                "--coord-operator-pub",
                &key,
                "--coord-generic-wake",
            ],
            Some("http://ignored.example"),
        )
        .expect("flag overrides env");
        let config = parsed.coord.config().expect("config");
        assert!(config.enabled);
        assert_eq!(config.coordination_url, "https://relay.example");
        assert_eq!(config.operator_pub, Some([4; 32]));
        assert_eq!(config.wake_privacy, WakePrivacy::Generic);
        assert!(config.tls.is_some());
    }

    #[test]
    fn coord_options_need_a_url_and_valid_values() {
        assert!(args(&["--state-dir", "/tmp/s", "--coord-generic-wake"], None).is_err());
        assert!(
            args(
                &[
                    "--state-dir",
                    "/tmp/s",
                    "--coord-url",
                    "https://r.example",
                    "--coord-operator-pub",
                    "AAAA"
                ],
                None
            )
            .is_err()
        );
        let missing = args(
            &[
                "--state-dir",
                "/tmp/s",
                "--coord-url",
                "https://r.example",
                "--coord-ca",
                "/nonexistent.pem",
            ],
            None,
        )
        .expect("parse");
        assert!(missing.coord.config().is_err());
    }
}
