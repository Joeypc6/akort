use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::RwLock;
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use tonic::metadata::MetadataValue;
use tonic::transport::{Channel, Endpoint};
use zeroize::Zeroizing;

use crate::client::{AkortClient, Inbound, PairingInput, RemoteRoute, Rpc, for_each_unary_rpc};
use crate::mesh::{
    MeshLink, Mode2Pairing, connect_pairing, relay_tls, require_loopback, status_error,
};
use crate::pairing::{
    FinishSender, Joiner, PairingPath, PendingPair, pair_mode2, pair_mode2_start, pairing_status,
    qr_rendezvous, verify_host_pins,
};
use crate::sync::DeviceSigner;
use crate::v1::client_frame::Frame as ClientFrameKind;
use crate::{ClientError, v1};

const PROVED_OUTBOUND_CAPACITY: usize = 1024;

pub const ACTOR_HEADER: &str = "x-akort-actor";
pub const DEVICE_HEADER: &str = "x-akort-device";
pub const CREDENTIAL_HEADER: &str = "x-akort-credential";
pub const DEFAULT_OWNER_ACTOR: &str = "owner";
pub const DEFAULT_DESKTOP_DEVICE_ID: &str = "desktop-local";
pub const SESSION_TOKEN_FILE: &str = "session.token";
pub const UNIX_SOCKET_FILE: &str = "akortd.sock";

struct CredentialState {
    value: Zeroizing<String>,
    generation: u64,
}

/// Per-request gRPC authentication metadata attached to every unary and streaming RPC.
#[derive(Clone)]
pub struct GrpcAuth {
    pub actor: String,
    pub device_id: String,
    credential: Arc<RwLock<CredentialState>>,
    token_path: Option<PathBuf>,
}

impl fmt::Debug for GrpcAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrpcAuth")
            .field("actor", &self.actor)
            .field("device_id", &self.device_id)
            .field("credential", &"[REDACTED]")
            .field("token_path", &self.token_path)
            .finish()
    }
}

impl PartialEq for GrpcAuth {
    fn eq(&self, other: &Self) -> bool {
        if self.actor != other.actor
            || self.device_id != other.device_id
            || self.token_path != other.token_path
        {
            return false;
        }
        if Arc::ptr_eq(&self.credential, &other.credential) {
            return true;
        }
        let lhs = self.credential.read().value.clone();
        let rhs = other.credential.read().value.clone();
        lhs.as_str() == rhs.as_str()
    }
}

impl Eq for GrpcAuth {}

fn read_token_file(path: &Path) -> Result<Zeroizing<String>, ClientError> {
    let raw = Zeroizing::new(std::fs::read_to_string(path).map_err(|error| {
        ClientError::Unauthorized(format!(
            "cannot read token file {}: {error}",
            path.display()
        ))
    })?);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ClientError::Unauthorized(format!(
            "token file {} is empty",
            path.display()
        )));
    }
    Ok(Zeroizing::new(trimmed.to_owned()))
}

impl GrpcAuth {
    pub fn new(
        actor: impl Into<String>,
        device_id: impl Into<String>,
        credential: impl Into<String>,
    ) -> Self {
        Self {
            actor: actor.into(),
            device_id: device_id.into(),
            credential: Arc::new(RwLock::new(CredentialState {
                value: Zeroizing::new(credential.into()),
                generation: 0,
            })),
            token_path: None,
        }
    }

    pub fn owner(device_id: impl Into<String>, credential: impl Into<String>) -> Self {
        Self::new(DEFAULT_OWNER_ACTOR, device_id, credential)
    }

    pub fn from_token_file(
        path: &Path,
        actor: impl Into<String>,
        device_id: impl Into<String>,
    ) -> Result<Self, ClientError> {
        let credential = read_token_file(path)?;
        Ok(Self {
            actor: actor.into(),
            device_id: device_id.into(),
            credential: Arc::new(RwLock::new(CredentialState {
                value: credential,
                generation: 0,
            })),
            token_path: Some(path.to_path_buf()),
        })
    }

    pub fn from_state_dir(state_dir: &Path) -> Result<Self, ClientError> {
        Self::from_token_file(
            &state_dir.join(SESSION_TOKEN_FILE),
            DEFAULT_OWNER_ACTOR,
            DEFAULT_DESKTOP_DEVICE_ID,
        )
    }

    pub fn for_unix_socket(socket_path: &Path) -> Result<Self, ClientError> {
        let token_path = sibling_token_path(socket_path).ok_or_else(|| {
            ClientError::Unauthorized(format!(
                "cannot resolve sibling {SESSION_TOKEN_FILE} for {}",
                socket_path.display()
            ))
        })?;
        Self::from_token_file(&token_path, DEFAULT_OWNER_ACTOR, DEFAULT_DESKTOP_DEVICE_ID)
    }

    pub fn credential(&self) -> Zeroizing<String> {
        self.credential.read().value.clone()
    }

    pub fn token_path(&self) -> Option<&Path> {
        self.token_path.as_deref()
    }

    fn snapshot(&self) -> (Zeroizing<String>, u64) {
        let guard = self.credential.read();
        (guard.value.clone(), guard.generation)
    }

    fn generation(&self) -> u64 {
        self.credential.read().generation
    }

    pub fn reload_from_disk(&self) -> Result<bool, ClientError> {
        let Some(path) = self.token_path.as_deref() else {
            return Ok(false);
        };
        let fresh = read_token_file(path)?;
        let mut guard = self.credential.write();
        if guard.value.as_str() == fresh.as_str() {
            return Ok(false);
        }
        guard.value = fresh;
        guard.generation = guard.generation.saturating_add(1);
        Ok(true)
    }
}

pub fn sibling_token_path(socket_path: &Path) -> Option<PathBuf> {
    socket_path.parent().map(|dir| dir.join(SESSION_TOKEN_FILE))
}

/// The only tonic-aware type: forwards generated payloads unchanged, with no retries on mutation stubs.
#[derive(Clone, Debug)]
pub struct GrpcTransport {
    channel: Channel,
    endpoint: String,
    auth: Option<GrpcAuth>,
    mesh: Option<MeshLink>,
    device: Option<DeviceSigner>,
    routes: Arc<RwLock<Vec<RemoteRoute>>>,
    pairing_only: bool,
}

impl GrpcTransport {
    fn new(
        channel: Channel,
        endpoint: String,
        auth: Option<GrpcAuth>,
        mesh: Option<MeshLink>,
    ) -> Self {
        Self {
            channel,
            endpoint,
            auth,
            mesh,
            device: None,
            routes: Arc::default(),
            pairing_only: false,
        }
    }

    /// Lazily connecting transport: a down daemon surfaces per call as a transport error, never a fallback.
    pub fn lazy(endpoint: &str) -> Result<Self, ClientError> {
        Self::lazy_with_auth(endpoint, None)
    }

