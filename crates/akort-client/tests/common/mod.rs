#![allow(dead_code)]

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use akort_client::shadow::atlas::ENV_LOCAL;
use akort_client::{AkortClient, AkortStore, DeviceScope, ShadowBackend, ShadowControls, v1};

pub const DEVICE: &str = "device-desktop";

pub fn scope() -> DeviceScope {
    DeviceScope {
        environment_id: ENV_LOCAL.to_owned(),
        principal_id: "principal-owner".to_owned(),
        device_id: DEVICE.to_owned(),
    }
}

pub fn shadow() -> (Arc<dyn AkortClient>, ShadowControls) {
    let (backend, controls) = ShadowBackend::atlas();
    (Arc::new(backend.with_device_id(DEVICE)), controls)
}

pub fn target() -> v1::Target {
    v1::Target {
        environment_id: ENV_LOCAL.to_owned(),
        ..Default::default()
    }
}

pub fn meta(target: v1::Target, expected_revision: u64) -> Option<v1::CommandMeta> {
    Some(v1::CommandMeta {
        client_request_id: akort_proto::new_request_id(),
        target: Some(target),
        expected_revision,
        device_id: DEVICE.to_owned(),
    })
}

pub fn window(page_size: u32, token: &str) -> Option<v1::Window> {
    Some(v1::Window {
        target: Some(target()),
        page: Some(v1::PageRequest {
            page_size,
            page_token: token.to_owned(),
        }),
        ..Default::default()
    })
}

pub fn phase(receipt: &v1::Receipt) -> v1::ReceiptPhase {
    receipt
        .phase
        .and_then(|p| v1::ReceiptPhase::try_from(p).ok())
        .expect("receipt phase")
}

pub fn issue_code(receipt: &v1::Receipt) -> Option<v1::IssueCode> {
    receipt
        .issue
        .as_ref()
        .and_then(|i| i.code)
        .and_then(|c| v1::IssueCode::try_from(c).ok())
}

pub fn state(agent: &v1::Agent) -> v1::AgentState {
    agent
        .state
        .and_then(|s| v1::AgentState::try_from(s).ok())
        .expect("agent state")
}

/// Bounds an event-driven await so a broken invariant fails instead of hanging.
pub async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .expect("timed out waiting for an event-driven condition")
}

/// Finds an Atlas / Live courier tracking agent by paging the coordinator's subtree.
pub async fn agent(client: &Arc<dyn AkortClient>, id: &str) -> v1::Agent {
    let mission_root = akort_client::shadow::atlas::AGENT_COORDINATOR;
    let mut token = String::new();
    loop {
        let page = client
            .list_subtree(v1::ListSubtreeRequest {
                window: window(200, &token),
                root_id: mission_root.to_owned(),
                min_depth: 0,
                max_depth: 0,
            })
            .await
            .unwrap();
        if let Some(found) = page
            .rows
            .iter()
            .find(|a| a.r#ref.as_ref().is_some_and(|r| r.id == id))
        {
            return found.clone();
        }
        let info = page.page.unwrap();
        if !info.has_more {
            panic!("agent {id} not found");
        }
        token = info.next_page_token;
    }
}

pub async fn pin(client: &Arc<dyn AkortClient>, agent_id: &str) -> Option<v1::Pin> {
    client
        .list_pins(v1::ListPinsRequest {
            window: window(10, ""),
            account_key: None,
            agent_id: Some(agent_id.to_owned()),
        })
        .await
        .unwrap()
        .rows
        .into_iter()
        .next()
}

pub async fn pins_on(client: &Arc<dyn AkortClient>, account: &str) -> Vec<v1::Pin> {
    client
        .list_pins(v1::ListPinsRequest {
            window: window(500, ""),
            account_key: Some(account.to_owned()),
            agent_id: None,
        })
        .await
        .unwrap()
        .rows
}

pub async fn account(client: &Arc<dyn AkortClient>, key: &str) -> v1::Account {
    client
        .list_accounts(v1::ListAccountsRequest {
            window: window(100, ""),
            harness_key: None,
            pool_key: None,
        })
        .await
        .unwrap()
        .rows
        .into_iter()
        .find(|a| a.r#ref.as_ref().is_some_and(|r| r.id == key))
        .expect("account")
}

pub fn store(client: &Arc<dyn AkortClient>) -> AkortStore {
    AkortStore::new(client.clone(), scope())
}

pub async fn inject(controls: &ShadowControls, input: akort_client::ScenarioInput) {
    controls.inject(input).await.unwrap();
}

/// Awaits the first store snapshot satisfying `pred`, driven by change notifications.
pub async fn until(
    store: &AkortStore,
    pred: impl Fn(&akort_client::StoreSnapshot) -> bool + Send + 'static,
) -> Arc<akort_client::StoreSnapshot> {
    within(store.wait_for(pred)).await.expect("store closed")
}
