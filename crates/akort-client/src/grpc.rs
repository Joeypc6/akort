use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Channel, Endpoint};

use crate::client::{AkortClient, Inbound, Rpc, for_each_unary_rpc};
use crate::{ClientError, v1};

/// The only tonic-aware type: forwards generated payloads unchanged, with no retries on mutation stubs.
#[derive(Clone, Debug)]
pub struct GrpcTransport {
    channel: Channel,
    endpoint: String,
}

impl GrpcTransport {
    /// Lazily connecting transport: a down daemon surfaces per call as a transport error, never a fallback.
    pub fn lazy(endpoint: &str) -> Result<Self, ClientError> {
        let uri = http_uri(endpoint)?;
        let channel = Endpoint::from_shared(uri.clone())
            .map_err(|error| ClientError::InvalidArgument(format!("{endpoint}: {error}")))?
            .connect_lazy();
        Ok(Self {
            channel,
            endpoint: uri,
        })
    }

    /// Builds a transport and fails unless the endpoint accepts an HTTP/2 connection now.
    pub async fn connect(endpoint: &str) -> Result<Self, ClientError> {
        let uri = http_uri(endpoint)?;
        let channel = Endpoint::from_shared(uri.clone())
            .map_err(|error| ClientError::InvalidArgument(format!("{endpoint}: {error}")))?
            .connect()
            .await
            .map_err(|error| ClientError::Transport(format!("{uri}: {error}")))?;
        Ok(Self {
            channel,
            endpoint: uri,
        })
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

/// Maps the desktop `grpc://host:port` form to tonic's `http://host:port`.
pub fn http_uri(endpoint: &str) -> Result<String, ClientError> {
    let trimmed = endpoint.trim();
    if let Some(rest) = trimmed.strip_prefix("grpc://") {
        return Ok(format!("http://{rest}"));
    }
    if let Some(rest) = trimmed.strip_prefix("grpcs://") {
        return Ok(format!("https://{rest}"));
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Ok(trimmed.to_owned());
    }
    Err(ClientError::InvalidArgument(format!(
        "unsupported endpoint scheme: {endpoint}"
    )))
}

macro_rules! impl_grpc_client {
    ($( $module:ident :: $client:ident { $( $method:ident ( $req:ident ) -> $resp:ident ; )* } )*) => {
        impl AkortClient for GrpcTransport {
            $($(
                fn $method(&self, request: v1::$req) -> Rpc<v1::$resp> {
                    let mut stub = v1::$module::$client::new(self.channel.clone());
                    Box::pin(async move {
                        stub.$method(request)
                            .await
                            .map(tonic::Response::into_inner)
                            .map_err(ClientError::from)
                    })
                }
            )*)*

            fn sync_events(&self, outbound: ReceiverStream<v1::ClientFrame>) -> Rpc<Inbound> {
                let mut stub =
                    v1::event_stream_service_client::EventStreamServiceClient::new(self.channel.clone());
                Box::pin(async move {
                    let inbound = stub
                        .sync_events(outbound)
                        .await
                        .map_err(ClientError::from)?
                        .into_inner()
                        .map(|frame| frame.map_err(ClientError::from));
                    Ok(Box::pin(inbound) as Inbound)
                })
            }
        }
    };
}
for_each_unary_rpc!(impl_grpc_client);
