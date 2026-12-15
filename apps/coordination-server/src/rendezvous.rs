//! Zero-knowledge pairing offer drop: store opaque ciphertext, hand it out exactly once.

use std::collections::HashMap;
use std::sync::Mutex;

use actix_web::{HttpRequest, HttpResponse, web};

use crate::error::ApiError;
use crate::metrics::Counter;
use crate::state::{AppState, lock_healthy};
use crate::wire::{self, CreateRendezvousRequest, CreateRendezvousResponse, RendezvousOffer};
use crate::{crypto, ratelimit, read_body};

/// 16 KiB of ciphertext is about 22 KiB of base64; the rest is the handle and field names.
const MAX_BODY_BYTES: usize = 32 * 1024;

#[derive(Debug)]
struct RendezvousEntry {
    ciphertext: Vec<u8>,
    expires_at_ms: u64,
}

impl RendezvousEntry {
    fn live(&self, now_ms: u64) -> bool {
        self.expires_at_ms > now_ms
    }
}

#[derive(Debug)]
pub struct RendezvousStore {
    max: usize,
    entries: Mutex<HashMap<String, RendezvousEntry>>,
}

impl RendezvousStore {
    pub fn new(max: usize) -> Self {
        Self {
            max,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// False when a panic poisoned the offer table.
    pub fn responsive(&self) -> bool {
        lock_healthy(&self.entries)
    }

    #[cfg(test)]
    pub(crate) fn poison_for_test(&self) {
        let _ = std::thread::scope(|s| {
            s.spawn(|| {
                let _guard = self.entries.lock().unwrap();
                panic!("poison");
            })
            .join()
        });
    }

    /// Unexpired, unconsumed offers (admin `rendezvous_pending`).
    pub fn pending_count(&self, now_ms: u64) -> usize {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.values().filter(|e| e.live(now_ms)).count()
    }

    /// Stores an offer; an expired entry under the same handle is replaced.
    fn insert(
        &self,
        handle: &str,
        ciphertext: Vec<u8>,
        expires_at_ms: u64,
        now_ms: u64,
    ) -> Result<(), ApiError> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.get(handle).is_some_and(|e| e.live(now_ms)) {
            return Err(ApiError::Conflict("handle_exists"));
        }
        entries.retain(|_, e| e.live(now_ms));
        if entries.len() >= self.max {
            return Err(ApiError::Capacity);
        }
        entries.insert(
            handle.to_owned(),
            RendezvousEntry {
                ciphertext,
                expires_at_ms,
            },
        );
        Ok(())
    }

    /// Removes and returns a live offer; missing, expired and consumed are indistinguishable.
    fn take(&self, handle: &str, now_ms: u64) -> Option<RendezvousEntry> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.remove(handle).filter(|e| e.live(now_ms))
    }
}

/// `POST /v1/rendezvous`. The body is read only after the rate-limit gate admits the request.
pub async fn create(
    state: web::Data<AppState>,
    req: HttpRequest,
    payload: web::Payload,
) -> Result<HttpResponse, ApiError> {
    ratelimit::admit(&state, &req)?;
    let body = read_body(payload, MAX_BODY_BYTES).await?;
    let request: CreateRendezvousRequest = wire::parse_json(&body)?;
    let ciphertext = request.validate()?;
    let now_ms = state.now_ms();
    let expires_at_ms = now_ms.saturating_add(request.ttl_secs * 1000);
    state
        .rendezvous
        .insert(&request.handle, ciphertext, expires_at_ms, now_ms)?;
    state.metrics.inc(Counter::RendezvousCreated);
    Ok(HttpResponse::Created().json(CreateRendezvousResponse {
        handle: request.handle,
        expires_at_ms,
    }))
}

