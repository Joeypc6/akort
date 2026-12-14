//! Akort client SDK: one transport-neutral `AkortClient`, the shared `AkortStore` reducer, `GrpcTransport` and the Shadow peer.

pub use akort_proto::v1;

mod client;
mod command;
mod error;
mod grpc;
mod outbox;
mod search;
pub mod shadow;
pub mod staging;
mod store;
mod sync;
mod transport;

pub use client::{AkortClient, Inbound, Rpc};
pub use command::Command;
pub use error::ClientError;
pub use grpc::{GrpcAuth, GrpcTransport, http_uri};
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
    Collection, InterestPhase, InterestSpec, InterestStatus, InterestTable, SyncAction,
};
pub use transport::{BackendMode, ConnectedClient, connect, connect_with_auth};