    pub fn lazy_with_auth(endpoint: &str, auth: Option<GrpcAuth>) -> Result<Self, ClientError> {
        if let Some(path) = unix_socket_path(endpoint)? {
            let channel = connect_unix_lazy(path)?;
            return Ok(Self::new(channel, endpoint.trim().to_owned(), auth, None));
        }
        let uri = plaintext_uri(endpoint)?;
        let channel = Endpoint::from_shared(uri.clone())
            .map_err(|error| ClientError::InvalidArgument(format!("{endpoint}: {error}")))?
            .connect_lazy();
        Ok(Self::new(channel, uri, auth, None))
    }

    /// Builds a transport and fails unless the endpoint accepts an HTTP/2 connection now.
    pub async fn connect(endpoint: &str) -> Result<Self, ClientError> {
        Self::connect_with_auth(endpoint, None).await
    }

    pub async fn connect_with_auth(
        endpoint: &str,
        auth: Option<GrpcAuth>,
    ) -> Result<Self, ClientError> {
        if let Some(path) = unix_socket_path(endpoint)? {
            let channel = connect_unix(path).await?;
            return Ok(Self::new(channel, endpoint.trim().to_owned(), auth, None));
        }
        let uri = plaintext_uri(endpoint)?;
        let channel = Endpoint::from_shared(uri.clone())
            .map_err(|error| ClientError::InvalidArgument(format!("{endpoint}: {error}")))?
            .connect()
            .await
            .map_err(|error| ClientError::Transport(format!("{uri}: {error}")))?;
        Ok(Self::new(channel, uri, auth, None))
    }

    pub(crate) fn from_channel(
        channel: Channel,
        endpoint: String,
        auth: Option<GrpcAuth>,
        mesh: MeshLink,
    ) -> Self {
        Self::new(channel, endpoint, auth, Some(mesh))
    }

    /// The dedicated S2 channel: a QR pins its SPKI, a typed code observes the leaf and binds it into the
    /// PAKE. It carries no auth metadata, serves `PairStart`/`PairFinish` only, and never leaves this module.
    async fn pairing_channel(
        authority: &str,
        input: &PairingInput,
        device: DeviceSigner,
    ) -> Result<Self, ClientError> {
        let authority = authority.trim();
        let expected_spki = match input {
            PairingInput::Qr(qr) => {
                let spki = <[u8; 32]>::try_from(qr.tls_spki_sha256.as_slice()).map_err(|_| {
                    ClientError::InvalidArgument("pairing QR carries no 32-byte TLS pin".into())
                })?;
                if qr_rendezvous(qr)?.is_some() && spki == [0; 32] {
                    return Err(ClientError::InvalidArgument(
                        "this QR has no direct listener; pair with GrpcTransport::pair_via_coordination"
                            .into(),
                    ));
                }
                Some(spki)
            }
            PairingInput::TypedCode { address, .. } => {
                if address.trim() != authority {
                    return Err(ClientError::InvalidArgument(
                        "typed pairing address differs from the dialed authority".into(),
                    ));
                }
                None
            }
        };
        let (channel, link) = connect_pairing(authority, expected_spki).await?;
        let mut transport = Self::new(channel, format!("grpcs://{authority}"), None, Some(link));
        transport.device = Some(device);
        transport.pairing_only = true;
        Ok(transport)
    }

    /// S2 Mode 2 pairing through the coordination relay named by a Mode 2 QR, or by a typed code whose
    /// `address` is the `https://` coordination URL. A one-shot convenience that enrols without a confirm
    /// step; UIs use [`Self::pair_via_coordination_start`]. Connect afterwards with [`Mode2Pairing::backend`].
    pub async fn pair_via_coordination(
        input: &PairingInput,
        device: &DeviceSigner,
    ) -> Result<Mode2Pairing, ClientError> {
        pair_mode2(input, device, None, now_ms).await
    }

    /// Mode 2 up to a verified `cB`; the user confirms [`PendingPair::context`] before `finish` enrols.
    pub async fn pair_via_coordination_start(
        input: &PairingInput,
        device: &DeviceSigner,
    ) -> Result<PendingPair, ClientError> {
        pair_mode2_start(input, device, None, now_ms).await
    }

    /// [`Self::pair_via_coordination`] against a self-hosted relay whose certificate chains to a private CA
    /// trusted by `tls`; both the rendezvous fetch and the tunnel use it, with ALPN set to HTTP/1.1.
    pub async fn pair_via_coordination_with_tls(
        input: &PairingInput,
        device: &DeviceSigner,
        tls: Arc<rustls::ClientConfig>,
    ) -> Result<Mode2Pairing, ClientError> {
        pair_mode2(input, device, Some(relay_tls(&tls)), now_ms).await
    }

    /// [`Self::pair_via_coordination_start`] with a private-CA `tls`, as in [`Self::pair_via_coordination_with_tls`].
    pub async fn pair_via_coordination_start_with_tls(
        input: &PairingInput,
        device: &DeviceSigner,
        tls: Arc<rustls::ClientConfig>,
    ) -> Result<PendingPair, ClientError> {
        pair_mode2_start(input, device, Some(relay_tls(&tls)), now_ms).await
    }

    /// Direct S2 to `authority` (`host:port`) up to a verified `cB`, over a dedicated pairing channel.
    /// UIs show [`PendingPair::context`] and call [`PendingPair::finish`] only on confirm; dropping the
    /// pending pair sends nothing, so a rejected offer never enrols the device.
    pub async fn pair_start_at(
        authority: &str,
        input: PairingInput,
        device: DeviceSigner,
    ) -> Result<PendingPair, ClientError> {
        Self::pairing_channel(authority, &input, device)
            .await?
            .pair_start(input)
            .await
    }

    async fn pair_start(&self, input: PairingInput) -> Result<PendingPair, ClientError> {
        let (Some(link), Some(device), true) = (&self.mesh, &self.device, self.pairing_only) else {
            return Err(ClientError::InvalidArgument(
                "pairing runs only on a dedicated pairing channel".into(),
            ));
        };
        let (link, device) = (link.clone(), device.clone());
        let (joiner, start_request) = Joiner::start(&input)?;
        let before = link.connection();
        let started = self
            .call(true, start_request, |channel, request| async move {
                v1::environment_service_client::EnvironmentServiceClient::new(channel)
                    .pair_start(request)
                    .await
            })
            .await?;
        let seen = link
            .connection()
            .filter(|seen| Some(*seen) == before)
            .ok_or_else(|| {
                ClientError::Unauthorized("pairing channel changed during PairStart".into())
            })?;
        let started =
            joiner.finish_start(&started, PairingPath::Direct(seen), &device, now_ms())?;
        let this = self.clone();
        let send: FinishSender = Box::new(move |request| {
            let (this, link) = (this.clone(), link.clone());
            Box::pin(async move {
                let finished = this
                    .call(true, request, |channel, request| async move {
                        v1::environment_service_client::EnvironmentServiceClient::new(channel)
                            .pair_finish(request)
                            .await
                    })
                    .await?;
                if link.connection() != Some(seen) {
                    return Err(ClientError::Unauthorized(
                        "pairing channel changed during PairFinish".into(),
                    ));
                }
                Ok(finished)
            })
        });
        Ok(PendingPair::new(started, device, send, now_ms))
    }

