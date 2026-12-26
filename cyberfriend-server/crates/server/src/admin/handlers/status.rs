//! `GET /api/status`: is the agent doing its work, and how far behind is it.
//!
//! The numbers an operator needs are the ones that fail quietly: the newest message archived, the
//! embedding backlog, and the channels still waiting for a window rebuild. None of it is content.
use std::sync::Arc;

use axum::response::Response;
use cyberfriend_core::{
    app::configuration::{INDEXED_CHANNEL_IDS, REFRESH_INTERVAL},
    ports::configuration::SettingSource,
};
use serde_json::{Value, json};

use super::{
    queries::IngestionProgress,
    services::AdminServices,
    support::{moment, ok},
};
use crate::admin::{http::Request, routing::Route};

pub fn routes(services: &Arc<AdminServices>) -> Vec<Route> {
    vec![Route::new(services, &["GET"], "/api/status", status)]
}

async fn status(services: Arc<AdminServices>, _: Request) -> anyhow::Result<Response> {
    let snapshot = services.status.snapshot().await;
    let reachable = snapshot.database_reachable;
    // 200 either way: this reports a failure, it is not one. A 503 would make an orchestrator
    // restart the console for correctly saying the database is down.
    Ok(ok(&json!({
        "status": if reachable { "ok" } else { "unavailable" },
        "database_reachable": reachable,
        "ingestion": snapshot.ingestion.as_ref().map(ingestion),
        "embedding_backlog": snapshot.embedding_backlog,
        "indexed_channels": snapshot.indexed_channels,
        "configuration": configuration(&services),
    })))
}

fn ingestion(progress: &IngestionProgress) -> Value {
    json!({
        "messages": progress.messages,
        "windows": progress.windows,
        "newest_message_at": moment(progress.newest_message_at),
        "channels_with_cursor": progress.channels_with_cursor,
        "channels_backfilled": progress.channels_backfilled,
        "channels_pending_rebuild": progress.channels_pending_rebuild,
    })
}

/// How much of the configuration in force came from the database. It answers "has anything picked my
/// edit up", and the refresh interval is the honest bound on how long that takes.
fn configuration(services: &AdminServices) -> Value {
    let current = services.configuration.current();
    let settings = current.explain();
    let stored = settings
        .iter()
        .filter(|view| view.resolved.source == SettingSource::Database);
    json!({
        "settings_from_database": stored.count(),
        "settings_total": settings.len(),
        "refresh_interval_seconds": REFRESH_INTERVAL.as_secs_f64(),
        "channels_in_scope": current.get(&INDEXED_CHANNEL_IDS).len(),
    })
}
