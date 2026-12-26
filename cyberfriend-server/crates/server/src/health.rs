//! Health reporting.
//!
//! Health checks are HTTP, and the Discord gateway client would otherwise expose no port at all.
//! Beyond liveness this reports what fails *silently*: a gateway that disconnected and never
//! reconnected, a backfill that stalled, an embedding backlog that grows faster than it drains. A
//! process that is up while doing none of its work is the failure mode worth catching.
use std::{
    net::Ipv4Addr,
    pin::Pin,
    sync::{Arc, PoisonError, RwLock},
};

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use serde_json::{Map, Value, json};
use tokio::{net::TcpListener, task::JoinHandle};

/// What the running components last reported about themselves.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HealthReport {
    pub gateway_connected: bool,
    pub backfill_lag_seconds: Option<f64>,
    pub embedding_backlog: Option<i64>,
    pub last_message_ingested_at: Option<f64>,
    /// Anything else a component reports, under its own name.
    pub details: Map<String, Value>,
}

impl HealthReport {
    pub fn to_json(&self) -> Map<String, Value> {
        let mut report = Map::new();
        report.insert("gateway_connected".into(), json!(self.gateway_connected));
        report.insert(
            "backfill_lag_seconds".into(),
            json!(self.backfill_lag_seconds),
        );
        report.insert("embedding_backlog".into(), json!(self.embedding_backlog));
        report.insert(
            "last_message_ingested_at".into(),
            json!(self.last_message_ingested_at),
        );
        report.extend(self.details.clone());
        report
    }
}

/// The report, shared between the components that update it and the server that shows it.
#[derive(Clone, Debug, Default)]
pub struct HealthState(Arc<RwLock<HealthReport>>);

impl HealthState {
    pub fn new(report: HealthReport) -> Self {
        Self(Arc::new(RwLock::new(report)))
    }

    pub fn update(&self, change: impl FnOnce(&mut HealthReport)) {
        change(&mut self.0.write().unwrap_or_else(PoisonError::into_inner));
    }

    pub fn detail(&self, name: &str, value: Value) {
        self.update(|report| {
            report.details.insert(name.to_owned(), value);
        });
    }

    pub fn report(&self) -> HealthReport {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Whether the process can do its job right now.
pub type ReadinessCheck = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// Without a check, a process is ready while its gateway is connected.
pub fn build_app(state: HealthState, readiness: Option<ReadinessCheck>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .with_state((state, readiness))
}

type Served = State<(HealthState, Option<ReadinessCheck>)>;

/// Liveness: the process is running and serving. Deliberately cheap and free of dependencies, so a
/// database blip cannot cause a restart loop.
async fn health(State((state, _)): Served) -> Json<Value> {
    Json(answer("ok", &state))
}

async fn ready(State((state, readiness)): Served) -> (StatusCode, Json<Value>) {
    let ready = match readiness {
        Some(check) => check().await,
        None => state.report().gateway_connected,
    };
    if ready {
        (StatusCode::OK, Json(answer("ready", &state)))
    } else {
        let body = answer("not_ready", &state);
        (StatusCode::SERVICE_UNAVAILABLE, Json(body))
    }
}

fn answer(status: &str, state: &HealthState) -> Value {
    let mut body = Map::from_iter([("status".to_owned(), json!(status))]);
    body.extend(state.report().to_json());
    Value::Object(body)
}

pub async fn serve(app: Router, port: u16) -> std::io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await?;
    axum::serve(listener, app).await
}

/// Runs the health server alongside the component it reports on.
pub fn spawn(
    state: HealthState,
    port: u16,
    readiness: Option<ReadinessCheck>,
) -> JoinHandle<std::io::Result<()>> {
    tokio::spawn(serve(build_app(state, readiness), port))
}