    /// Fetches the host's signed pins over this connection and installs a newer rotation record (S1).
    /// Bounded like recovery, so a pinned host that completes TLS but never answers cannot stall a connect.
    pub(crate) async fn refresh_host_pins(&self) -> Result<Option<v1::HostPins>, ClientError> {
        tokio::time::timeout(
            crate::mesh::RECOVERY_TIMEOUT,
            self.get_host_pins_rpc(v1::GetHostPinsRequest::default()),
        )
        .await
        .map_err(|_| ClientError::Transport("host did not answer GetHostPins in time".into()))?
        .map(|response| response.pins)
    }

    /// Channel binding and SPKI rollover state of a `GrpcTls`/`Coord` connection.
    pub fn mesh(&self) -> Option<&MeshLink> {
        self.mesh.as_ref()
    }

    /// The device identity this transport signs read proofs and pairing joins with.
    pub fn with_device(mut self, device: DeviceSigner) -> Self {
        self.device = Some(device);
        self
    }

    /// The operator's route order for `env_id`, exactly as `set_remote_route` stored it.
    pub fn remote_route(&self, env_id: &str) -> Option<RemoteRoute> {
        self.routes
            .read()
            .iter()
            .find(|r| r.env_id == env_id)
            .cloned()
    }

    pub fn with_auth(mut self, auth: GrpcAuth) -> Self {
        self.auth = Some(auth);
        self
    }

    pub fn with_auth_parts(
        mut self,
        actor: impl Into<String>,
        device_id: impl Into<String>,
        credential: impl Into<String>,
    ) -> Self {
        self.auth = Some(GrpcAuth::new(actor, device_id, credential));
        self
    }

    pub fn with_token_file(
        mut self,
        path: &Path,
        actor: impl Into<String>,
        device_id: impl Into<String>,
    ) -> Result<Self, ClientError> {
        self.auth = Some(GrpcAuth::from_token_file(path, actor, device_id)?);
        Ok(self)
    }

    pub fn auth(&self) -> Option<&GrpcAuth> {
        self.auth.as_ref()
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

pub fn unix_socket_path(endpoint: &str) -> Result<Option<PathBuf>, ClientError> {
    let trimmed = endpoint.trim();
    let Some(raw) = trimmed.strip_prefix("unix://") else {
        return Ok(None);
    };
    if raw.is_empty() || raw.starts_with('@') || raw.contains('\0') {
        return Err(ClientError::InvalidArgument(format!(
            "invalid unix socket endpoint: {endpoint}"
        )));
    }
    Ok(Some(PathBuf::from(raw)))
}

#[cfg(unix)]
fn connect_unix_lazy(socket_path: PathBuf) -> Result<Channel, ClientError> {
    let endpoint = Endpoint::try_from("http://[::]:50051")
        .map_err(|error| ClientError::InvalidArgument(format!("unix endpoint: {error}")))?;
    Ok(endpoint.connect_with_connector_lazy(tower::service_fn(
        move |_uri: tonic::transport::Uri| {
            let path = socket_path.clone();
            async move {
                let stream = tokio::net::UnixStream::connect(path).await?;
                Ok::<_, std::io::Error>(hyper_util::rt::TokioIo::new(stream))
            }
        },
    )))
}

#[cfg(not(unix))]
fn connect_unix_lazy(_socket_path: PathBuf) -> Result<Channel, ClientError> {
    Err(ClientError::InvalidArgument(
        "unix domain sockets are only supported on unix targets".into(),
    ))
}

#[cfg(unix)]
async fn connect_unix(socket_path: PathBuf) -> Result<Channel, ClientError> {
    let display = socket_path.display().to_string();
    let endpoint = Endpoint::try_from("http://[::]:50051")
        .map_err(|error| ClientError::InvalidArgument(format!("unix endpoint: {error}")))?;
    endpoint
        .connect_with_connector(tower::service_fn(move |_uri: tonic::transport::Uri| {
            let path = socket_path.clone();
            async move {
                let stream = tokio::net::UnixStream::connect(path).await?;
                Ok::<_, std::io::Error>(hyper_util::rt::TokioIo::new(stream))
            }
        }))
        .await
        .map_err(|error| ClientError::Transport(format!("unix://{display}: {error}")))
}

#[cfg(not(unix))]
async fn connect_unix(_socket_path: PathBuf) -> Result<Channel, ClientError> {
    Err(ClientError::InvalidArgument(
        "unix domain sockets are only supported on unix targets".into(),
    ))
}

fn attach_auth<T>(
    auth: Option<&GrpcAuth>,
    payload: T,
) -> Result<(tonic::Request<T>, u64), ClientError> {
    let mut request = tonic::Request::new(payload);
    let mut generation = 0u64;
    if let Some(auth) = auth {
        let (credential, cred_gen) = auth.snapshot();
        generation = cred_gen;
        for (name, value) in [
            (ACTOR_HEADER, auth.actor.as_str()),
            (DEVICE_HEADER, auth.device_id.as_str()),
        ] {
            if value.is_empty() {
                continue;
            }
            let parsed = MetadataValue::try_from(value)
                .map_err(|error| ClientError::InvalidArgument(format!("{name}: {error}")))?;
            request.metadata_mut().insert(name, parsed);
        }
        if !credential.is_empty() {
            let mut parsed = MetadataValue::try_from(credential.as_str()).map_err(|error| {
                ClientError::InvalidArgument(format!("{CREDENTIAL_HEADER}: {error}"))
            })?;
            parsed.set_sensitive(true);
            request.metadata_mut().insert(CREDENTIAL_HEADER, parsed);
        }
    }
    Ok((request, generation))
}

fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0)
}

/// Where direct pairing dials, or `None` for Mode 2: a typed code names its host (or an `https://`
/// relay); a QR with a direct listener pairs with the host this transport already dials.
fn direct_authority(input: &PairingInput, own: Option<&str>) -> Option<String> {
    match input {
        PairingInput::TypedCode { address, .. } => {
            let address = address.trim();
            (!address.starts_with("https://")).then(|| address.to_owned())
        }
        PairingInput::Qr(qr) => own
            .filter(|_| qr.tls_spki_sha256.iter().any(|b| *b != 0))
            .map(str::to_owned),
    }
}

fn pairing_only_refusal() -> ClientError {
    ClientError::InvalidArgument("a pairing channel serves only PairStart and PairFinish".into())
}

pub(crate) type ChallengeIssuer =
    Arc<dyn Fn(v1::IssueReadChallengeRequest) -> Rpc<v1::IssueReadChallengeResponse> + Send + Sync>;

