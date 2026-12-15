//! Mesh RPC entry points, each gated by `policy::check` in `server.rs` before the lane handler runs.

use std::pin::Pin;
use std::sync::Arc;

use akort_proto::v1::peer_mesh_service_server::PeerMeshService;
use tokio_stream::Stream;
use tonic::{Request, Response, Status, Streaming};

use super::ConnCtx;
use super::policy::{Rpc, Verdict};
use crate::daemon::{Actor, AkortDaemon};
use crate::error::unsupported;
use crate::server::AkortService;
use crate::storage::{Decision, Tx};
use crate::v1;

fn pending(method: &str) -> Status {
    Status::unimplemented(format!("{method} not yet implemented"))
}

pub async fn create_pairing_offer(
    _daemon: &Arc<AkortDaemon>,
    _actor: &Actor,
    _ctx: &ConnCtx,
    _request: v1::CreatePairingOfferRequest,
) -> Result<v1::CreatePairingOfferResponse, Status> {
    Err(pending("CreatePairingOffer"))
}

pub async fn pair_start(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::PairStartRequest,
) -> Result<v1::PairStartResponse, Status> {
    Err(pending("PairStart"))
}

pub async fn pair_finish(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::PairFinishRequest,
) -> Result<v1::PairFinishResponse, Status> {
    Err(pending("PairFinish"))
}

pub async fn get_host_pins(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::GetHostPinsRequest,
) -> Result<v1::GetHostPinsResponse, Status> {
    Err(pending("GetHostPins"))
}

pub async fn issue_read_challenge(
    _daemon: &Arc<AkortDaemon>,
    _actor: &Actor,
    _ctx: &ConnCtx,
    _verdict: Verdict,
    _request: v1::IssueReadChallengeRequest,
) -> Result<v1::IssueReadChallengeResponse, Status> {
    Err(pending("IssueReadChallenge"))
}

/// The `DispatchBranchRequest` ledger route; B5 replaces the body with the origin state machine.
pub(crate) fn dispatch_branch(_tx: &mut Tx, _request: &v1::DispatchBranchRequest) -> Decision {
    Err(unsupported())
}

type LogStream = Pin<Box<dyn Stream<Item = Result<v1::LogChunk, Status>> + Send + 'static>>;

macro_rules! peer_mesh_stubs {
    ($($method:ident($req:ty) -> $resp:ty => $rpc:ident;)*) => {
        #[tonic::async_trait]
        impl PeerMeshService for AkortService {
            type StreamRemoteCommandLogsStream = LogStream;
            $(
                async fn $method(&self, request: Request<$req>) -> Result<Response<$resp>, Status> {
                    self.authorize(&request, Rpc::$rpc).await?;
                    Err(pending(stringify!($rpc)))
                }
            )*
        }
    };
}

peer_mesh_stubs! {
    negotiate_bundle_refs(v1::NegotiateBundleRefsRequest) -> v1::NegotiateBundleRefsResponse => NegotiateBundleRefs;
    run_remote_command(v1::RunRemoteCommandRequest) -> v1::Receipt => RunRemoteCommand;
    cancel_dispatch(v1::CancelDispatchRequest) -> v1::Receipt => CancelDispatch;
    force_fence_dispatch(v1::ForceFenceDispatchRequest) -> v1::Receipt => ForceFenceDispatch;
    push_credential_lease(v1::PushCredentialLeaseRequest) -> v1::Receipt => PushCredentialLease;
    request_access_token(v1::RequestAccessTokenRequest) -> v1::RequestAccessTokenResponse => RequestAccessToken;
    revoke_token_lease(v1::RevokeTokenLeaseRequest) -> v1::Receipt => RevokeTokenLease;
    set_credential_share(v1::SetCredentialShareRequest) -> v1::Receipt => SetCredentialShare;
    transfer_credential_owner(v1::TransferCredentialOwnerRequest) -> v1::Receipt => TransferCredentialOwner;
    activate_credential_owner(v1::ActivateCredentialOwnerRequest) -> v1::Receipt => ActivateCredentialOwner;
    list_credential_grants(v1::ListCredentialGrantsRequest) -> v1::ListCredentialGrantsResponse => ListCredentialGrants;
    forward_signed_command(v1::ForwardedCommandEnvelope) -> v1::Receipt => ForwardSignedCommand;
    forward_signed_read(v1::ForwardSignedReadRequest) -> v1::ForwardSignedReadResponse => ForwardSignedRead;
    stream_git_bundle(Streaming<v1::BundleChunk>) -> v1::BundleReceipt => StreamGitBundle;
    return_lane_bundle(Streaming<v1::BundleChunk>) -> v1::BundleReceipt => ReturnLaneBundle;
    stream_remote_command_logs(v1::RemoteCommandLogRequest) -> LogStream => StreamRemoteCommandLogs;
    start_remote_lane(v1::StartRemoteLaneRequest) -> v1::Receipt => StartRemoteLane;
    renew_dispatch_lease(v1::RenewDispatchLeaseRequest) -> v1::Receipt => RenewDispatchLease;
}
