//! Usage and cost of traced question runs, and the one route that returns text.
//!
//! `GET /api/usage/summary` returns counts only. `GET /api/usage/people/{id}/questions` returns the
//! questions one person asked and nothing else of the trace, to an admin signed in as a person and
//! never to a token. Each such call is recorded against the viewer, with the viewed person looked up
//! here rather than taken from the request, and *before* the trace store is read.
//!
//! When the trace store cannot be read both answer 503, never stale or partial figures.
use std::sync::Arc;

use axum::{http::StatusCode, response::Response};
use chrono::{TimeDelta, Utc};
use cyberfriend_core::{
    admin::audit::applied,
    app::usage::{
        Grouping, QuestionsView, TOTALS_LABEL, UsageLine, UsageSummary, UsageTotals, page_of,
        platform_id, window_of,
    },
    ports::usage::{TracedQuestion, UsageUnavailable, UsageWindow, ViewedPerson},
};
use serde_json::{Value, json};

use super::{
    services::AdminServices,
    support::{Refused, acting, isoformat, ok},
};
use crate::admin::{
    http::{self, Request, no_store},
    routing::Route,
};

pub const VIEWED_SETTING: &str = "usage.questions_viewed";

pub fn routes(services: &Arc<AdminServices>) -> Vec<Route> {
    let person = "/api/usage/people/{id}/questions";
    vec![
        Route::new(services, &["GET"], "/api/usage/summary", summary),
        Route::new(services, &["GET"], person, questions),
    ]
}

async fn summary(services: Arc<AdminServices>, request: Request) -> anyhow::Result<Response> {
    let window = window(&request)?;
    let group = request.query("group").filter(|group| !group.is_empty());
    let grouping = group.map_or(Some(Grouping::Person), |group| Grouping::parse(&group));
    let grouping =
        grouping.ok_or_else(|| Refused::new("group must be person, feature, model or tool"))?;
    let found = services.usage.summary(&window, grouping).await;
    found
        .map(|found| ok(&summary_json(&found)))
        .or_else(unavailable)
}

async fn questions(services: Arc<AdminServices>, request: Request) -> anyhow::Result<Response> {
    let viewer = acting(&request)?;
    let user_id = platform_id(request.param("id"))
        .ok_or_else(|| Refused::new("id must be a numeric platform account id"))?;
    let window = window(&request)?;
    let page = page_of(request.query("page").as_deref());
    let page = page.map_err(|bad| Refused::new(bad.to_string()))?;
    let person = services.usage.person(user_id).await?;
    let viewed = viewed(user_id, person.as_ref(), &window, page);
    services
        .record(applied(&viewer, VIEWED_SETTING, None, Some(&viewed)))
        .await?;
    let viewer = viewer.name;
    tracing::info!(viewer, person = user_id, "admin.usage_questions_viewed");
    let view = services
        .usage
        .questions(user_id, person, &window, page)
        .await;
    view.map(|view| ok(&questions_json(&view, &window)))
        .or_else(unavailable)
        .map(no_store)
}

fn window(request: &Request) -> Result<UsageWindow, Refused> {
    let (from, to) = (request.query("from"), request.query("to"));
    window_of(from.as_deref(), to.as_deref(), Utc::now().date_naive())
        .map_err(|bad| Refused::new(bad.to_string()))
}

fn unavailable(error: anyhow::Error) -> anyhow::Result<Response> {
    error.downcast::<UsageUnavailable>()?;
    let body = json!({"error": "usage unavailable"});
    Ok(http::json(StatusCode::SERVICE_UNAVAILABLE, &body))
}

/// The window's first and last day.
fn bounds(window: &UsageWindow) -> (String, String) {
    let last = window.end - TimeDelta::days(1);
    (
        window.start.date_naive().to_string(),
        last.date_naive().to_string(),
    )
}

fn viewed(user_id: &str, person: Option<&ViewedPerson>, window: &UsageWindow, page: i64) -> String {
    let who = person.map_or("no person on record".to_owned(), |person| {
        let name = match person.display_name.as_str() {
            "" => "no name",
            name => name,
        };
        format!("person {} ({name})", person.person_id)
    });
    let (from, to) = bounds(window);
    format!("{who}, platform id {user_id}, {from}..{to}, page {page}")
}

/// Dollars to six decimals.
fn rounded(cost: f64) -> f64 {
    format!("{cost:.6}").parse().unwrap_or(cost)
}

/// The total cost, which is a whole 0 when no model was called.
fn total_cost(totals: &UsageTotals) -> Value {
    if totals.cost == 0.0 && totals.input_tokens == 0 && totals.output_tokens == 0 {
        return json!(0);
    }
    json!(rounded(totals.cost))
}

fn summary_json(found: &UsageSummary) -> Value {
    let (from, to) = bounds(&found.window);
    let totals = &found.totals;
    json!({
        "from": from,
        "to": to,
        "group": found.grouping.as_str(),
        "label": TOTALS_LABEL,
        "retention_days": found.retention_days,
        "rows": found.lines.iter().map(line_json).collect::<Value>(),
        "totals": {
            "questions": totals.questions,
            "input_tokens": totals.input_tokens,
            "output_tokens": totals.output_tokens,
            "cost": total_cost(totals),
            "tool_calls": totals.tool_calls,
            "voice_seconds": totals.voice_seconds,
        },
    })
}

fn line_json(line: &UsageLine) -> Value {
    json!({
        "key": line.key,
        "name": line.name,
        "questions": line.questions,
        "input_tokens": line.input_tokens,
        "output_tokens": line.output_tokens,
        "cost": line.cost.map(rounded),
        "tool_calls": line.tool_calls,
        "tools": line.tools,
        "voice_seconds": line.voice_seconds,
    })
}

fn questions_json(view: &QuestionsView, window: &UsageWindow) -> Value {
    let (from, to) = bounds(window);
    let person = view.person.as_ref();
    let name = person.map(|p| &p.display_name).filter(|n| !n.is_empty());
    json!({
        "from": from,
        "to": to,
        "person": {
            "platform_user_id": view.user_id,
            "person_id": person.map(|p| p.person_id),
            "name": name,
        },
        "page": view.page,
        "total_pages": view.total_pages,
        "hidden_before_notice": view.hidden_before_notice,
        "questions": view.questions.iter().map(question_json).collect::<Value>(),
    })
}

/// The asker's own words and metadata, nothing else of the trace.
fn question_json(question: &TracedQuestion) -> Value {
    json!({
        "timestamp": isoformat(question.timestamp),
        "feature": question.feature,
        "tools": question.tools,
        "question": question.question,
        "input_tokens": question.input_tokens,
        "output_tokens": question.output_tokens,
        "cost": question.cost,
    })
}
