//! `akortd`: the sovereign Akort host daemon. One SQLite WAL writer per state directory commits
//! projection rows, ordered events, receipts and outbox intents atomically; thin tonic handlers serve
//! all eight `akort.v1` services over an already-bound listener.

pub mod clock;
pub mod daemon;
pub mod error;
pub mod fixture;
pub mod harness;
mod host;
pub mod mission;
pub mod paging;
pub mod plan_engine;
pub mod process;
pub mod remote;
pub mod scheduler;
pub mod server;
pub mod staging;
pub mod state;
pub mod storage;
pub mod stream;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub use akort_proto::v1;
pub use daemon::{Actor, AkortDaemon, Command, DaemonConfig};
pub use error::DaemonError;
pub use state::DaemonState;

/// Owned, sendable future returned by adapter seams.
pub type Io<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Registers the generated servers for all eight `akort.v1` services on one router.
pub fn router(daemon: Arc<AkortDaemon>) -> tonic::transport::server::Router {
    use v1::environment_service_server::EnvironmentServiceServer;
    use v1::event_stream_service_server::EventStreamServiceServer;
    use v1::mission_service_server::MissionServiceServer;
    use v1::plan_service_server::PlanServiceServer;
    use v1::pr_service_server::PrServiceServer;
    use v1::routing_service_server::RoutingServiceServer;
    use v1::search_service_server::SearchServiceServer;
    use v1::tree_service_server::TreeServiceServer;

    let service = Arc::new(server::AkortService::new(daemon));
    tonic::transport::Server::builder()
        .add_service(MissionServiceServer::from_arc(service.clone()))
        .add_service(TreeServiceServer::from_arc(service.clone()))
        .add_service(PlanServiceServer::from_arc(service.clone()))
        .add_service(PrServiceServer::from_arc(service.clone()))
        .add_service(RoutingServiceServer::from_arc(service.clone()))
        .add_service(EnvironmentServiceServer::from_arc(service.clone()))
        .add_service(SearchServiceServer::from_arc(service.clone()))
        .add_service(EventStreamServiceServer::from_arc(service))
}

/// Serves every service on an already-bound listener until the process ends.
pub async fn serve(
    listener: tokio::net::TcpListener,
    daemon: Arc<AkortDaemon>,
) -> Result<(), DaemonError> {
    serve_with_shutdown(listener, daemon, std::future::pending()).await
}

/// Serves until `shutdown` resolves, then drains in-flight calls; refuses unapproved non-loopback plaintext.
pub async fn serve_with_shutdown(
    listener: tokio::net::TcpListener,
    daemon: Arc<AkortDaemon>,
    shutdown: impl Future<Output = ()> + Send,
) -> Result<(), DaemonError> {
    daemon.check_plaintext_listener(listener.local_addr()?)?;
    let incoming = tokio_stream::wrappers::TcpListenerStream::new(listener);
    router(daemon)
        .serve_with_incoming_shutdown(incoming, shutdown)
        .await?;
    Ok(())
}
