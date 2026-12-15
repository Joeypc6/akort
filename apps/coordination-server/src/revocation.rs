//! Signed operator revocation relay: verify, dedupe, store verbatim, serve back.
//!
//! Retention, eviction and replay are isolated per `(environment_id, operator_pub_b64)`, so an
//! unrelated self-signed signer can never evict a genuine signer's envelopes or nonces.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Mutex;

use actix_web::{HttpRequest, HttpResponse, web};

use crate::error::ApiError;
use crate::metrics::Counter;
use crate::state::AppState;
use crate::wire::{
    self, RevocationAccepted, RevocationEnvelope, RevocationListQuery, RevocationListResponse,
    is_valid_id,
};
use crate::{crypto, ratelimit, read_body};

pub const MAX_PER_SIGNER: usize = 256;
pub const MAX_REPLAY_PER_SIGNER: usize = 1024;
pub const MAX_SIGNERS_PER_ENVIRONMENT: usize = 16;
pub const MAX_ENVIRONMENTS: usize = 10_000;
pub const MAX_REVOCATIONS_TOTAL: usize = 100_000;
/// Every stored envelope has a replay record, so this also bounds envelopes.
pub const MAX_REPLAY_TOTAL: usize = 100_000;
const MAX_BODY_BYTES: usize = 4 * 1024;
pub const REVOCATION_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const GLOBAL_SWEEP_INTERVAL_MS: u64 = 60_000;
const OPERATOR_KEY_BYTES: usize = 32;

#[derive(Debug)]
struct StoredRevocation {
    envelope: RevocationEnvelope,
    received_at_ms: u64,
}

fn expired(received_at_ms: u64, now_ms: u64) -> bool {
    received_at_ms.saturating_add(REVOCATION_TTL_MS) <= now_ms
}

#[derive(Debug, Default, Clone, Copy)]
struct Totals {
    entries: usize,
    replay: usize,
}

impl Totals {
    fn add(&mut self, other: Totals) {
        self.entries += other.entries;
        self.replay += other.replay;
    }

    fn sub(&mut self, other: Totals) {
        self.entries = self.entries.saturating_sub(other.entries);
        self.replay = self.replay.saturating_sub(other.replay);
    }
}

/// Both queues are in arrival order, so expiry pops from the front; only `entries` is evicted by
/// count, while `replay` keeps every nonce for the full TTL (a superset of `entries`).
#[derive(Debug, Default)]
struct SignerLog {
    entries: VecDeque<StoredRevocation>,
    replay: VecDeque<(String, u64)>,
    nonces: HashMap<String, u64>,
}

impl SignerLog {
    fn sweep(&mut self, now_ms: u64) -> Totals {
        let mut removed = Totals::default();
        while self
            .entries
            .front()
            .is_some_and(|r| expired(r.received_at_ms, now_ms))
        {
            self.entries.pop_front();
            removed.entries += 1;
        }
        while self
            .replay
            .front()
            .is_some_and(|(_, at)| expired(*at, now_ms))
        {
            if let Some((nonce, _)) = self.replay.pop_front() {
                self.nonces.remove(&nonce);
                removed.replay += 1;
            }
        }
        removed
    }

    fn live_entries(&self, now_ms: u64) -> usize {
        self.entries
            .iter()
            .filter(|r| !expired(r.received_at_ms, now_ms))
            .count()
    }
}

#[derive(Debug, Default)]
struct EnvLog {
    signers: HashMap<String, SignerLog>,
}

impl EnvLog {
    fn sweep(&mut self, now_ms: u64) -> Totals {
        let mut removed = Totals::default();
        self.signers.retain(|_, log| {
            removed.add(log.sweep(now_ms));
            !log.replay.is_empty()
        });
        removed
    }
}

#[derive(Debug, Default)]
struct RevocationInner {
    by_env: HashMap<String, EnvLog>,
    totals: Totals,
    last_global_sweep_ms: u64,
}

