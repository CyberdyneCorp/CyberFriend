//! The retention sweep as it is composed, against the real index and a Langfuse that deletes.
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_adapters::{
    http::{HttpClient, Method, Request},
    tracing::langfuse::APP_TAG,
};
use cyberfriend_core::{ports::tracing::TraceIndex, testing::Shared};
use cyberfriend_postgres::trace_postgres::PostgresTraceIndex;
use cyberfriend_server::composition::{build_trace_retention, build_trace_withdrawal};
use serde_json::{Value, json};

use super::support::{TestDatabase, moment};
use crate::support::{TRACED, Web, reply, settings};

/// Whatever the day of the run: traces without our tag count as ours only from before it existed.
fn now() -> DateTime<Utc> {
    moment("2026-09-25T12:00:00Z")
}

async fn export(db: &TestDatabase, index: &PostgresTraceIndex, id: &str, days: i64) {
    index.record_export(id, &[101], None).await;
    let at = now() - TimeDelta::days(days);
    db.run(format!(
        "UPDATE trace_export SET created_at = '{at}' WHERE trace_id = '{id}'"
    ))
    .await;
}

/// A trace of 120 days ago that Langfuse holds: ours, but for `changes`.
fn held(id: &str, name: &str, changes: Value) -> Value {
    let mut row = json!({
        "id": id,
        "name": name,
        "environment": "production",
        "tags": [APP_TAG],
        "timestamp": (now() - TimeDelta::days(120)).to_rfc3339(),
        "userId": "101",
    });
    let Value::Object(changes) = changes else {
        panic!("not an object: {changes}")
    };
    for (field, value) in changes {
        row[field] = value;
    }
    row
}

fn param(request: &Request, name: &str) -> Option<String> {
    let mut pairs = request.url.query_pairs();
    pairs.find_map(|(key, value)| (key == name).then(|| value.into_owned()))
}

/// Whether a search with these filters lists `row`.
fn is_listed(row: &Value, request: &Request) -> bool {
    let tag = param(request, "tags");
    let name = param(request, "name");
    row["environment"] == param(request, "environment").unwrap()
        && tag.is_none_or(|tag| row["tags"].as_array().unwrap().contains(&json!(tag)))
        && name.is_none_or(|name| row["name"] == name)
}

fn ids(rows: &[Value]) -> Vec<String> {
    let ids = rows
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_owned());
    let mut ids: Vec<_> = ids.collect();
    ids.sort();
    ids
}

/// A Langfuse over `traces`, and the ids it was asked to delete.
fn langfuse(traces: &Arc<Shared<Vec<Value>>>) -> (Arc<dyn HttpClient>, Arc<Shared<Vec<String>>>) {
    let (traces, deleted) = (traces.clone(), Arc::new(Shared::<Vec<String>>::default()));
    let asked = deleted.clone();
    let web = Web::new(move |request| {
        if request.method != Method::DELETE {
            let rows = traces.get().into_iter();
            let rows: Vec<_> = rows.filter(|row| is_listed(row, request)).collect();
            return reply(200, &json!({"data": rows, "meta": {"totalPages": 1}}));
        }
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let goes = body["traceIds"].as_array().unwrap();
        traces.lock().retain(|row| !goes.contains(&row["id"]));
        let goes = goes.iter().map(|id| id.as_str().unwrap().to_owned());
        asked.lock().extend(goes);
        reply(200, &json!({"message": "Traces deleted"}))
    });
    (web, deleted)
}

/// The search that finds what the index never recorded deletes by query, in a project that another
/// application may share.
#[tokio::test]
async fn the_backstop_deletes_an_unindexed_trace_and_nothing_foreign() {
    let db = TestDatabase::new().await;
    let index = PostgresTraceIndex::new(db.pool());
    export(&db, &index, "indexed-old", 91).await;
    export(&db, &index, "indexed-recent", 1).await;
    let traces = Arc::new(Shared::new(vec![
        held("indexed-old", "fixed", json!({})),
        held("unindexed-old", "time", json!({})),
        held("legacy-untagged", "loop", json!({"tags": []})),
        held("foreign-env", "fixed", json!({"environment": "staging"})),
        held("foreign-name", "checkout", json!({})),
        // Names we once used, in our environment: another application's tag, and a user who is no
        // Discord account.
        held("other-app-loop", "loop", json!({"tags": ["app:other"]})),
        held(
            "other-app-fixed",
            "fixed",
            json!({"tags": [], "userId": "checkout-bot"}),
        ),
    ]));
    let (http, deleted) = langfuse(&traces);
    let settings = settings(&TRACED);
    let retention = build_trace_retention(&settings, &db, &http);
    let withdrawal = build_trace_withdrawal(&settings, &db, &http);

    let swept = retention.unwrap().unwrap().sweep(now()).await.unwrap();
    withdrawal.unwrap().unwrap().drain_pending().await.unwrap();

    assert_eq!(swept.expired, 1);
    let mut deleted = deleted.get();
    deleted.sort();
    let expected = ["indexed-old", "legacy-untagged", "unindexed-old"];
    assert_eq!(deleted, expected);
    let left = [
        "foreign-env",
        "foreign-name",
        "other-app-fixed",
        "other-app-loop",
    ];
    assert_eq!(ids(&traces.lock()), left);
    assert!(index.pending_deletions(10).await.unwrap().is_empty());
}
