#![cfg(windows)]

use std::process::Stdio;
use std::time::Duration;

use akort_daemon::v1;
use akort_daemon::v1::environment_service_client::EnvironmentServiceClient;
use tonic::metadata::MetadataValue;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

struct StateDir(std::path::PathBuf);

impl Drop for StateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn daemon_loopback_requires_session_token_and_serves_desktop_owner_reads() {
    let state_dir = StateDir(
        std::env::temp_dir().join(format!("akortd-windows-loopback-{}", uuid::Uuid::now_v7())),
    );
    std::fs::create_dir_all(&state_dir.0).expect("create isolated daemon state");
    let mut child = Command::new(env!("CARGO_BIN_EXE_akortd"))
        .arg("--state-dir")
        .arg(&state_dir.0)
        .args(["--listen", "127.0.0.1:0", "--seed-atlas"])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .expect("start akortd");
    let mut stdout = BufReader::new(child.stdout.take().expect("daemon stdout")).lines();
    let ready = tokio::time::timeout(Duration::from_secs(20), stdout.next_line())
        .await
        .expect("timed out waiting for akortd")
        .expect("read daemon readiness")
        .expect("akortd exited before readiness");
    let addr = ready
        .split_whitespace()
        .find_map(|part| part.strip_prefix("listen="))
        .expect("daemon readiness announces bound loopback address");
    let token_path = state_dir.0.join(akort_daemon::daemon::SESSION_TOKEN_FILE);

    let channel = tonic::transport::Endpoint::from_shared(format!("http://{addr}"))
        .expect("loopback endpoint")
        .connect()
        .await
        .expect("connect to daemon");
    let mut unauthenticated = EnvironmentServiceClient::new(channel.clone());
    let rejected = unauthenticated
        .list_environments(v1::ListEnvironmentsRequest::default())
        .await
        .expect_err("loopback RPC without credentials must fail closed");
    assert_eq!(rejected.code(), tonic::Code::Unauthenticated);

    let token = std::fs::read_to_string(&token_path).expect("read daemon session token");
    let mut request = tonic::Request::new(v1::ListEnvironmentsRequest::default());
    request
        .metadata_mut()
        .insert("x-akort-actor", MetadataValue::from_static("owner"));
    request.metadata_mut().insert(
        "x-akort-device",
        MetadataValue::from_static("desktop-local"),
    );
    request.metadata_mut().insert(
        akort_daemon::server::CREDENTIAL_HEADER,
        token.trim().parse().expect("session token metadata"),
    );
    let environments = EnvironmentServiceClient::new(channel)
        .list_environments(request)
        .await
        .expect("desktop-equivalent authenticated owner read")
        .into_inner();
    assert!(
        !environments.rows.is_empty(),
        "seeded owner read returned no rows"
    );

    child.kill().await.expect("stop test daemon");
}
