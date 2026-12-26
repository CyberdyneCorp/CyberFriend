//! MCP credentials: who may query the corpus through the agent's endpoint.
//!
//! **The console cannot mint one**, which is why there is no POST here. A request to mint would name
//! a Discord account, and the credential it returned would read every channel that account can see:
//! an operator would then hold a route to message content. Issuing needs the agent's own environment
//! and a shell on the host.
//!
//! What is left cannot widen anything: reviewing (a label, a person and timestamps, never a
//! credential or its hash) and revoking, per person because that is how the store works.
use std::sync::Arc;

use axum::{http::StatusCode, response::Response};
use cyberfriend_core::{
    admin::audit::applied, app::tokens::TokenRecord, domain::identity::PersonRef,
};
use serde_json::{Value, json};

use super::{
    optouts::person,
    services::AdminServices,
    support::{Refused, acting, changed, isoformat, moment, ok},
};
use crate::{
    admin::{http::Request, routing::Route},
    composition::whole_number,
};

pub fn routes(services: &Arc<AdminServices>) -> Vec<Route> {
    vec![
        Route::new(services, &["GET"], "/api/tokens", list),
        Route::new(services, &["DELETE"], "/api/tokens/{id}", revoke),
    ]
}

async fn list(services: Arc<AdminServices>, _: Request) -> anyhow::Result<Response> {
    let records = services.mcp_tokens.active_tokens().await?;
    Ok(ok(&records.iter().map(view).collect()))
}

async fn revoke(services: Arc<AdminServices>, request: Request) -> anyhow::Result<Response> {
    let operator = acting(&request)?;
    let person = parse_id(request.param("id"))?;
    let records = services.mcp_tokens.active_tokens().await?;
    let before = records.iter().filter(|r| r.person == person).count() as u64;
    let revoked = services.mcp_tokens.revoke(&person).await?;
    if revoked == 0 {
        let detail = format!("{person} holds no live credential");
        return Err(Refused::with_status(StatusCode::NOT_FOUND, detail).into());
    }

    let setting = format!("mcp_token:{person}");
    let was = format!("{before} live credential(s)");
    let left = format!("{} live credential(s)", before.saturating_sub(revoked));
    services
        .record(applied(&operator, &setting, Some(&was), Some(&left)))
        .await?;
    tracing::info!(%person, revoked, operator = operator.name, "admin.mcp_token_revoked");
    let detail = format!("revoked {revoked} credential(s)");
    Ok(changed(&setting, &detail, json!({})))
}

fn view(record: &TokenRecord) -> Value {
    let person = record.person.to_string();
    json!({
        // What a caller deletes by. Revoking is per person, so the person is the id.
        "id": person,
        "person": person,
        "label": record.label,
        "issued_at": isoformat(record.issued_at),
        "revoked_at": moment(record.revoked_at),
    })
}

fn parse_id(raw: &str) -> Result<PersonRef, Refused> {
    let (platform, id) = raw.split_once(':').unwrap_or((raw, ""));
    let id = whole_number(id);
    let id = id.ok_or_else(|| Refused::new("a token id is written platform:account_id"))?;
    person(platform, id)
}
