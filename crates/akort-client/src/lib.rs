//! Akort client SDK: one transport-neutral `AkortClient`, the shared `AkortStore` reducer, `GrpcTransport` and the Shadow peer.

pub use akort_proto::v1;

mod client;
mod command;
mod error;
mod grpc;
pub mod mesh;
mod outbox;
mod pairing;
mod search;
pub mod shadow;
pub mod staging;
mod store;
mod sync;
mod transport;

#[cfg(feature = "test-support")]
pub use client::ShutdownProbe;
pub use client::{AkortClient, Inbound, PairingInput, RemoteRoute, RouteHop, RouteKind, Rpc};
pub use command::Command;
pub use error::{ClientError, PairingFailure};
pub use grpc::{GrpcAuth, GrpcTransport, http_uri};
pub use mesh::{PendingContext, PendingPair};
pub use outbox::{
    AppliedCursor, DeviceScope, DeviceStorage, LocalBatch, LocalState, MemoryDeviceStorage,
    PendingIntent,
};
pub use search::parse_query;
pub use shadow::{ScenarioInput, ShadowBackend, ShadowControls};
pub use store::{
    AgentRouteState, AkortStore, ConnectionState, DelegationEfficiency, INLINE_COMPACT_SELECTION,
    NeedsYouSource, PendingCommand, PendingPhase, PendingPreview, QueueEdit, QueueEntry,
    RecoveryBanner, StoreSnapshot,
};
pub use sync::{
    Collection, DeviceSigner, InterestPhase, InterestSpec, InterestStatus, InterestTable,
    SyncAction, subscribe_request_digest, subscribe_scope_digest,
};
pub use transport::{BackendMode, ConnectedClient, RelayTls, connect, connect_with_auth};
