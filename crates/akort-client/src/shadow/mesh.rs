//! F2b · shadow parity for the mesh client methods; the trait defaults answer `Unsupported` until then.

#[cfg(test)]
mod tests {
    use crate::client::{AkortClient, PairingInput, RemoteRoute};
    use crate::shadow::ShadowBackend;
    use crate::{ClientError, v1};

    fn backend() -> ShadowBackend {
        ShadowBackend::atlas().0
    }

    #[tokio::test]
    async fn mesh_methods_default_to_unsupported() {
        let client = backend();
        let unsupported = |result: Result<(), ClientError>| {
            assert!(matches!(result, Err(ClientError::IncompatibleProtocol(_))));
        };
        unsupported(
            client
                .create_pairing_offer(Default::default())
                .await
                .map(drop),
        );
        unsupported(
            client
                .pair_with_offer(PairingInput::Qr(Default::default()))
                .await
                .map(drop),
        );
        unsupported(client.get_host_pins(Default::default()).await.map(drop));
        unsupported(
            client
                .forward_signed_command(v1::ForwardedCommandEnvelope::default())
                .await
                .map(drop),
        );
        unsupported(
            client
                .issue_read_challenge(Default::default())
                .await
                .map(drop),
        );
        unsupported(
            client
                .set_remote_route(RemoteRoute {
                    env_id: String::new(),
                    hops: Vec::new(),
                })
                .await,
        );
    }
}