impl RevocationInner {
    fn sweep_all(&mut self, now_ms: u64) {
        let mut removed = Totals::default();
        self.by_env.retain(|_, log| {
            removed.add(log.sweep(now_ms));
            !log.signers.is_empty()
        });
        self.totals.sub(removed);
        self.last_global_sweep_ms = now_ms;
    }

    fn sweep_env(&mut self, environment_id: &str, now_ms: u64) {
        if let Some(log) = self.by_env.get_mut(environment_id) {
            let removed = log.sweep(now_ms);
            if log.signers.is_empty() {
                self.by_env.remove(environment_id);
            }
            self.totals.sub(removed);
        }
    }

    fn is_replay(&self, envelope: &RevocationEnvelope) -> bool {
        self.by_env
            .get(&envelope.environment_id)
            .and_then(|env| env.signers.get(&envelope.operator_pub_b64))
            .is_some_and(|log| log.nonces.contains_key(&envelope.nonce_b64))
    }
}

#[derive(Debug, Default)]
pub struct RevocationStore {
    inner: Mutex<RevocationInner>,
}

impl RevocationStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn responsive(&self) -> bool {
        crate::state::lock_healthy(&self.inner)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RevocationInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stores a signature-verified envelope verbatim. Evicts the signer's oldest envelope past
    /// 256; rejects with `Capacity` (global caps included) rather than evicting another signer or
    /// forgetting a nonce. All rejections happen before any state is created.
    pub fn insert(&self, envelope: RevocationEnvelope, now_ms: u64) -> Result<(), ApiError> {
        let mut inner = self.lock();
        if now_ms.saturating_sub(inner.last_global_sweep_ms) >= GLOBAL_SWEEP_INTERVAL_MS {
            inner.sweep_all(now_ms);
        } else {
            inner.sweep_env(&envelope.environment_id, now_ms);
        }
        if inner.is_replay(&envelope) {
            return Err(ApiError::Conflict("replay"));
        }
        if inner.totals.entries >= MAX_REVOCATIONS_TOTAL || inner.totals.replay >= MAX_REPLAY_TOTAL
        {
            return Err(ApiError::Capacity);
        }
        if !inner.by_env.contains_key(&envelope.environment_id) {
            if inner.by_env.len() >= MAX_ENVIRONMENTS {
                inner.sweep_all(now_ms);
            }
            if inner.by_env.len() >= MAX_ENVIRONMENTS {
                return Err(ApiError::Capacity);
            }
        }
        let env_log = inner
            .by_env
            .entry(envelope.environment_id.clone())
            .or_default();
        let known_signer = env_log.signers.contains_key(&envelope.operator_pub_b64);
        if !known_signer && env_log.signers.len() >= MAX_SIGNERS_PER_ENVIRONMENT {
            return Err(ApiError::Capacity);
        }
        let log = env_log
            .signers
            .entry(envelope.operator_pub_b64.clone())
            .or_default();
        if log.nonces.contains_key(&envelope.nonce_b64) {
            return Err(ApiError::Conflict("replay"));
        }
        if log.replay.len() >= MAX_REPLAY_PER_SIGNER {
            return Err(ApiError::Capacity);
        }
        log.nonces.insert(envelope.nonce_b64.clone(), now_ms);
        log.replay.push_back((envelope.nonce_b64.clone(), now_ms));
        let mut added = Totals {
            entries: 1,
            replay: 1,
        };
        if log.entries.len() >= MAX_PER_SIGNER {
            log.entries.pop_front();
            added.entries -= 1;
        }
        log.entries.push_back(StoredRevocation {
            envelope,
            received_at_ms: now_ms,
        });
        inner.totals.add(added);
        Ok(())
    }

