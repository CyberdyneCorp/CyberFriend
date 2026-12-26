//! Per-person opt-out: who has withdrawn, and withdrawing somebody.
//!
//! Recording an opt-out purges what the person said. The answer says how much of each kind went, in
//! counts, which is the only form of that answer that does not quote what was removed. Opting
//! somebody back in restores nothing, and the answer repeats that.
use std::sync::{Arc, LazyLock};

use axum::response::Response;
use cyberfriend_core::{
    admin::audit::applied, app::optout::OptOutReport, domain::identity::PersonRef,
};
use regex::Regex;
use serde_json::{Value, json};

use super::{
    services::AdminServices,
    support::{Refused, account_id, acting, body_of, changed, isoformat, ok, text_field},
};
use crate::{
    admin::{http::Request, routing::Route},
    composition::whole_number,
};

/// The rule as it is quoted to a caller.
const PLATFORM_RULE: &str = r"\A[a-z][a-z0-9_-]{0,31}\Z";

/// Constrained because recording an opt-out *creates* the person row it keys on: a typo'd platform
/// would create an exclusion nobody can find and leave the real account being ingested.
static PLATFORM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[a-z][a-z0-9_-]{0,31}\z").expect("valid pattern"));

pub fn routes(services: &Arc<AdminServices>) -> Vec<Route> {
    let one = "/api/optouts/{platform}/{id}";
    vec![
        Route::new(services, &["GET"], "/api/optouts", list),
        Route::new(services, &["POST"], "/api/optouts", add),
        Route::new(services, &["DELETE"], one, remove),
    ]
}

async fn list(services: Arc<AdminServices>, _: Request) -> anyhow::Result<Response> {
    let entries = services.optout_directory.opted_out().await?;
    let views = entries
        .iter()
        .map(|e| json!({"person": e.to_string(), "since": isoformat(e.since)}));
    Ok(ok(&views.collect()))
}

async fn add(services: Arc<AdminServices>, mut request: Request) -> anyhow::Result<Response> {
    let operator = acting(&request)?;
    let body = body_of(&mut request).await?;
    let platform = text_field(&body, "platform")?;
    let person = person(&platform, account_id(&body, "platform_user_id")?)?;

    let reason = format!("console:{}", operator.name);
    let report = services.optouts.opt_out(&person, &reason).await?;
    let setting = format!("opt_out:{person}");
    let after = format!("excluded; {} record(s) removed", report.total());
    let before = Some("included in the corpus");
    services
        .record(applied(&operator, &setting, before, Some(&after)))
        .await?;
    tracing::info!(%person, operator = operator.name, "admin.optout_recorded");
    let detail = "the exclusion is enforced in the database, so a backfill cannot re-import what \
                  was just removed";
    Ok(changed(
        &setting,
        detail,
        json!({"removed": removed(&report)}),
    ))
}

async fn remove(services: Arc<AdminServices>, request: Request) -> anyhow::Result<Response> {
    let operator = acting(&request)?;
    let id = whole_number(request.param("id"));
    let id = id.ok_or_else(|| Refused::new("the account id must be numeric"))?;
    let person = person(request.param("platform"), id)?;
    services.optouts.opt_in(&person).await?;
    let setting = format!("opt_out:{person}");
    // An ordinary change, not an escalation: that filter answers "what did somebody grant the
    // agent", and a person's own decision to stop being excluded is not that.
    let change = applied(
        &operator,
        &setting,
        Some("excluded from the corpus"),
        Some("included again from now on"),
    );
    services.record(change).await?;
    tracing::info!(%person, operator = operator.name, "admin.optout_cleared");
    let detail = "future messages are archived again. Nothing purged comes back; only what the \
                  platform still holds and a later backfill re-reads.";
    Ok(changed(&setting, detail, json!({})))
}

pub(super) fn person(platform: &str, user_id: i64) -> Result<PersonRef, Refused> {
    if !PLATFORM.is_match(platform) {
        return Err(Refused::new(format!("platform must match {PLATFORM_RULE}")));
    }
    Ok(PersonRef::new(platform, user_id))
}

fn removed(report: &OptOutReport) -> Value {
    let corpus = &report.corpus;
    json!({
        "windows": corpus.windows,
        "messages": corpus.messages,
        "asks": corpus.asks,
        "reactions": corpus.reactions,
        "mentions": corpus.mentions,
        "decisions": corpus.decisions,
        "documents": report.documents,
        "total": report.total(),
        // Not in the total: scheduled for deletion by ingest, not removed yet.
        "traces_scheduled": report.traces,
    })
}
