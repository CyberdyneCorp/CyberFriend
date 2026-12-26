use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use cyberfriend_server::health::{HealthReport, HealthState, ReadinessCheck, build_app};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn ask(state: HealthState, readiness: Option<ReadinessCheck>, path: &str) -> (u16, Value) {
    let request = Request::get(path).body(Body::empty()).unwrap();
    let response = build_app(state, readiness).oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

fn connected(gateway_connected: bool) -> HealthState {
    HealthState::new(HealthReport {
        gateway_connected,
        ..Default::default()
    })
}

/// Liveness must not depend on dependencies, or a blip restart-loops us.
#[tokio::test]
async fn health_is_ok_even_when_gateway_is_down() {
    let (status, body) = ask(connected(false), None, "/health").await;
    assert_eq!(status, 200);
    let expected = json!({
        "status": "ok", "gateway_connected": false, "backfill_lag_seconds": null,
        "embedding_backlog": null, "last_message_ingested_at": null,
    });
    assert_eq!(body, expected);
}

#[tokio::test]
async fn ready_reports_503_when_gateway_disconnected() {
    let (status, body) = ask(connected(false), None, "/ready").await;
    assert_eq!((status, &body["status"]), (503, &json!("not_ready")));
}

#[tokio::test]
async fn ready_reports_200_when_connected() {
    let (status, body) = ask(connected(true), None, "/ready").await;
    assert_eq!((status, &body["status"]), (200, &json!("ready")));
}

#[tokio::test]
async fn health_exposes_silent_failure_signals() {
    let state = connected(true);
    state.update(|report| {
        report.backfill_lag_seconds = Some(12.5);
        report.embedding_backlog = Some(40);
    });
    state.detail("indexing_scope", json!({"channels": 3}));
    let (_, body) = ask(state, None, "/health").await;
    assert_eq!(body["backfill_lag_seconds"], 12.5);
    assert_eq!(body["embedding_backlog"], 40);
    assert_eq!(body["indexing_scope"], json!({"channels": 3}));
}

/// The check decides, and what it reports is in the same answer.
#[tokio::test]
async fn a_readiness_check_replaces_the_gateway() {
    for (reachable, expected) in [(true, 200), (false, 503)] {
        let state = connected(!reachable);
        let reported = state.clone();
        let check: ReadinessCheck = Arc::new(move || {
            reported.detail("database_reachable", json!(reachable));
            Box::pin(std::future::ready(reachable))
        });
        let (status, body) = ask(state, Some(check), "/ready").await;
        assert_eq!(status, expected);
        assert_eq!(body["database_reachable"], reachable);
    }
}