    /// Envelopes with `issued_at_ms >= since_ms`, sorted by `issued_at_ms` ascending; only
    /// `operator_pub_b64`'s envelopes when given, otherwise all signers merged.
    pub fn list(
        &self,
        environment_id: &str,
        since_ms: Option<u64>,
        operator_pub_b64: Option<&str>,
        now_ms: u64,
    ) -> Vec<RevocationEnvelope> {
        let mut inner = self.lock();
        inner.sweep_env(environment_id, now_ms);
        let Some(env_log) = inner.by_env.get(environment_id) else {
            return Vec::new();
        };
        let since = since_ms.unwrap_or(0);
        let mut out: Vec<RevocationEnvelope> = env_log
            .signers
            .iter()
            .filter(|(operator, _)| {
                operator_pub_b64.is_none_or(|wanted| wanted == operator.as_str())
            })
            .flat_map(|(_, log)| log.entries.iter().map(|r| &r.envelope))
            .filter(|e| e.issued_at_ms >= since)
            .cloned()
            .collect();
        out.sort_by_key(|e| e.issued_at_ms);
        out
    }

    /// Unexpired envelopes per environment across signers (TTL measured from `received_at_ms`).
    pub fn counts_by_environment(&self, now_ms: u64) -> BTreeMap<String, usize> {
        let inner = self.lock();
        inner
            .by_env
            .iter()
            .map(|(env, log)| {
                let live = log.signers.values().map(|s| s.live_entries(now_ms)).sum();
                (env.clone(), live)
            })
            .filter(|(_, n)| *n > 0)
            .collect()
    }
}

/// `POST /v1/revocations` → 202 `RevocationAccepted`. The body is read only after the per-IP
/// rate-limit gate admits the request.
pub async fn post(
    state: web::Data<AppState>,
    req: HttpRequest,
    payload: web::Payload,
) -> Result<HttpResponse, ApiError> {
    ratelimit::admit(&state, &req)?;
    let body = read_body(payload, MAX_BODY_BYTES).await?;
    let envelope: RevocationEnvelope = wire::parse_json(&body)?;
    envelope.validate()?;
    let message = crypto::revocation_message(
        &envelope.environment_id,
        &envelope.device_id,
        envelope.issued_at_ms,
        &envelope.nonce_b64,
    );
    crypto::verify_ed25519(
        &envelope.operator_pub_b64,
        message.as_bytes(),
        &envelope.signature_b64,
    )
    .map_err(|_| ApiError::BadSignature)?;
    state.revocations.insert(envelope, state.now_ms())?;
    state.metrics.inc(Counter::Revocations);
    Ok(HttpResponse::Accepted().json(RevocationAccepted { accepted: true }))
}

