//! Feature requests: reading what people suggested, and triaging it.
//!
//! The list carries each person's display name and never their platform id: the team reads a
//! suggestion, it does not contact its author from here. A triage is admin only, and every field it
//! changed is written to the change record: the status and the duplicate link with their values, the
//! note only as set or cleared, because it is free text.
use std::sync::Arc;

use axum::{http::StatusCode, response::Response};
use chrono::Utc;
use cyberfriend_core::{
    admin::audit::applied,
    ports::feature_requests::{
        MAX_NOTE_CHARS, RequestStatus, TriageChange, TriageEntry, TriageRefusal,
    },
    pytext,
};
use serde_json::{Value, json};

use super::{
    services::AdminServices,
    support::{Body, Refused, acting, body_of, changed, isoformat, natural, ok, path_int},
};
use crate::admin::{auth::Actor, http::Request, routing::Route};

pub const PAGE_SIZE: usize = 50;

/// Everything a PATCH may name. The text is the person's and is not editable.
const FIELDS: [&str; 3] = ["admin_note", "duplicate_of", "status"];

pub fn routes(services: &Arc<AdminServices>) -> Vec<Route> {
    let one = "/api/feature-requests/{id}";
    vec![
        Route::new(services, &["GET"], "/api/feature-requests", list),
        Route::new(services, &["PATCH"], one, triage),
    ]
}

async fn list(services: Arc<AdminServices>, request: Request) -> anyhow::Result<Response> {
    let status = request.query("status");
    let status = status.as_deref().map(pytext::strip);
    let status = status.filter(|s| !s.is_empty()).map(status_named);
    let page = request.query("page").as_deref().and_then(natural);
    let page = page.unwrap_or(1).max(1);
    let offset = usize::try_from(page - 1)?.saturating_mul(PAGE_SIZE);
    let found = services
        .feature_requests
        .triage_page(status.transpose()?, offset, PAGE_SIZE)
        .await?;
    Ok(ok(&json!({
        "items": found.entries.iter().map(view).collect::<Value>(),
        "total": found.total,
        "page": page,
        "page_size": PAGE_SIZE,
    })))
}

async fn triage(services: Arc<AdminServices>, mut request: Request) -> anyhow::Result<Response> {
    let operator = acting(&request)?;
    let request_id = path_int(&request, "id")?;
    let change = change(&body_of(&mut request).await?, request_id)?;
    let triage = services
        .feature_requests
        .triage(request_id, &change, &operator.name, Utc::now());
    let triaged = triage.await?.map_err(|refusal| match refusal {
        TriageRefusal::UnknownDuplicate => {
            Refused::new("duplicate_of names a suggestion that does not exist")
        }
        TriageRefusal::NotFound => {
            Refused::with_status(StatusCode::NOT_FOUND, "no such suggestion")
        }
    })?;
    record(&services, &operator, &triaged.before, &triaged.after).await?;
    let operator = operator.name;
    tracing::info!(request_id, operator, "admin.feature_request_triaged");
    let after = view(&triaged.after);
    let what = format!("feature_request.{request_id}");
    Ok(changed(&what, "", json!({"request": after})))
}

fn view(entry: &TriageEntry) -> Value {
    json!({
        "id": entry.id,
        "text": entry.text,
        "language": entry.language,
        "status": entry.status.as_str(),
        "admin_note": entry.admin_note,
        "duplicate_of": entry.duplicate_of,
        "source_kind": entry.source_kind.as_str(),
        "person": entry.person_name,
        "same_text_elsewhere": entry.same_text_elsewhere,
        "created_at": isoformat(entry.created_at),
        "updated_at": isoformat(entry.updated_at),
        "updated_by": entry.updated_by,
    })
}

fn status_named(text: &str) -> Result<RequestStatus, Refused> {
    RequestStatus::parse(text).ok_or_else(|| {
        let known = RequestStatus::ALL.map(RequestStatus::as_str).join(", ");
        Refused::new(format!("status must be one of: {known}"))
    })
}

fn change(body: &Body, request_id: i64) -> Result<TriageChange, Refused> {
    if body.keys().any(|key| !FIELDS.contains(&key.as_str())) {
        let fields = FIELDS.join(", ");
        return Err(Refused::new(format!("only {fields} can be changed")));
    }
    if body.is_empty() {
        return Err(Refused::new("nothing to change"));
    }
    let status = body.get("status");
    let status = status.map(|status| status_named(status.as_str().unwrap_or_default()));
    let note = body.get("admin_note").map(note);
    let duplicate = body.get("duplicate_of").map(|d| duplicate(d, request_id));
    Ok(TriageChange {
        status: status.transpose()?,
        admin_note: note.transpose()?,
        duplicate_of: duplicate.transpose()?,
    })
}

fn note(raw: &Value) -> Result<Option<String>, Refused> {
    let note = match raw {
        Value::Null => return Ok(None),
        Value::String(note) => pytext::strip(note),
        _ => return Err(Refused::new("admin_note must be a string or null")),
    };
    if pytext::len(note) > MAX_NOTE_CHARS {
        let rule = format!("admin_note is limited to {MAX_NOTE_CHARS} characters");
        return Err(Refused::new(rule));
    }
    Ok((!note.is_empty()).then(|| note.to_owned()))
}

fn duplicate(raw: &Value, request_id: i64) -> Result<Option<i64>, Refused> {
    let target = match raw {
        Value::Null => return Ok(None),
        Value::Number(number) => number.as_i64().filter(|n| *n >= 0),
        Value::String(text) => natural(text),
        _ => None,
    };
    match target {
        Some(target) if target == request_id => {
            Err(Refused::new("a suggestion cannot be a duplicate of itself"))
        }
        Some(target) => Ok(Some(target)),
        None => Err(Refused::new(
            "duplicate_of must be a suggestion number or null",
        )),
    }
}

/// One entry per field that changed. The note's text is never recorded.
async fn record(
    services: &AdminServices,
    operator: &Actor,
    before: &TriageEntry,
    after: &TriageEntry,
) -> anyhow::Result<()> {
    let presence = |entry: &TriageEntry| {
        let set = entry.admin_note.as_ref().is_some_and(|n| !n.is_empty());
        Some(if set { "set" } else { "empty" }.to_owned())
    };
    let link = |entry: &TriageEntry| entry.duplicate_of.map(|id| format!("#{id}"));
    let status = |entry: &TriageEntry| Some(entry.status.as_str().to_owned());
    let fields = [
        (
            "status",
            before.status != after.status,
            status(before),
            status(after),
        ),
        (
            "duplicate_of",
            before.duplicate_of != after.duplicate_of,
            link(before),
            link(after),
        ),
        (
            "admin_note",
            before.admin_note != after.admin_note,
            presence(before),
            presence(after),
        ),
    ];
    for (field, moved, was, is) in fields {
        if moved {
            let setting = format!("feature_request.{}.{field}", after.id);
            let change = applied(operator, &setting, was.as_deref(), is.as_deref());
            services.record(change).await?;
        }
    }
    Ok(())
}
