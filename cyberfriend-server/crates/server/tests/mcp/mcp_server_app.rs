//! The served application: what is exposed, and what is open.
//!
//! Every route that can reach message content sits behind the credential, and every route an
//! orchestrator probes does not.
use std::sync::Arc;

use async_trait::async_trait;
use axum::{Router, http::StatusCode};
use cyberfriend_core::{
    app::tokens::InMemoryTokenStore,
    domain::{
        identity::{ChannelRef, Viewer},
        messages::Message,
        search::{PersonCandidate, SearchHit, SearchQuery},
    },
    ports::store::SearchBackend,
    testing::acl_resolver::FakeAcl,
};
use cyberfriend_server::{
    health::{HealthReport, HealthState},
    mcp::{
        auth::Authenticator,
        server::{Served, build_app},
    },
};
use serde_json::json;

use crate::support::{Client, GUILD, get};

struct EmptySearch;

#[async_trait]
impl SearchBackend for EmptySearch {
    async fn search(&self, _: &Viewer, _: &SearchQuery) -> anyhow::Result<Vec<SearchHit>> {
        Ok(Vec::new())
    }

    async fn thread_context(&self, _: &Viewer, _: i64, _: usize) -> anyhow::Result<Vec<Message>> {
        Ok(Vec::new())
    }

    async fn list_channels(&self, _: &Viewer) -> anyhow::Result<Vec<ChannelRef>> {
        Ok(Vec::new())
    }

    async fn people_named(
        &self,
        _: &Viewer,
        _: &str,
        _: usize,
    ) -> anyhow::Result<Vec<PersonCandidate>> {
        Ok(Vec::new())
    }
}

fn served() -> Served {
    let tokens = Arc::new(InMemoryTokenStore::default());
    let authenticator = Authenticator::new(tokens, Arc::new(FakeAcl::default()));
    Served::new(Arc::new(EmptySearch), authenticator, GUILD)
}

fn build(ready: bool) -> Router {
    build_app(Served {
        readiness: Arc::new(move || Box::pin(std::future::ready(ready))),
        ..served()
    })
}

/// A fourth route is a fourth thing to get the credential check right on.
#[tokio::test]
async fn the_application_exposes_only_three_routes() {
    let app = build(true);
    assert_eq!(get(&app, "/health", &[]).await.status, StatusCode::OK);
    assert_eq!(get(&app, "/ready", &[]).await.status, StatusCode::OK);
    let answer = get(&app, "/mcp", &[]).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    for path in ["/", "/docs", "/metrics", "/sse", "/messages", "/tools"] {
        let answer = get(&app, path, &[]).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn the_tool_endpoint_is_refused_without_a_credential() {
    let app = build(true);
    let answer = Client::anonymous(&app).post("tools/list", json!({})).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    let challenge = answer.headers["www-authenticate"].to_str().unwrap();
    assert!(challenge.starts_with("Bearer"));
}

/// A database that hiccups must not restart the service in a loop.
#[tokio::test]
async fn health_is_open_and_dependency_free() {
    let answer = get(&build(false), "/health", &[]).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.json()["status"], "ok");
}

#[tokio::test]
async fn readiness_reports_ready() {
    let answer = get(&build(true), "/ready", &[]).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.json()["status"], "ready");
}

/// So that an orchestrator sends no traffic to a server that would answer with silence.
#[tokio::test]
async fn readiness_reports_503_when_a_dependency_is_missing() {
    let answer = get(&build(false), "/ready", &[]).await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.json()["status"], "not_ready");
}

#[tokio::test]
async fn health_surfaces_the_silent_failure_signals() {
    let state = HealthState::new(HealthReport {
        gateway_connected: true,
        backfill_lag_seconds: Some(9.0),
        embedding_backlog: Some(17),
        ..HealthReport::default()
    });
    let app = build_app(Served { state, ..served() });
    let body = get(&app, "/health", &[]).await.json();
    assert_eq!(body["gateway_connected"], true);
    assert_eq!(body["backfill_lag_seconds"], 9.0);
    assert_eq!(body["embedding_backlog"], 17);
}