/// Proves every (re)subscribe on its way out, each on its own fresh proof bound to this stream's connection:
/// a peer subscribe gets a fresh destination challenge plus both proofs; a subscribe to the home host gets
/// its one `read_proof` over the link binding (none on a local transport, which has no link). A proof is
/// only signed while the link still holds `stream_generation`, the connection this stream rides on; a
/// reconnect in between (also across the challenge round trip) ends the stream instead of proving it on the
/// wrong channel. A proving failure ends the outbound half and surfaces on the returned error stream.
pub(crate) fn prove_outbound(
    signer: DeviceSigner,
    link: Option<MeshLink>,
    stream_generation: Option<u64>,
    issue: ChallengeIssuer,
    mut outbound: ReceiverStream<v1::ClientFrame>,
) -> (
    ReceiverStream<v1::ClientFrame>,
    ReceiverStream<Result<v1::ServerFrame, ClientError>>,
) {
    let (proved_tx, proved_rx) = mpsc::channel(PROVED_OUTBOUND_CAPACITY);
    let (error_tx, error_rx) = mpsc::channel(1);
    tokio::spawn(async move {
        while let Some(mut frame) = outbound.next().await {
            if let Some(ClientFrameKind::Subscribe(request)) = frame.frame.as_mut() {
                let proved =
                    prove_subscribe_on(&signer, link.as_ref(), stream_generation, &issue, request)
                        .await;
                if let Err(error) = proved {
                    let _ = error_tx.send(Err(error)).await;
                    return;
                }
            }
            if proved_tx.send(frame).await.is_err() {
                return;
            }
        }
    });
    (
        ReceiverStream::new(proved_rx),
        ReceiverStream::new(error_rx),
    )
}

fn stale_connection() -> ClientError {
    ClientError::Transport(
        "the connection changed under this stream; resubscribe on a new one".into(),
    )
}

async fn prove_subscribe_on(
    signer: &DeviceSigner,
    link: Option<&MeshLink>,
    stream_generation: Option<u64>,
    issue: &ChallengeIssuer,
    request: &mut v1::SubscribeRequest,
) -> Result<(), ClientError> {
    let destination = signer.remote_destination(request).map(str::to_owned);
    let Some(link) = link else {
        return match destination {
            Some(_) => Err(ClientError::Transport("no channel binding yet".into())),
            None => Ok(()),
        };
    };
    let (generation, connection) = link
        .current()
        .ok_or_else(|| ClientError::Transport("no channel binding yet".into()))?;
    if stream_generation.is_some_and(|expected| expected != generation) {
        return Err(stale_connection());
    }
    let Some(destination) = destination else {
        return signer.prove_home_subscribe(request, connection.binding, now_ms());
    };
    let challenge = issue(v1::IssueReadChallengeRequest {
        device_id: signer.device_id().to_owned(),
        destination_env_id: destination,
    })
    .await?
    .challenge
    .ok_or_else(|| ClientError::IncompatibleProtocol("empty read challenge".into()))?;
    if link.current().map(|(current, _)| current) != Some(generation) {
        return Err(stale_connection());
    }
    signer.prove_subscribe(request, &challenge, connection.binding, now_ms())
}

impl GrpcTransport {
    /// One authenticated unary call on a generated stub; pairing channels may only make pairing calls.
    fn call<Req, Resp, Fut>(
        &self,
        pairing_call: bool,
        request: Req,
        call: impl FnOnce(Channel, tonic::Request<Req>) -> Fut + Send + 'static,
    ) -> Rpc<Resp>
    where
        Req: Send + 'static,
        Resp: Send + 'static,
        Fut: Future<Output = Result<tonic::Response<Resp>, tonic::Status>> + Send + 'static,
    {
        let map_status = if pairing_call {
            pairing_status
        } else {
            status_error
        };
        let refused = self.pairing_only && !pairing_call;
        let (channel, auth) = (self.channel.clone(), self.auth.clone());
        Box::pin(async move {
            if refused {
                return Err(pairing_only_refusal());
            }
            let (request, _) = attach_auth(auth.as_ref(), request)?;
            call(channel, request)
                .await
                .map(tonic::Response::into_inner)
                .map_err(map_status)
        })
    }

    fn create_pairing_offer_rpc(
        &self,
        request: v1::CreatePairingOfferRequest,
    ) -> Rpc<v1::CreatePairingOfferResponse> {
        self.call(false, request, |channel, request| async move {
            v1::environment_service_client::EnvironmentServiceClient::new(channel)
                .create_pairing_offer(request)
                .await
        })
    }

    fn issue_read_challenge_rpc(
        &self,
        request: v1::IssueReadChallengeRequest,
    ) -> Rpc<v1::IssueReadChallengeResponse> {
        self.call(false, request, |channel, request| async move {
            v1::environment_service_client::EnvironmentServiceClient::new(channel)
                .issue_read_challenge(request)
                .await
        })
    }

    fn forward_signed_command_rpc(
        &self,
        envelope: v1::ForwardedCommandEnvelope,
    ) -> Rpc<v1::Receipt> {
        self.call(false, envelope, |channel, request| async move {
            v1::peer_mesh_service_client::PeerMeshServiceClient::new(channel)
                .forward_signed_command(request)
                .await
        })
    }

    /// Fetches the host's signed pins, verifies them against the pinned origin, and installs a newer
    /// SPKI rotation record into the link's policy. Unpinned channels refuse: nothing would verify them.
    fn get_host_pins_rpc(&self, request: v1::GetHostPinsRequest) -> Rpc<v1::GetHostPinsResponse> {
        if self.pairing_only {
            return Box::pin(async { Err(pairing_only_refusal()) });
        }
        let pinned = self
            .mesh
            .as_ref()
            .and_then(|link| Some((link.origin()?.clone(), link.clone())));
        let fetch = self.call(false, request, |channel, request| async move {
            v1::environment_service_client::EnvironmentServiceClient::new(channel)
                .get_host_pins(request)
                .await
        });
        Box::pin(async move {
            let (origin, link) = pinned.ok_or_else(|| {
                ClientError::InvalidArgument("host pins need a paired TLS connection".into())
            })?;
            let response = fetch.await?;
            let pins = response
                .pins
                .as_ref()
                .ok_or_else(|| ClientError::IncompatibleProtocol("empty host pins".into()))?;
            let verified = verify_host_pins(pins, &origin.ed25519_pub, &origin.env_id)?;
            link.install_rotation(&verified.rotation_record, &verified.rotation_signature)?;
            Ok(response)
        })
    }