/// `GET /v1/rendezvous/{handle}`: atomic remove-on-read, uniform 404.
pub async fn take(
    state: web::Data<AppState>,
    req: HttpRequest,
    handle: web::Path<String>,
) -> Result<HttpResponse, ApiError> {
    let ip = ratelimit::admit(&state, &req)?;
    let handle = handle.into_inner();
    let Some(entry) = state.rendezvous.take(&handle, state.now_ms()) else {
        ratelimit::record_miss(&state, ip);
        return Err(ApiError::NotFound);
    };
    state.metrics.inc(Counter::RendezvousConsumed);
    Ok(HttpResponse::Ok().json(RendezvousOffer {
        handle,
        ciphertext_b64: crypto::b64_encode(&entry.ciphertext),
        expires_at_ms: entry.expires_at_ms,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::testing::{TEST_START_MS, TestHarness, harness};
    use crate::{build_app, ratelimit::MISS_THRESHOLD};
    use actix_web::body::MessageBody;
    use actix_web::dev::ServiceResponse;
    use actix_web::http::{StatusCode, header};
    use actix_web::test;
    use serde_json::json;

    const HANDLE: &str = "hhhhhhhhhhhhhhhhhhhhhh";
    const PEER: &str = "203.0.113.7:1000";

    macro_rules! call {
        ($app:expr, $req:expr) => {
            test::call_service($app, $req.to_request()).await
        };
    }

    fn post(handle: &str, ttl_secs: u64) -> test::TestRequest {
        test::TestRequest::post()
            .uri("/v1/rendezvous")
            .peer_addr(PEER.parse().unwrap())
            .set_json(json!({ "handle": handle, "ciphertext_b64": "AQID", "ttl_secs": ttl_secs }))
    }

    fn get(handle: &str) -> test::TestRequest {
        test::TestRequest::get()
            .uri(&format!("/v1/rendezvous/{handle}"))
            .peer_addr(PEER.parse().unwrap())
    }

    async fn error_code<B: MessageBody>(resp: ServiceResponse<B>) -> String {
        test::read_body_json::<wire::ErrorBody, _>(resp).await.error
    }

    fn setup(config: Config) -> TestHarness {
        harness(config)
    }

    #[actix_web::test]
    async fn offer_is_single_use() {
        let h = setup(Config::default());
        let app = test::init_service(build_app(h.state.clone())).await;
        let resp = call!(&app, post(HANDLE, 60));
        assert_eq!(resp.status(), StatusCode::CREATED);
        let created: CreateRendezvousResponse = test::read_body_json(resp).await;
        assert_eq!(created.expires_at_ms, TEST_START_MS + 60_000);
        assert_eq!(h.state.rendezvous.pending_count(h.state.now_ms()), 1);

        let resp = call!(&app, get(HANDLE));
        assert_eq!(resp.status(), StatusCode::OK);
        let offer: RendezvousOffer = test::read_body_json(resp).await;
        assert_eq!(offer.ciphertext_b64, "AQID");
        assert_eq!(offer.handle, HANDLE);

        let resp = call!(&app, get(HANDLE));
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(error_code(resp).await, "not_found");
        assert_eq!(h.state.metrics.get(Counter::RendezvousCreated), 1);
        assert_eq!(h.state.metrics.get(Counter::RendezvousConsumed), 1);
        assert_eq!(h.state.rendezvous.pending_count(h.state.now_ms()), 0);
    }

    #[actix_web::test]
    async fn expired_offer_is_uniform_404() {
        let h = setup(Config::default());
        let app = test::init_service(build_app(h.state.clone())).await;
        assert_eq!(call!(&app, post(HANDLE, 1)).status(), StatusCode::CREATED);
        h.clock.advance(1_000);
        let expired = call!(&app, get(HANDLE));
        assert_eq!(expired.status(), StatusCode::NOT_FOUND);
        let missing = call!(&app, get(&"m".repeat(22)));
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_eq!(error_code(expired).await, error_code(missing).await);
        assert_eq!(h.state.metrics.get(Counter::RendezvousConsumed), 0);
    }

    #[actix_web::test]
    async fn ttl_bounds_are_enforced() {
        let h = setup(Config::default());
        let app = test::init_service(build_app(h.state.clone())).await;
        for ttl in [0, 601] {
            let resp = call!(&app, post(HANDLE, ttl));
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
            assert_eq!(error_code(resp).await, "invalid_ttl");
        }
        assert_eq!(call!(&app, post(HANDLE, 600)).status(), StatusCode::CREATED);
    }

    #[actix_web::test]
    async fn unknown_field_is_rejected() {
        let h = setup(Config::default());
        let app = test::init_service(build_app(h.state.clone())).await;
        let req = test::TestRequest::post()
            .uri("/v1/rendezvous")
            .peer_addr(PEER.parse().unwrap())
            .set_json(json!({ "handle": HANDLE, "ciphertext_b64": "AQ", "ttl_secs": 5, "x": 1 }));
        let resp = call!(&app, req);
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(error_code(resp).await, "unknown_field");
    }

    #[actix_web::test]
    async fn capacity_returns_503_until_expired_entries_are_swept() {
        let h = setup(Config {
            rendezvous_max: 2,
            ..Config::default()
        });
        let app = test::init_service(build_app(h.state.clone())).await;
        assert_eq!(
            call!(&app, post(&"a".repeat(22), 10)).status(),
            StatusCode::CREATED
        );
        assert_eq!(
            call!(&app, post(&"b".repeat(22), 60)).status(),
            StatusCode::CREATED
        );
        let full = call!(&app, post(&"c".repeat(22), 60));
        assert_eq!(full.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error_code(full).await, "capacity");
        h.clock.advance(10_000);
        assert_eq!(
            call!(&app, post(&"c".repeat(22), 60)).status(),
            StatusCode::CREATED
        );
    }

    #[actix_web::test]
    async fn live_handle_conflicts_but_expired_is_replaced() {
        let h = setup(Config::default());
        let app = test::init_service(build_app(h.state.clone())).await;
        assert_eq!(call!(&app, post(HANDLE, 5)).status(), StatusCode::CREATED);
        let dup = call!(&app, post(HANDLE, 5));
        assert_eq!(dup.status(), StatusCode::CONFLICT);
        assert_eq!(error_code(dup).await, "handle_exists");
        h.clock.advance(5_000);
        assert_eq!(call!(&app, post(HANDLE, 5)).status(), StatusCode::CREATED);
        assert_eq!(call!(&app, get(HANDLE)).status(), StatusCode::OK);
    }

    #[actix_web::test]
    async fn misses_lock_out_every_rendezvous_route_with_retry_after() {
        let h = setup(Config::default());
        let app = test::init_service(build_app(h.state.clone())).await;
        for _ in 0..MISS_THRESHOLD {
            assert_eq!(call!(&app, get(HANDLE)).status(), StatusCode::NOT_FOUND);
        }
        assert_eq!(h.state.metrics.get(Counter::RendezvousLockouts), 1);
        for req in [get(HANDLE), post(HANDLE, 5)] {
            let resp = call!(&app, req);
            assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(resp.headers().get(header::RETRY_AFTER).unwrap(), "1");
        }
        h.clock.advance(1_000);
        assert_eq!(call!(&app, post(HANDLE, 5)).status(), StatusCode::CREATED);
    }

    #[actix_web::test]
    async fn rate_limit_runs_before_parsing() {
        let h = setup(Config::default());
        let app = test::init_service(build_app(h.state.clone())).await;
        let garbage = || {
            test::TestRequest::post()
                .uri("/v1/rendezvous")
                .peer_addr(PEER.parse().unwrap())
                .set_payload("not json")
        };
        for _ in 0..ratelimit::BUCKET_CAPACITY {
            assert_eq!(call!(&app, garbage()).status(), StatusCode::BAD_REQUEST);
        }
        let resp = call!(&app, garbage());
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(resp.headers().get(header::RETRY_AFTER).unwrap(), "2");
    }

    #[actix_web::test]
    async fn oversized_body_is_413_after_the_gate_and_429_when_limited() {
        let h = setup(Config::default());
        let app = test::init_service(build_app(h.state.clone())).await;
        let huge = || {
            test::TestRequest::post()
                .uri("/v1/rendezvous")
                .peer_addr(PEER.parse().unwrap())
                .set_payload(vec![b'x'; MAX_BODY_BYTES + 1])
        };
        let resp = call!(&app, huge());
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(error_code(resp).await, "payload_too_large");
        for _ in 1..ratelimit::BUCKET_CAPACITY {
            call!(&app, huge());
        }
        let resp = call!(&app, huge());
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(error_code(resp).await, "rate_limited");
    }

    #[actix_web::test]
    async fn every_rendezvous_response_is_no_store() {
        let h = setup(Config::default());
        let app = test::init_service(build_app(h.state.clone())).await;
        let no_store = |resp: &ServiceResponse<_>| {
            assert_eq!(
                resp.headers().get(header::CACHE_CONTROL).unwrap(),
                "no-store"
            );
        };
        let created = call!(&app, post(HANDLE, 60));
        assert_eq!(created.status(), StatusCode::CREATED);
        no_store(&created);
        let conflict = call!(&app, post(HANDLE, 60));
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        no_store(&conflict);
        let invalid = call!(&app, post(HANDLE, 0));
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        no_store(&invalid);
        let taken = call!(&app, get(HANDLE));
        assert_eq!(taken.status(), StatusCode::OK);
        no_store(&taken);
        let miss = call!(&app, get(HANDLE));
        assert_eq!(miss.status(), StatusCode::NOT_FOUND);
        no_store(&miss);
        for _ in 0..MISS_THRESHOLD {
            call!(&app, get(HANDLE));
        }
        let limited = call!(&app, get(HANDLE));
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        no_store(&limited);
    }

    #[actix_web::test]
    async fn forwarded_ip_shares_bucket_only_when_trusted() {
        for (trust_proxy, expect_limited) in [(true, true), (false, false)] {
            let h = setup(Config {
                trust_proxy,
                ..Config::default()
            });
            let app = test::init_service(build_app(h.state.clone())).await;
            let from = |peer: &str| {
                test::TestRequest::get()
                    .uri(&format!("/v1/rendezvous/{HANDLE}"))
                    .peer_addr(peer.parse().unwrap())
                    .insert_header(("x-forwarded-for", "192.0.2.9"))
            };
            for i in 0..MISS_THRESHOLD {
                let resp = call!(&app, from(&format!("198.51.100.{}:1", i + 1)));
                assert_eq!(resp.status(), StatusCode::NOT_FOUND);
            }
            let resp = call!(&app, from("198.51.100.200:1"));
            assert_eq!(
                resp.status() == StatusCode::TOO_MANY_REQUESTS,
                expect_limited,
                "trust_proxy={trust_proxy}"
            );
        }
    }
}