/// `GET /v1/revocations/{environment_id}?since_ms=&operator_pub_b64=` → 200 `RevocationListResponse`.
pub async fn list(
    state: web::Data<AppState>,
    environment_id: web::Path<String>,
    query: web::Query<RevocationListQuery>,
) -> Result<HttpResponse, ApiError> {
    let environment_id = environment_id.into_inner();
    if !is_valid_id(&environment_id) {
        return Err(ApiError::Validation("invalid_id"));
    }
    if let Some(operator) = query.operator_pub_b64.as_deref() {
        let is_key = crypto::b64_decode(operator).is_ok_and(|b| b.len() == OPERATOR_KEY_BYTES);
        if !is_key {
            return Err(ApiError::Validation("invalid_query"));
        }
    }
    let revocations = state.revocations.list(
        &environment_id,
        query.since_ms,
        query.operator_pub_b64.as_deref(),
        state.now_ms(),
    );
    Ok(HttpResponse::Ok().json(RevocationListResponse { revocations }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_app;
    use crate::config::Config;
    use crate::testing::{TestHarness, harness};
    use actix_web::http::StatusCode;
    use actix_web::test;
    use ed25519_dalek::{Signer, SigningKey};

    fn signed(
        sk: &SigningKey,
        env: &str,
        device: &str,
        issued_at_ms: u64,
        nonce: &str,
    ) -> RevocationEnvelope {
        let msg = crypto::revocation_message(env, device, issued_at_ms, nonce);
        RevocationEnvelope {
            environment_id: env.into(),
            device_id: device.into(),
            operator_pub_b64: crypto::b64_encode(sk.verifying_key().as_bytes()),
            issued_at_ms,
            nonce_b64: nonce.into(),
            signature_b64: crypto::b64_encode(&sk.sign(msg.as_bytes()).to_bytes()),
        }
    }

    fn key() -> SigningKey {
        SigningKey::from_bytes(&[9u8; 32])
    }

    fn nonce(i: usize) -> String {
        crypto::b64_encode(&(i as u64).to_be_bytes())
    }

    async fn post_env(
        h: &TestHarness,
        env: &RevocationEnvelope,
    ) -> (StatusCode, serde_json::Value) {
        let app = test::init_service(build_app(h.state.clone())).await;
        let req = test::TestRequest::post()
            .uri("/v1/revocations")
            .set_json(env)
            .to_request();
        let resp = test::call_service(&app, req).await;
        let status = resp.status();
        (status, test::read_body_json(resp).await)
    }

    async fn get_list(h: &TestHarness, uri: &str) -> (StatusCode, serde_json::Value) {
        let app = test::init_service(build_app(h.state.clone())).await;
        let resp = test::call_service(&app, test::TestRequest::get().uri(uri).to_request()).await;
        let status = resp.status();
        (status, test::read_body_json(resp).await)
    }

    #[actix_web::test]
    async fn good_signature_is_accepted_and_served_verbatim() {
        let h = harness(Config::default());
        let env = signed(&key(), "env1", "dev1", 10, &nonce(1));
        let (status, body) = post_env(&h, &env).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body, serde_json::json!({"accepted": true}));
        assert_eq!(h.state.metrics.get(Counter::Revocations), 1);

        let (status, body) = get_list(&h, "/v1/revocations/env1").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, serde_json::json!({"revocations": [env]}));
        let (_, other) = get_list(&h, "/v1/revocations/env2").await;
        assert_eq!(other, serde_json::json!({"revocations": []}));
    }

    #[actix_web::test]
    async fn bad_or_tampered_signature_is_rejected() {
        let h = harness(Config::default());
        let good = signed(&key(), "env1", "dev1", 10, &nonce(1));

        let tampered = [
            RevocationEnvelope {
                device_id: "dev2".into(),
                ..good.clone()
            },
            RevocationEnvelope {
                issued_at_ms: 11,
                ..good.clone()
            },
            RevocationEnvelope {
                environment_id: "env2".into(),
                ..good.clone()
            },
            RevocationEnvelope {
                operator_pub_b64: crypto::b64_encode(
                    SigningKey::from_bytes(&[3u8; 32])
                        .verifying_key()
                        .as_bytes(),
                ),
                ..good.clone()
            },
            RevocationEnvelope {
                signature_b64: "AAAA".into(),
                ..good.clone()
            },
            RevocationEnvelope {
                operator_pub_b64: "not*base64".into(),
                ..good.clone()
            },
        ];
        for env in tampered {
            let (status, body) = post_env(&h, &env).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body, serde_json::json!({"error": "bad_signature"}));
        }
        assert_eq!(h.state.metrics.get(Counter::Revocations), 0);
        assert!(
            h.state
                .revocations
                .list("env1", None, None, h.state.now_ms())
                .is_empty()
        );
    }

    #[actix_web::test]
    async fn invalid_ids_and_nonce_are_validation_errors() {
        let h = harness(Config::default());
        let bad_id = signed(&key(), "env/1", "dev1", 10, &nonce(1));
        let (status, body) = post_env(&h, &bad_id).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_id");
        let bad_nonce = signed(&key(), "env1", "dev1", 10, "!!");
        let (status, body) = post_env(&h, &bad_nonce).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_nonce");
        let (status, body) = get_list(&h, "/v1/revocations/env%2F1").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_id");
    }

    #[actix_web::test]
    async fn replayed_nonce_conflicts_per_environment() {
        let h = harness(Config::default());
        let first = signed(&key(), "env1", "dev1", 10, &nonce(1));
        assert_eq!(post_env(&h, &first).await.0, StatusCode::ACCEPTED);
        let (status, body) = post_env(&h, &first).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body, serde_json::json!({"error": "replay"}));
        let same_nonce_new_device = signed(&key(), "env1", "dev2", 11, &nonce(1));
        assert_eq!(
            post_env(&h, &same_nonce_new_device).await.0,
            StatusCode::CONFLICT
        );
        let other_env = signed(&key(), "env2", "dev1", 10, &nonce(1));
        assert_eq!(post_env(&h, &other_env).await.0, StatusCode::ACCEPTED);
        assert_eq!(h.state.metrics.get(Counter::Revocations), 2);
    }

    #[actix_web::test]
    async fn oldest_is_evicted_past_the_per_signer_bound() {
        let store = RevocationStore::new();
        let sk = key();
        for i in 0..=MAX_PER_SIGNER {
            store
                .insert(signed(&sk, "env1", "dev", i as u64, &nonce(i)), 1_000)
                .unwrap();
        }
        let all = store.list("env1", None, None, 1_000);
        assert_eq!(all.len(), MAX_PER_SIGNER);
        assert_eq!(all.first().unwrap().issued_at_ms, 1);
        assert_eq!(all.last().unwrap().issued_at_ms, MAX_PER_SIGNER as u64);
        assert_eq!(store.counts_by_environment(1_000)["env1"], MAX_PER_SIGNER);
    }

    #[actix_web::test]
    async fn replay_is_rejected_after_envelope_eviction_within_ttl() {
        let store = RevocationStore::new();
        let sk = key();
        for i in 0..=MAX_PER_SIGNER {
            store
                .insert(signed(&sk, "env1", "dev", i as u64, &nonce(i)), 1_000)
                .unwrap();
        }
        let evicted = signed(&sk, "env1", "dev", 0, &nonce(0));
        assert_eq!(
            store.insert(evicted.clone(), 2_000).unwrap_err(),
            ApiError::Conflict("replay")
        );
        let almost = 1_000 + REVOCATION_TTL_MS - 1;
        assert_eq!(
            store.insert(evicted.clone(), almost).unwrap_err(),
            ApiError::Conflict("replay")
        );
        store.insert(evicted, 1_000 + REVOCATION_TTL_MS).unwrap();
    }

    #[actix_web::test]
    async fn replay_table_full_rejects_with_capacity_instead_of_forgetting() {
        let store = RevocationStore::new();
        let sk = key();
        for i in 0..MAX_REPLAY_PER_SIGNER {
            store
                .insert(signed(&sk, "env1", "dev", i as u64, &nonce(i)), 1_000)
                .unwrap();
        }
        let next = MAX_REPLAY_PER_SIGNER;
        assert_eq!(
            store
                .insert(signed(&sk, "env1", "dev", 0, &nonce(next)), 1_000)
                .unwrap_err(),
            ApiError::Capacity
        );
        assert_eq!(
            store
                .insert(signed(&sk, "env1", "dev", 0, &nonce(0)), 1_000)
                .unwrap_err(),
            ApiError::Conflict("replay")
        );
        store
            .insert(
                signed(&sk, "env1", "dev", 0, &nonce(next)),
                1_000 + REVOCATION_TTL_MS,
            )
            .unwrap();
    }

    #[actix_web::test]
    async fn foreign_signer_flood_cannot_evict_the_genuine_signer() {
        let store = RevocationStore::new();
        let genuine = key();
        let genuine_env = signed(&genuine, "env1", "victim", 7, &nonce(0));
        store.insert(genuine_env.clone(), 1_000).unwrap();
        let attacker = SigningKey::from_bytes(&[4u8; 32]);
        for i in 0..(MAX_REPLAY_PER_SIGNER + 10) {
            let _ = store.insert(signed(&attacker, "env1", "dev", i as u64, &nonce(i)), 1_001);
        }
        let mine = store.list("env1", None, Some(&genuine_env.operator_pub_b64), 1_002);
        assert_eq!(mine, vec![genuine_env.clone()]);
        assert_eq!(
            store.insert(genuine_env, 1_002).unwrap_err(),
            ApiError::Conflict("replay")
        );
        let attacker_count = store.list("env1", None, None, 1_002).len() - 1;
        assert_eq!(attacker_count, MAX_PER_SIGNER);
    }

    #[actix_web::test]
    async fn signer_count_is_bounded_without_evicting_existing_signers() {
        let store = RevocationStore::new();
        let signers: Vec<SigningKey> = (0..=MAX_SIGNERS_PER_ENVIRONMENT as u8)
            .map(|i| SigningKey::from_bytes(&[100 + i; 32]))
            .collect();
        for (i, sk) in signers.iter().take(MAX_SIGNERS_PER_ENVIRONMENT).enumerate() {
            store
                .insert(signed(sk, "env1", "dev", i as u64, &nonce(i)), 1_000)
                .unwrap();
        }
        let newcomer = signers.last().unwrap();
        assert_eq!(
            store
                .insert(signed(newcomer, "env1", "dev", 99, &nonce(99)), 1_000)
                .unwrap_err(),
            ApiError::Capacity
        );
        assert_eq!(
            store.list("env1", None, None, 1_000).len(),
            MAX_SIGNERS_PER_ENVIRONMENT
        );
        store
            .insert(signed(&signers[0], "env1", "dev", 50, &nonce(50)), 1_000)
            .unwrap();
        store
            .insert(signed(newcomer, "env2", "dev", 99, &nonce(99)), 1_000)
            .unwrap();
        store
            .insert(
                signed(newcomer, "env1", "dev", 99, &nonce(99)),
                1_000 + REVOCATION_TTL_MS,
            )
            .unwrap();
    }

    fn raw(env: &str, operator: &str, i: usize) -> RevocationEnvelope {
        RevocationEnvelope {
            environment_id: env.into(),
            device_id: "dev".into(),
            operator_pub_b64: operator.into(),
            issued_at_ms: i as u64,
            nonce_b64: nonce(i),
            signature_b64: String::new(),
        }
    }

    #[actix_web::test]
    async fn global_cap_rejects_without_evicting_or_creating_state() {
        let store = RevocationStore::new();
        let signers = MAX_REVOCATIONS_TOTAL / MAX_ENVIRONMENTS;
        for e in 0..MAX_ENVIRONMENTS {
            for s in 0..signers {
                store
                    .insert(raw(&format!("e{e}"), &format!("s{s}"), 1), 1_000)
                    .unwrap();
            }
        }
        assert_eq!(store.lock().totals.entries, MAX_REVOCATIONS_TOTAL);

        let newcomer = raw("e0", "s0", 2);
        assert_eq!(
            store.insert(newcomer.clone(), 1_001).unwrap_err(),
            ApiError::Capacity
        );
        assert_eq!(
            store.insert(raw("e0", "s0", 1), 1_001).unwrap_err(),
            ApiError::Conflict("replay")
        );
        assert_eq!(
            store.insert(raw("fresh", "s0", 1), 1_001).unwrap_err(),
            ApiError::Capacity
        );
        {
            let inner = store.lock();
            assert_eq!(inner.by_env.len(), MAX_ENVIRONMENTS);
            assert!(!inner.by_env.contains_key("fresh"));
            assert_eq!(inner.totals.entries, MAX_REVOCATIONS_TOTAL);
            assert_eq!(inner.totals.replay, MAX_REPLAY_TOTAL);
        }
        assert_eq!(store.list("e0", None, None, 1_001).len(), signers);

        store.insert(newcomer, 1_000 + REVOCATION_TTL_MS).unwrap();
        assert_eq!(store.lock().totals.entries, 1);
    }

    #[actix_web::test]
    async fn totals_track_eviction_and_expiry() {
        let store = RevocationStore::new();
        let sk = key();
        for i in 0..=MAX_PER_SIGNER {
            store
                .insert(signed(&sk, "env1", "dev", i as u64, &nonce(i)), 1_000)
                .unwrap();
        }
        let totals = store.lock().totals;
        assert_eq!(totals.entries, MAX_PER_SIGNER);
        assert_eq!(totals.replay, MAX_PER_SIGNER + 1);
        store.list("env1", None, None, 1_000 + REVOCATION_TTL_MS);
        let totals = store.lock().totals;
        assert_eq!((totals.entries, totals.replay), (0, 0));
    }

    #[actix_web::test]
    async fn post_is_rate_limited_per_ip_before_the_body_is_read() {
        let h = harness(Config::default());
        for i in 0..ratelimit::BUCKET_CAPACITY as usize {
            let env = signed(&key(), "env1", "dev1", i as u64, &nonce(i));
            assert_eq!(post_env(&h, &env).await.0, StatusCode::ACCEPTED);
        }
        let env = signed(&key(), "env1", "dev1", 99, &nonce(99));
        let app = test::init_service(build_app(h.state.clone())).await;
        let req = test::TestRequest::post()
            .uri("/v1/revocations")
            .set_json(&env)
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(resp.headers().contains_key("retry-after"));
        let body: serde_json::Value = test::read_body_json(resp).await;
        assert_eq!(body["error"], "rate_limited");
        assert_eq!(h.state.metrics.get(Counter::RateLimited), 1);
        assert_eq!(
            h.state.metrics.get(Counter::Revocations),
            u64::from(ratelimit::BUCKET_CAPACITY)
        );

        h.clock.advance(ratelimit::BUCKET_REFILL_WINDOW_MS);
        assert_eq!(post_env(&h, &env).await.0, StatusCode::ACCEPTED);
    }

    #[actix_web::test]
    async fn oversized_body_is_payload_too_large() {
        let h = harness(Config::default());
        let app = test::init_service(build_app(h.state.clone())).await;
        let req = test::TestRequest::post()
            .uri("/v1/revocations")
            .set_payload(vec![b'x'; MAX_BODY_BYTES + 1])
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let body: serde_json::Value = test::read_body_json(resp).await;
        assert_eq!(body["error"], "payload_too_large");
    }

    #[actix_web::test]
    async fn operator_filter_returns_only_that_signer_and_validates_the_key() {
        let h = harness(Config::default());
        let a = key();
        let b = SigningKey::from_bytes(&[5u8; 32]);
        let env_a = signed(&a, "env1", "dev1", 20, &nonce(1));
        let env_b = signed(&b, "env1", "dev1", 10, &nonce(2));
        assert_eq!(post_env(&h, &env_a).await.0, StatusCode::ACCEPTED);
        assert_eq!(post_env(&h, &env_b).await.0, StatusCode::ACCEPTED);

        let (_, merged) = get_list(&h, "/v1/revocations/env1").await;
        assert_eq!(merged, serde_json::json!({"revocations": [env_b, env_a]}));
        let uri = format!(
            "/v1/revocations/env1?operator_pub_b64={}",
            env_a.operator_pub_b64
        );
        let (status, only_a) = get_list(&h, &uri).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(only_a, serde_json::json!({"revocations": [env_a]}));
        let unknown = format!(
            "/v1/revocations/env1?operator_pub_b64={}",
            crypto::b64_encode(&[8u8; 32])
        );
        let (status, none) = get_list(&h, &unknown).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(none, serde_json::json!({"revocations": []}));

        for bad in ["!!", &crypto::b64_encode(&[1u8; 31])] {
            let (status, body) =
                get_list(&h, &format!("/v1/revocations/env1?operator_pub_b64={bad}")).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"], "invalid_query");
        }
    }

    #[actix_web::test]
    async fn entries_expire_thirty_days_after_receipt() {
        let store = RevocationStore::new();
        let sk = key();
        store
            .insert(signed(&sk, "env1", "dev", 5, &nonce(1)), 1_000)
            .unwrap();
        let almost = 1_000 + REVOCATION_TTL_MS - 1;
        assert_eq!(store.list("env1", None, None, almost).len(), 1);
        assert_eq!(store.counts_by_environment(almost).len(), 1);
        let expired = 1_000 + REVOCATION_TTL_MS;
        assert!(store.counts_by_environment(expired).is_empty());
        assert!(store.list("env1", None, None, expired).is_empty());
        assert!(store.lock().by_env.is_empty());
        store
            .insert(signed(&sk, "env1", "dev", 5, &nonce(1)), expired)
            .unwrap();
    }

    #[actix_web::test]
    async fn global_sweep_drops_expired_environments_on_insert() {
        let store = RevocationStore::new();
        let sk = key();
        store
            .insert(signed(&sk, "old", "dev", 1, &nonce(1)), 1_000)
            .unwrap();
        let later = 1_000 + REVOCATION_TTL_MS + GLOBAL_SWEEP_INTERVAL_MS;
        store
            .insert(signed(&sk, "new", "dev", 2, &nonce(2)), later)
            .unwrap();
        let inner = store.lock();
        assert!(!inner.by_env.contains_key("old"));
        assert!(inner.by_env.contains_key("new"));
    }

    #[actix_web::test]
    async fn environment_count_is_bounded() {
        let store = RevocationStore::new();
        let sk = key();
        for i in 0..MAX_ENVIRONMENTS {
            store
                .insert(signed(&sk, &format!("e{i}"), "dev", 1, &nonce(1)), 1_000)
                .unwrap();
        }
        let err = store
            .insert(signed(&sk, "overflow", "dev", 1, &nonce(1)), 1_000)
            .unwrap_err();
        assert_eq!(err, ApiError::Capacity);
        store
            .insert(signed(&sk, "e0", "dev2", 2, &nonce(2)), 1_000)
            .unwrap();
        let later = 1_000 + REVOCATION_TTL_MS;
        store
            .insert(signed(&sk, "overflow", "dev", 1, &nonce(1)), later)
            .unwrap();
    }

    #[actix_web::test]
    async fn list_filters_by_since_and_sorts_by_issued_at() {
        let h = harness(Config::default());
        let sk = key();
        for (i, issued) in [30u64, 10, 20].into_iter().enumerate() {
            let env = signed(&sk, "env1", "dev1", issued, &nonce(i));
            assert_eq!(post_env(&h, &env).await.0, StatusCode::ACCEPTED);
        }
        let issued = |body: &serde_json::Value| -> Vec<u64> {
            body["revocations"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["issued_at_ms"].as_u64().unwrap())
                .collect()
        };
        let (_, all) = get_list(&h, "/v1/revocations/env1").await;
        assert_eq!(issued(&all), [10, 20, 30]);
        let (_, since) = get_list(&h, "/v1/revocations/env1?since_ms=20").await;
        assert_eq!(issued(&since), [20, 30]);
        let (_, none) = get_list(&h, "/v1/revocations/env1?since_ms=31").await;
        assert!(issued(&none).is_empty());
        let (status, body) = get_list(&h, "/v1/revocations/env1?since_ms=abc").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_query");
    }

    #[actix_web::test]
    async fn expired_entries_are_not_served_after_clock_advance() {
        let h = harness(Config::default());
        let env = signed(&key(), "env1", "dev1", 10, &nonce(1));
        assert_eq!(post_env(&h, &env).await.0, StatusCode::ACCEPTED);
        h.clock.advance(REVOCATION_TTL_MS);
        let (_, body) = get_list(&h, "/v1/revocations/env1").await;
        assert_eq!(body, serde_json::json!({"revocations": []}));
    }
}