    /// Joiner side of S2 over this dedicated pairing channel. Mode 2 (rendezvous, session `path_binding`)
    /// is not here: `Joiner::finish_start` takes any channel's binding, so it extends at this seam.
    /// The one-shot seam method enrols without showing the origin's context; interactive UIs use
    /// [`Self::pair_start_at`] or [`Self::pair_via_coordination_start`] and confirm before `finish`.
    /// Direct pairing dials this transport's own authority (or a typed code's host); Mode 2 inputs use the relay.
    fn pair_with_offer_rpc(&self, input: PairingInput) -> Rpc<v1::PairingResult> {
        let device = self.device.clone();
        let own = self.endpoint.strip_prefix("grpcs://").map(str::to_owned);
        Box::pin(async move {
            let device = device.ok_or_else(|| {
                ClientError::InvalidArgument(
                    "pairing needs the device identity (with_device)".into(),
                )
            })?;
            let mut pending = match direct_authority(&input, own.as_deref()) {
                Some(authority) => Self::pair_start_at(&authority, input, device).await?,
                None => pair_mode2_start(&input, &device, None, now_ms).await?,
            };
            pending.finish().await
        })
    }

    /// Stores the operator's hop order verbatim, replacing any earlier route for the environment.
    fn set_remote_route_rpc(&self, route: RemoteRoute) -> Rpc<()> {
        let routes = self.routes.clone();
        Box::pin(async move {
            let mut seen = Vec::new();
            for hop in &route.hops {
                if hop.endpoint.trim().is_empty() || seen.contains(&(hop.kind, &hop.endpoint)) {
                    return Err(ClientError::InvalidArgument(
                        "route hops need distinct, non-empty endpoints".into(),
                    ));
                }
                seen.push((hop.kind, &hop.endpoint));
            }
            if route.env_id.is_empty() || route.hops.is_empty() {
                return Err(ClientError::InvalidArgument(
                    "a route names an environment and at least one hop".into(),
                ));
            }
            let mut routes = routes.write();
            match routes.iter_mut().find(|r| r.env_id == route.env_id) {
                Some(slot) => *slot = route,
                None => routes.push(route),
            }
            Ok(())
        })
    }
}

/// Maps the desktop `grpc://host:port` form to tonic's `http://host:port`.
/// TLS never goes through here: tonic's `https` would accept an unpinned (or, without its TLS feature,
/// cleartext) channel, so `grpcs://`/`https://` are refused and pinned TLS is `BackendMode::GrpcTls` only.
pub fn http_uri(endpoint: &str) -> Result<String, ClientError> {
    let trimmed = endpoint.trim();
    if trimmed.starts_with("grpcs://") || trimmed.starts_with("https://") {
        return Err(ClientError::InvalidArgument(format!(
            "{endpoint}: TLS connects only through pinned grpcs:// (BackendMode::GrpcTls)"
        )));
    }
    if let Some(rest) = trimmed.strip_prefix("grpc://") {
        return Ok(format!("http://{rest}"));
    }
    if trimmed.starts_with("http://") {
        return Ok(trimmed.to_owned());
    }
    Err(ClientError::InvalidArgument(format!(
        "unsupported endpoint scheme: {endpoint}"
    )))
}

/// The one gate for every plaintext h2 constructor: no TLS schemes, loopback hosts only (S1 `InsecureListener`).
fn plaintext_uri(endpoint: &str) -> Result<String, ClientError> {
    let uri = http_uri(endpoint)?;
    require_loopback(&uri)?;
    Ok(uri)
}

