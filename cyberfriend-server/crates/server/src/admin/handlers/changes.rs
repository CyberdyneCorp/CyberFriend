//! `GET /api/audit`: the change record, read back.
//!
//! There is no route that edits or removes an entry, and none can be added here: the port has
//! `record` and `recent`, and the table refuses UPDATE and DELETE. Refused attempts are returned
//! beside applied ones: after an incident the question is usually "what did it decline to do".
use std::sync::Arc;

use axum::response::Response;
use cyberfriend_core::admin::audit::{ChangeRecord, DEFAULT_RECENT};
use serde_json::{Value, json};

use super::{
    services::AdminServices,
    support::{isoformat, natural, ok},
};
use crate::admin::{http::Request, routing::Route};

/// So one request cannot ask for the whole history of a long-lived deployment.
pub const MAX_LIMIT: usize = 500;

pub fn routes(services: &Arc<AdminServices>) -> Vec<Route> {
    vec![Route::new(services, &["GET"], "/api/audit", audit)]
}

async fn audit(services: Arc<AdminServices>, request: Request) -> anyhow::Result<Response> {
    let asked = request.query("limit").as_deref().and_then(natural);
    let limit = asked.map_or(DEFAULT_RECENT, |limit| {
        usize::try_from(limit).unwrap_or(MAX_LIMIT).min(MAX_LIMIT)
    });
    let entries = services.changes.recent(limit).await?;
    Ok(ok(&entries.iter().map(view).collect()))
}

fn view(entry: &ChangeRecord) -> Value {
    json!({
        "sequence": entry.sequence,
        "operator": entry.operator,
        // A signed-in person's email beside `oidc:<sub>`; null for a token.
        "operator_display": entry.operator_display,
        "setting": entry.setting,
        "before": entry.before,
        "after": entry.after,
        "kind": entry.kind.as_str(),
        "reason": entry.reason,
        "at": isoformat(entry.recorded_at),
    })
}
