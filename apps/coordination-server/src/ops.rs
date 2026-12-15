//! Liveness, readiness and Prometheus metrics.

use actix_web::{HttpResponse, web};

use crate::error::ApiError;
use crate::state::AppState;
use crate::wire::StatusBody;

const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4";

fn status(status: &str) -> StatusBody {
    StatusBody {
        status: status.to_owned(),
    }
}

/// `GET /healthz` → 200 `{"status":"ok"}`.
pub async fn healthz() -> Result<HttpResponse, ApiError> {
    Ok(HttpResponse::Ok().json(status("ok")))
}

/// `GET /readyz` → 200 `{"status":"ready"}` / 503 `{"status":"not_ready"}`.
/// Ready means the push sink is ready AND the in-memory stores respond (see [`AppState::ready`]).
pub async fn readyz(state: web::Data<AppState>) -> Result<HttpResponse, ApiError> {
    Ok(if state.ready() {
        HttpResponse::Ok().json(status("ready"))
    } else {
        HttpResponse::ServiceUnavailable().json(status("not_ready"))
    })
}

/// `GET /metrics` → Prometheus text from `Metrics::render_prometheus`.
pub async fn metrics(state: web::Data<AppState>) -> Result<HttpResponse, ApiError> {
    Ok(HttpResponse::Ok()
        .content_type(PROMETHEUS_CONTENT_TYPE)
        .body(state.metrics.render_prometheus()))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use actix_web::http::{StatusCode, header};
    use actix_web::test;
    use async_trait::async_trait;

    use super::*;
    use crate::build_app;
    use crate::clock::ManualClock;
    use crate::config::Config;
    use crate::metrics::Counter;
    use crate::push::{PushError, PushSink, PushTarget, WakeupPayload};
    use crate::testing::harness;

    struct DownSink;

    #[async_trait]
    impl PushSink for DownSink {
        async fn deliver(&self, _: &PushTarget, _: &WakeupPayload) -> Result<(), PushError> {
            Err(PushError::Unavailable)
        }

        fn ready(&self) -> bool {
            false
        }
    }

    #[actix_web::test]
    async fn healthz_is_ok() {
        let h = harness(Config::default());
        let app = test::init_service(build_app(h.state.clone())).await;
        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/healthz").to_request()).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body: StatusBody = test::read_body_json(resp).await;
        assert_eq!(body, status("ok"));
    }

    #[actix_web::test]
    async fn readyz_is_ready_with_a_ready_sink() {
        let h = harness(Config::default());
        let app = test::init_service(build_app(h.state.clone())).await;
        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/readyz").to_request()).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body: StatusBody = test::read_body_json(resp).await;
        assert_eq!(body, status("ready"));
    }

    #[actix_web::test]
    async fn readyz_is_503_when_the_sink_is_not_ready() {
        let state = web::Data::new(AppState::new(
            Config::default(),
            Arc::new(ManualClock::new(1)),
            Arc::new(DownSink),
        ));
        let app = test::init_service(build_app(state)).await;
        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/readyz").to_request()).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body: StatusBody = test::read_body_json(resp).await;
        assert_eq!(body, status("not_ready"));
    }

    #[actix_web::test]
    async fn readyz_is_503_when_a_store_lock_is_poisoned() {
        let h = harness(Config::default());
        h.state.rendezvous.poison_for_test();
        let app = test::init_service(build_app(h.state.clone())).await;
        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/readyz").to_request()).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[actix_web::test]
    async fn readyz_is_503_when_a_store_lock_is_stuck_held() {
        let h = harness(Config::default());
        let held = h.state.rate_limiter.hold_for_test();
        let app = test::init_service(build_app(h.state.clone())).await;
        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/readyz").to_request()).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        drop(held);
        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/readyz").to_request()).await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[actix_web::test]
    async fn metrics_serves_prometheus_text() {
        let h = harness(Config::default());
        h.state.metrics.inc(Counter::Revocations);
        let app = test::init_service(build_app(h.state.clone())).await;
        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/metrics").to_request()).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/plain; version=0.0.4"
        );
        let body = String::from_utf8(test::read_body(resp).await.to_vec()).unwrap();
        assert!(body.lines().any(|l| l == "akort_coord_revocations_total 1"));
    }
}