macro_rules! impl_grpc_client {
    ($( $module:ident :: $client:ident { $( $method:ident ( $req:ident ) -> $resp:ident ; )* } )*) => {
        impl AkortClient for GrpcTransport {
            $($(
                fn $method(&self, request: v1::$req) -> Rpc<v1::$resp> {
                    let mut stub = v1::$module::$client::new(self.channel.clone());
                    let auth = self.auth.clone();
                    let refused = self.pairing_only;
                    Box::pin(async move {
                        if refused {
                            return Err(pairing_only_refusal());
                        }
                        // The only automatic resend: once, for a generated unary RPC the server refused as
                        // `Unauthenticated` before executing, after the token reloaded. Commands carry the same
                        // `client_request_id`, so the receipt ledger makes it idempotent; streams and the
                        // nonce-consuming RPCs (challenges, pairing, forwarding) never come through here.
                        let retry_payload = auth
                            .as_ref()
                            .filter(|a| a.token_path().is_some())
                            .map(|_| request.clone());
                        let (req, sent_gen) = attach_auth(auth.as_ref(), request)?;
                        match stub.$method(req).await {
                            Ok(response) => Ok(response.into_inner()),
                            Err(status)
                                if status.code() == tonic::Code::Unauthenticated
                                    && retry_payload.is_some() =>
                            {
                                let auth_ref = auth.as_ref().expect("retry_payload implies auth");
                                let reloaded = auth_ref.reload_from_disk().unwrap_or(false);
                                if reloaded || auth_ref.generation() != sent_gen {
                                    let payload = retry_payload.expect("checked is_some");
                                    let (retry_req, _) = attach_auth(Some(auth_ref), payload)?;
                                    stub.$method(retry_req)
                                        .await
                                        .map(tonic::Response::into_inner)
                                        .map_err(status_error)
                                } else {
                                    Err(status_error(status))
                                }
                            }
                            Err(status) => Err(status_error(status)),
                        }
                    })
                }
            )*)*

            fn sync_events(&self, outbound: ReceiverStream<v1::ClientFrame>) -> Rpc<Inbound> {
                let mut stub =
                    v1::event_stream_service_client::EventStreamServiceClient::new(self.channel.clone());
                let auth = self.auth.clone();
                let refused = self.pairing_only;
                let stream_generation = self.mesh.as_ref().and_then(MeshLink::current).map(|(g, _)| g);
                let proving = self.device.clone().map(|signer| {
                    let issuer = self.clone();
                    let issue: ChallengeIssuer =
                        Arc::new(move |request| issuer.issue_read_challenge_rpc(request));
                    (signer, self.mesh.clone(), issue)
                });
                Box::pin(async move {
                    if refused {
                        return Err(pairing_only_refusal());
                    }
                    if let Some(auth_ref) = auth.as_ref() {
                        let _ = auth_ref.reload_from_disk();
                    }
                    let (outbound, proof_errors) = match proving {
                        Some((signer, link, issue)) => {
                            let (outbound, errors) =
                                prove_outbound(signer, link, stream_generation, issue, outbound);
                            (outbound, Some(errors))
                        }
                        None => (outbound, None),
                    };
                    let (request, _) = attach_auth(auth.as_ref(), outbound)?;
                    let inbound = stub
                        .sync_events(request)
                        .await
                        .map_err(status_error)?
                        .into_inner()
                        .map(|frame| frame.map_err(status_error));
                    Ok(match proof_errors {
                        Some(errors) => Box::pin(inbound.merge(errors)) as Inbound,
                        None => Box::pin(inbound) as Inbound,
                    })
                })
            }

            fn create_pairing_offer(
                &self,
                request: v1::CreatePairingOfferRequest,
            ) -> Rpc<v1::CreatePairingOfferResponse> {
                self.create_pairing_offer_rpc(request)
            }

            fn pair_with_offer(&self, offer: PairingInput) -> Rpc<v1::PairingResult> {
                self.pair_with_offer_rpc(offer)
            }

            fn get_host_pins(&self, request: v1::GetHostPinsRequest) -> Rpc<v1::GetHostPinsResponse> {
                self.get_host_pins_rpc(request)
            }

            fn forward_signed_command(&self, envelope: v1::ForwardedCommandEnvelope) -> Rpc<v1::Receipt> {
                self.forward_signed_command_rpc(envelope)
            }

            fn issue_read_challenge(
                &self,
                request: v1::IssueReadChallengeRequest,
            ) -> Rpc<v1::IssueReadChallengeResponse> {
                self.issue_read_challenge_rpc(request)
            }

            fn set_remote_route(&self, route: RemoteRoute) -> Rpc<()> {
                self.set_remote_route_rpc(route)
            }

            fn shutdown(&self) {
                if let Some(link) = &self.mesh {
                    link.close();
                }
            }
        }
    };
}
for_each_unary_rpc!(impl_grpc_client);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_socket_path_parses_and_rejects_abstract_or_empty() {
        assert_eq!(
            unix_socket_path("unix:///tmp/akort/akortd.sock").unwrap(),
            Some(PathBuf::from("/tmp/akort/akortd.sock"))
        );
        assert_eq!(unix_socket_path("grpc://127.0.0.1:50051").unwrap(), None);
        assert!(unix_socket_path("unix://").is_err());
        assert!(unix_socket_path("unix://@abstract").is_err());
        assert!(unix_socket_path("unix:///tmp/bad\0sock").is_err());
    }

    #[test]
    fn attach_auth_sets_all_three_headers_and_marks_credential_sensitive() {
        let auth = GrpcAuth::owner("desktop-local", "secret-token");
        let (req, _) = attach_auth(Some(&auth), ()).unwrap();
        assert_eq!(
            req.metadata()
                .get(ACTOR_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("owner")
        );
        assert_eq!(
            req.metadata()
                .get(DEVICE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("desktop-local")
        );
        let cred = req.metadata().get(CREDENTIAL_HEADER).expect("credential");
        assert_eq!(cred.to_str().ok(), Some("secret-token"));
        assert!(cred.is_sensitive(), "credential metadata must be sensitive");
    }

    #[test]
    fn grpc_auth_debug_redacts_credential() {
        let secret = "super-secret-bearer-token-987654";
        let auth = GrpcAuth::owner("desktop-local", secret);
        let formatted = format!("{auth:?}");
        assert!(
            !formatted.contains(secret),
            "Debug output must never leak credential: {formatted}"
        );
        assert!(
            formatted.contains("[REDACTED]"),
            "Debug output should include [REDACTED]: {formatted}"
        );
    }

    #[test]
    fn grpc_auth_loads_trimmed_session_token_reloads_and_rejects_empty() {
        let dir = std::env::temp_dir().join(format!("akort-auth-test-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let token_path = dir.join(SESSION_TOKEN_FILE);
        std::fs::write(&token_path, "  tok-12345 \n").unwrap();

        let from_dir = GrpcAuth::from_state_dir(&dir).unwrap();
        assert_eq!(from_dir.actor, DEFAULT_OWNER_ACTOR);
        assert_eq!(from_dir.device_id, DEFAULT_DESKTOP_DEVICE_ID);
        assert_eq!(from_dir.credential().as_str(), "tok-12345");
        assert_eq!(from_dir.token_path(), Some(token_path.as_path()));

        let from_sock = GrpcAuth::for_unix_socket(&dir.join(UNIX_SOCKET_FILE)).unwrap();
        assert_eq!(from_sock, from_dir);

        assert!(!from_dir.reload_from_disk().unwrap());
        std::fs::write(&token_path, "tok-rotated-999\n").unwrap();
        assert!(from_dir.reload_from_disk().unwrap());
        assert_eq!(from_dir.credential().as_str(), "tok-rotated-999");

        std::fs::write(&token_path, "   \n").unwrap();
        assert!(matches!(
            GrpcAuth::from_state_dir(&dir),
            Err(ClientError::Unauthorized(_))
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    mod remote {
        use std::sync::atomic::{AtomicU64, Ordering};

        use super::*;
        use crate::client::{RouteHop, RouteKind};
        use crate::mesh::{ChannelBinding, DeviceKeys};
        use crate::sync::test_support::verify_proof;
        use crate::sync::{Collection, InterestSpec, InterestTable};

        fn interest(id: &str, env: &str) -> InterestSpec {
            InterestSpec {
                interest_id: id.into(),
                collection: Collection::Missions,
                target: v1::Target {
                    environment_id: env.into(),
                    ..Default::default()
                },
                filter: String::new(),
                page_size: 0,
            }
        }

        fn subscribe_of(frame: &v1::ClientFrame) -> &v1::SubscribeRequest {
            match frame.frame.as_ref() {
                Some(ClientFrameKind::Subscribe(request)) => request,
                other => panic!("expected a subscribe, got {other:?}"),
            }
        }

        /// A destination that numbers its challenges so every proof can be traced to its own.
        fn counting_issuer(calls: Arc<AtomicU64>) -> ChallengeIssuer {
            Arc::new(move |request: v1::IssueReadChallengeRequest| {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Box::pin(async move {
                    Ok(v1::IssueReadChallengeResponse {
                        challenge: Some(v1::ReadChallenge {
                            nonce: vec![n as u8; 32],
                            device_id: request.device_id,
                            destination_env_id: request.destination_env_id,
                            expires_at: canon::timestamp_from_ms(now_ms() + 120_000).ok(),
                        }),
                    })
                })
            })
        }

        use akort_mesh::canon;

        #[tokio::test]
        async fn every_remote_subscribe_and_resubscribe_is_proved_against_the_current_binding() {
            let keys = Arc::new(DeviceKeys::generate().unwrap());
            let signer = DeviceSigner::new(keys.clone(), "phone", "owner", "env-gateway");
            let link = MeshLink::default();
            link.set(ChannelBinding::TlsExporter([1; 32]), None);
            let calls = Arc::new(AtomicU64::new(0));
            let (tx, rx) = mpsc::channel(16);
            let (mut out, mut errors) = prove_outbound(
                signer,
                Some(link.clone()),
                None,
                counting_issuer(calls.clone()),
                ReceiverStream::new(rx),
            );

            let mut table = InterestTable::new("env-gateway");
            let remote = table.subscribe(interest("peer", "env-peer"));
            let local = table.subscribe(interest("home", ""));
            for frame in [remote, local] {
                tx.send(frame).await.unwrap();
            }
            let first = out.next().await.unwrap();
            let first = subscribe_of(&first).clone();
            let home = out.next().await.unwrap();
            let home_proof = subscribe_of(&home).read_proof.as_ref().unwrap();
            assert!(verify_proof(home_proof, &keys));
            assert_eq!(home_proof.destination_env_id, "env-gateway");
            assert_eq!(
                home_proof.channel_binding_hash,
                ChannelBinding::TlsExporter([1; 32]).gateway_hash(),
                "a home subscribe proves over its own direct TLS exporter"
            );
            assert!(subscribe_of(&home).gateway_read_proof.is_none());
            assert_eq!(
                calls.load(Ordering::SeqCst),
                1,
                "a home subscribe needs no challenge"
            );
            let (dest, gateway) = (
                first.read_proof.as_ref().unwrap(),
                first.gateway_read_proof.as_ref().unwrap(),
            );
            assert!(verify_proof(dest, &keys) && verify_proof(gateway, &keys));
            assert_eq!(
                gateway.channel_binding_hash,
                ChannelBinding::TlsExporter([1; 32]).gateway_hash()
            );

            // A reconnect replaces the binding; the resubscribes must carry new proofs for it.
            link.set(ChannelBinding::TlsExporter([2; 32]), None);
            for frame in table.reconnect() {
                tx.send(frame).await.unwrap();
            }
            let mut resubscribed = Vec::new();
            for _ in 0..2 {
                let frame = out.next().await.unwrap();
                resubscribed.push(subscribe_of(&frame).clone());
            }
            let again = resubscribed
                .iter()
                .find(|r| r.interest_id == "peer")
                .unwrap();
            let (dest2, gateway2) = (
                again.read_proof.as_ref().unwrap(),
                again.gateway_read_proof.as_ref().unwrap(),
            );
            assert!(verify_proof(dest2, &keys) && verify_proof(gateway2, &keys));
            assert_eq!(
                gateway2.channel_binding_hash,
                ChannelBinding::TlsExporter([2; 32]).gateway_hash()
            );
            assert_ne!(gateway2.channel_binding_hash, gateway.channel_binding_hash);
            assert_ne!(dest2.read_nonce, dest.read_nonce);
            assert_eq!(
                gateway2.request_sha256,
                crate::subscribe_request_digest(again)
            );
            let home_again = resubscribed
                .iter()
                .find(|r| r.interest_id == "home")
                .unwrap();
            let home_again_proof = home_again.read_proof.as_ref().unwrap();
            assert!(verify_proof(home_again_proof, &keys));
            assert_eq!(
                home_again_proof.channel_binding_hash,
                ChannelBinding::TlsExporter([2; 32]).gateway_hash()
            );
            assert_ne!(home_again_proof.read_nonce, home_proof.read_nonce);
            assert!(home_again.gateway_read_proof.is_none());
            assert_eq!(calls.load(Ordering::SeqCst), 2);

            drop(tx);
            assert!(out.next().await.is_none());
            assert!(errors.next().await.is_none());
        }

        #[tokio::test]
        async fn failing_to_prove_surfaces_an_error_and_sends_nothing() {
            let keys = Arc::new(DeviceKeys::generate().unwrap());
            let signer = DeviceSigner::new(keys, "phone", "owner", "env-gateway");
            let unavailable: ChallengeIssuer =
                Arc::new(|_| Box::pin(async { Err(ClientError::Transport("relay down".into())) }));
            let bound = MeshLink::default();
            bound.set(ChannelBinding::TlsExporter([1; 32]), None);
            for (link, issuer) in [
                (Some(bound), unavailable),
                (None, counting_issuer(Arc::default())),
                (Some(MeshLink::default()), counting_issuer(Arc::default())),
            ] {
                let (tx, rx) = mpsc::channel(4);
                let (mut out, mut errors) =
                    prove_outbound(signer.clone(), link, None, issuer, ReceiverStream::new(rx));
                let mut table = InterestTable::new("env-gateway");
                tx.send(table.subscribe(interest("peer", "env-peer")))
                    .await
                    .unwrap();
                assert!(matches!(errors.next().await, Some(Err(_))));
                assert!(out.next().await.is_none(), "an unproved subscribe was sent");
            }
        }

        #[tokio::test]
        async fn route_order_is_stored_verbatim_and_replaced_per_environment() {
            let transport = GrpcTransport::lazy("grpc://127.0.0.1:1").unwrap();
            let hop = |kind, endpoint: &str| RouteHop {
                kind,
                endpoint: endpoint.into(),
            };
            let route = RemoteRoute {
                env_id: "env-peer".into(),
                hops: vec![
                    hop(RouteKind::Coord, "wss://relay/v1/tunnel"),
                    hop(RouteKind::DirectTls, "peer:7443"),
                    hop(RouteKind::MeshNoise, "peer:7444"),
                ],
            };
            transport.set_remote_route(route.clone()).await.unwrap();
            assert_eq!(transport.remote_route("env-peer"), Some(route));
            let narrowed = RemoteRoute {
                env_id: "env-peer".into(),
                hops: vec![hop(RouteKind::DirectTls, "peer:7443")],
            };
            transport.set_remote_route(narrowed.clone()).await.unwrap();
            assert_eq!(transport.remote_route("env-peer"), Some(narrowed.clone()));
            assert_eq!(transport.remote_route("env-other"), None);

            for bad in [
                RemoteRoute {
                    env_id: String::new(),
                    hops: narrowed.hops.clone(),
                },
                RemoteRoute {
                    env_id: "env-peer".into(),
                    hops: Vec::new(),
                },
                RemoteRoute {
                    env_id: "env-peer".into(),
                    hops: vec![hop(RouteKind::DirectTls, " ")],
                },
                RemoteRoute {
                    env_id: "env-peer".into(),
                    hops: vec![
                        hop(RouteKind::DirectTls, "peer:1"),
                        hop(RouteKind::DirectTls, "peer:1"),
                    ],
                },
            ] {
                assert!(matches!(
                    transport.set_remote_route(bad).await,
                    Err(ClientError::InvalidArgument(_))
                ));
            }
            assert_eq!(transport.remote_route("env-peer"), Some(narrowed));
        }

        #[tokio::test]
        async fn pairing_needs_its_own_channel_and_that_channel_serves_nothing_else() {
            let transport = GrpcTransport::lazy("grpc://127.0.0.1:1").unwrap();
            assert!(matches!(
                transport
                    .pair_with_offer(PairingInput::TypedCode {
                        address: "127.0.0.1:1".into(),
                        code: "00000000-0000000000".into(),
                    })
                    .await,
                Err(ClientError::InvalidArgument(_))
            ));
            let mut pairing = transport.clone();
            pairing.pairing_only = true;
            let refused = |result: Result<(), ClientError>| {
                assert!(
                    matches!(&result, Err(ClientError::InvalidArgument(m)) if m.contains("pairing channel")),
                    "{result:?}"
                );
            };
            refused(pairing.list_projects(Default::default()).await.map(drop));
            refused(pairing.get_host_pins(Default::default()).await.map(drop));
            refused(
                pairing
                    .create_pairing_offer(Default::default())
                    .await
                    .map(drop),
            );
            refused(
                pairing
                    .issue_read_challenge(Default::default())
                    .await
                    .map(drop),
            );
            let (_tx, rx) = mpsc::channel(1);
            refused(pairing.sync_events(ReceiverStream::new(rx)).await.map(drop));
        }

        #[tokio::test]
        async fn host_pins_on_an_unpinned_channel_fail_closed_without_a_request() {
            let transport = GrpcTransport::lazy("grpc://127.0.0.1:1").unwrap();
            assert!(matches!(
                transport.get_host_pins(Default::default()).await,
                Err(ClientError::InvalidArgument(_))
            ));
        }

        #[tokio::test]
        async fn a_mode_2_only_qr_is_not_dialed_over_direct_tls() {
            let device = DeviceSigner::new(
                Arc::new(DeviceKeys::generate().unwrap()),
                "phone",
                "owner",
                "env",
            );
            let qr = |spki: [u8; 32], locator: Option<&str>| {
                PairingInput::Qr(v1::PairingQr {
                    offer_id: "offer".into(),
                    origin_env_id: "env".into(),
                    origin_ed25519_pub: vec![1; 32],
                    origin_noise_x25519_pub: vec![2; 32],
                    origin_sealing_x25519_pub: vec![3; 32],
                    tls_spki_sha256: spki.to_vec(),
                    coordination_url: locator.map(|_| "wss://relay.example".into()),
                    origin_node_pub: locator.map(|_| vec![4; 32]),
                    secret: vec![5; 32],
                    locator: locator.map(str::to_owned),
                })
            };
            let input = qr([9; 32], Some("ABCDEFGH"));
            let PairingInput::Qr(hybrid) = &input else {
                unreachable!()
            };
            let hybrid = hybrid.clone();
            let partial = PairingInput::Qr(v1::PairingQr {
                locator: None,
                ..hybrid
            });
            for input in [qr([0; 32], Some("ABCDEFGH")), partial] {
                let outcome =
                    GrpcTransport::pairing_channel("127.0.0.1:1", &input, device.clone()).await;
                assert!(matches!(outcome, Err(ClientError::InvalidArgument(_))));
            }
        }

        #[test]
        fn typed_pairing_must_dial_the_address_it_was_given() {
            let input = PairingInput::TypedCode {
                address: "a.example:7443".into(),
                code: "00000000-0000000000".into(),
            };
            let keys = Arc::new(DeviceKeys::generate().unwrap());
            let device = DeviceSigner::new(keys, "phone", "owner", "env");
            let outcome = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(GrpcTransport::pairing_channel(
                    "b.example:7443",
                    &input,
                    device,
                ));
            assert!(matches!(outcome, Err(ClientError::InvalidArgument(_))));
        }

        /// P1-1: every public plaintext constructor is loopback-only and never carries TLS.
        #[tokio::test]
        async fn plaintext_constructors_refuse_tls_schemes_and_remote_hosts() {
            for endpoint in [
                "grpc://10.0.0.5:50051",
                "http://akort.example:50051",
                "grpcs://127.0.0.1:7443",
                "https://127.0.0.1:7443",
            ] {
                assert!(
                    matches!(
                        GrpcTransport::lazy(endpoint),
                        Err(ClientError::InvalidArgument(_))
                    ),
                    "lazy {endpoint}"
                );
                assert!(
                    matches!(
                        GrpcTransport::connect(endpoint).await,
                        Err(ClientError::InvalidArgument(_))
                    ),
                    "connect {endpoint}"
                );
            }
            assert!(http_uri("grpcs://127.0.0.1:1").is_err());
            assert!(GrpcTransport::lazy("grpc://127.0.0.1:50051").is_ok());
            assert!(GrpcTransport::lazy("http://[::1]:50051").is_ok());
        }

        /// P1-2: the home host's direct rule (`read_auth::verify_read_proof`): `h_cg(TlsExporter)` on direct
        /// TLS, `h_cd(Noise h)` over Mode 2, destination = this host, no gateway proof, a fresh nonce each time.
        #[test]
        fn home_subscribe_proof_follows_the_hosts_direct_binding_rule() {
            let keys = Arc::new(DeviceKeys::generate().unwrap());
            let signer = DeviceSigner::new(keys.clone(), "phone", "owner", "env-home");
            let mut table = InterestTable::new("env-home");
            let frame = table.subscribe(interest("home", ""));
            let base = subscribe_of(&frame).clone();
            for (binding, expected) in [
                (
                    ChannelBinding::TlsExporter([3; 32]),
                    akort_mesh::canon::h_cg(akort_mesh::canon::GatewayBinding::TlsExporter(
                        &[3; 32],
                    )),
                ),
                (
                    ChannelBinding::Noise([4; 32]),
                    akort_mesh::canon::h_cd(akort_mesh::canon::DestinationBinding::NoiseHandshake(
                        &[4; 32],
                    )),
                ),
            ] {
                let mut request = base.clone();
                signer
                    .prove_home_subscribe(&mut request, binding, now_ms())
                    .unwrap();
                let proof = request.read_proof.as_ref().unwrap();
                assert!(verify_proof(proof, &keys));
                assert_eq!(proof.channel_binding_hash, expected);
                assert_eq!(proof.destination_env_id, "env-home");
                assert_eq!(proof.subscription_id.as_deref(), Some("home"));
                assert_eq!(
                    proof.interest_scope_digest,
                    crate::subscribe_scope_digest(&request)
                );
                assert_eq!(
                    proof.request_sha256,
                    crate::subscribe_request_digest(&request)
                );
                assert!(request.gateway_read_proof.is_none());
            }
            let peer = table.subscribe(interest("peer", "env-peer"));
            let mut peer = subscribe_of(&peer).clone();
            assert!(
                signer
                    .prove_home_subscribe(&mut peer, ChannelBinding::TlsExporter([3; 32]), now_ms())
                    .is_err()
            );
        }

        /// P2d: neither the QR secret nor the typed code reaches a log line.
        #[test]
        fn pairing_input_debug_redacts_secrets() {
            let typed = PairingInput::TypedCode {
                address: "host:1".into(),
                code: "ABCDEFGH-JKMNPQRSTV".into(),
            };
            let qr = PairingInput::Qr(v1::PairingQr {
                offer_id: "offer-1".into(),
                secret: vec![0xAB; 32],
                ..Default::default()
            });
            let (typed, qr) = (format!("{typed:?}"), format!("{qr:?}"));
            assert!(
                !typed.contains("JKMNPQRSTV") && typed.contains("REDACTED"),
                "{typed}"
            );
            assert!(!qr.contains("171") && qr.contains("REDACTED"), "{qr}");
        }
    }
}
