//! `akortd --listen 127.0.0.1:50051 --state-dir <dir> [--seed-atlas]`

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use akort_daemon::{AkortDaemon, DaemonConfig};

const USAGE: &str = "usage: akortd --state-dir <dir> [--listen 127.0.0.1:50051] [--seed-atlas] \
[--environment-id <id>] [--environment-name <name>]";

struct Args {
    listen: SocketAddr,
    state_dir: PathBuf,
    seed_atlas: bool,
    environment_id: Option<String>,
    environment_name: Option<String>,
}

fn parse(mut argv: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut listen: SocketAddr = "127.0.0.1:50051".parse().map_err(|e| format!("{e}"))?;
    let mut state_dir = None;
    let mut seed_atlas = false;
    let mut environment_id = None;
    let mut environment_name = None;
    while let Some(arg) = argv.next() {
        let mut value = |name: &str| argv.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--listen" => {
                listen = value("--listen")?
                    .parse()
                    .map_err(|e| format!("--listen: {e}"))?;
            }
            "--state-dir" => state_dir = Some(PathBuf::from(value("--state-dir")?)),
            "--seed-atlas" => seed_atlas = true,
            "--environment-id" => environment_id = Some(value("--environment-id")?),
            "--environment-name" => environment_name = Some(value("--environment-name")?),
            "-h" | "--help" => return Err(USAGE.to_owned()),
            other => return Err(format!("unknown argument {other:?}\n{USAGE}")),
        }
    }
    Ok(Args {
        listen,
        state_dir: state_dir.ok_or_else(|| format!("--state-dir is required\n{USAGE}"))?,
        seed_atlas,
        environment_id,
        environment_name,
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
    let mut config = DaemonConfig::new(&args.state_dir);
    if let Some(id) = args.environment_id {
        config.environment_id = Some(id);
    }
    if let Some(name) = args.environment_name {
        config.environment_name = name;
    }
    if args.seed_atlas {
        config = config.with_atlas_seed();
    }
    let daemon = match AkortDaemon::open(config) {
        Ok(daemon) => daemon,
        Err(error) => {
            eprintln!("akortd: cannot open {}: {error}", args.state_dir.display());
            return ExitCode::FAILURE;
        }
    };
    let listener = match tokio::net::TcpListener::bind(args.listen).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("akortd: cannot listen on {}: {error}", args.listen);
            return ExitCode::FAILURE;
        }
    };
    let bound = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_default();
    println!(
        "akortd ready environment={} epoch={} listen={bound}",
        daemon.environment_id(),
        daemon.stream_epoch()
    );
    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("shutdown requested");
    };
    let served = akort_daemon::serve_with_shutdown(listener, daemon.clone(), shutdown).await;
    daemon.shutdown();
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("akortd: {error}");
            ExitCode::FAILURE
        }
    }
}
