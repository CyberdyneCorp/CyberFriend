//! Old traces are deleted, and only ours.
//!
//! Self-hosted Langfuse has no retention, so ingest sweeps: the index marks what it exported before
//! the cutoff, and a search marks what the index never recorded. The search is the dangerous half: it
//! deletes by query in a project another application may share, so every row is checked again for our
//! environment, our names and the cutoff, whatever the server claims to filter.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, TimeDelta, TimeZone, Utc};
use cyberfriend_adapters::{
    http::{HttpError, Request, Response},
    tracing::langfuse::{APP_TAG, LEGACY_UNTIL, LangfuseTraceDeleter, LangfuseTraceFinder},
};
use cyberfriend_core::{
    app::reasoning::tracing::{RetentionSweep, TraceRetention, TraceWithdrawal},
    ports::tracing::{ExpiredTraceFinder, TraceFinder},
    testing::{Shared, traces::FakeTraceIndex},
};
use serde_json::{Value, json};

use super::support::{FakeServer, page, project};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 25, 12, 0, 0).unwrap()
}

fn cutoff() -> DateTime<Utc> {
    now() - TimeDelta::days(90)
}

/// After the tag shipped, so a cutoff past `LEGACY_UNTIL` can be tested.
fn late_cutoff() -> DateTime<Utc> {
    *LEGACY_UNTIL + TimeDelta::days(60)
}

fn stamp(moment: DateTime<Utc>) -> String {
    moment.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

/// An old row of ours but for `changes`.
fn row(id: &str, name: &str, changes: Value) -> Value {
    let mut row = json!({
        "id": id,
        "name": name,
        "environment": "production",
        "tags": [],
        "timestamp": stamp(cutoff() - TimeDelta::days(1)),
        "userId": "4242",
    });
    let Value::Object(changes) = changes else {
        panic!("not an object: {changes}")
    };
    for (field, value) in changes {
        row[field] = value;
    }
    row
}

/// What is found before `cutoff` in a Langfuse that ignores every filter and lists all it holds.
async fn found_before(cutoff: DateTime<Utc>, rows: Vec<Value>) -> Vec<String> {
    let finder = LangfuseTraceFinder::new(project(FakeServer::answering(&page(&rows, 1))));
    let mut found = finder.find_traces_before(cutoff).await.unwrap();
    found.sort();
    found
}

// --- the Langfuse backstop -----------------------------------------------

#[tokio::test]
async fn the_backstop_returns_only_our_old_traces() {
    let ours = || json!({"tags": [APP_TAG]});
    let recent = stamp(cutoff() + TimeDelta::days(1));
    let found = found_before(
        cutoff(),
        vec![
            row("tagged-feature", "time", ours()),
            row("legacy-untagged", "loop", json!({})),
            row(
                "foreign-env",
                "fixed",
                json!({"environment": "staging", "tags": [APP_TAG]}),
            ),
            row("foreign-name", "checkout", ours()),
            // A feature id is a generic word: without our tag it is not ours.
            row("untagged-feature", "time", json!({})),
            row(
                "recent",
                "fixed",
                json!({"tags": [APP_TAG], "timestamp": recent}),
            ),
            row("no-timestamp", "fixed", json!({"timestamp": ""})),
        ],
    );
    assert_eq!(found.await, ["legacy-untagged", "tagged-feature"]);
}

/// The queries sent for traces before `cutoff`: what each asks for, and until when.
async fn queries(cutoff: DateTime<Utc>, environment: &str) -> Vec<(String, String)> {
    let server = FakeServer::answering(&page(&[], 1));
    let project = project(server.clone()).with_environment(environment);
    let finder = LangfuseTraceFinder::new(project);
    finder.find_traces_before(cutoff).await.unwrap();
    let requests = server.requests.get();
    let read = |request: &Request| {
        assert_eq!(request.param("environment").unwrap(), environment);
        let asked = request.param("tags").or_else(|| request.param("name"));
        (asked.unwrap(), request.param("toTimestamp").unwrap())
    };
    requests.iter().map(read).collect()
}

fn asks(asked: &str, until: impl Into<String>) -> (String, String) {
    (asked.into(), until.into())
}

#[tokio::test]
async fn the_backstop_asks_for_our_environment_tag_and_legacy_names() {
    let expected = [APP_TAG, "fixed", "loop"].map(|asked| asks(asked, "2026-06-27T12:00:00Z"));
    assert_eq!(queries(cutoff(), "staging").await, expected);
}

/// `fixed` and `loop` are generic names, and the sweep has no asker to narrow by: an untagged one is
/// ours only from before the tag, naming a Discord user, and never under another application's tag.
#[tokio::test]
async fn another_apps_legacy_named_traces_in_our_environment_survive() {
    let before = stamp(*LEGACY_UNTIL - TimeDelta::days(30));
    let after = stamp(*LEGACY_UNTIL + TimeDelta::days(30));
    let found = found_before(
        late_cutoff(),
        vec![
            row("ours-legacy", "loop", json!({"timestamp": before})),
            row(
                "ours-tagged-loop",
                "loop",
                json!({"tags": [APP_TAG], "timestamp": after}),
            ),
            row(
                "other-app-loop",
                "loop",
                json!({"tags": ["app:other"], "timestamp": before}),
            ),
            row(
                "other-app-fixed-after-tag",
                "fixed",
                json!({"timestamp": after}),
            ),
            row(
                "other-app-fixed-no-user",
                "fixed",
                json!({"timestamp": before, "userId": ""}),
            ),
            row(
                "other-app-fixed-named-user",
                "fixed",
                json!({"timestamp": before, "userId": "alice@example.com"}),
            ),
        ],
    );
    assert_eq!(found.await, ["ours-legacy", "ours-tagged-loop"]);
}

#[tokio::test]
async fn the_legacy_name_queries_stop_at_the_tag() {
    let expected = [
        asks(APP_TAG, stamp(late_cutoff())),
        asks("fixed", stamp(*LEGACY_UNTIL)),
        asks("loop", stamp(*LEGACY_UNTIL)),
    ];
    assert_eq!(queries(late_cutoff(), "production").await, expected);
}

#[tokio::test]
async fn the_opt_out_search_skips_another_apps_legacy_named_trace() {
    let rows = [
        row("ours", "fixed", json!({})),
        row("other-app", "fixed", json!({"tags": ["app:other"]})),
    ];
    let finder = LangfuseTraceFinder::new(project(FakeServer::answering(&page(&rows, 1))));
    assert_eq!(finder.find_traces_by_user(4242).await.unwrap(), ["ours"]);
}

#[tokio::test]
async fn the_backstop_reads_every_page() {
    let paged = |request: &Request| -> Result<Response, HttpError> {
        if request.param("tags").as_deref() != Some(APP_TAG) {
            return Ok(Response::json(200, &page(&[], 0)));
        }
        let id = format!("t{}", request.param("page").unwrap());
        let row = row(&id, "fixed", json!({"tags": [APP_TAG]}));
        Ok(Response::json(200, &page(&[row], 2)))
    };
    let finder = LangfuseTraceFinder::new(project(Arc::new(paged)));
    let found = finder.find_traces_before(cutoff()).await.unwrap();
    assert_eq!(found, ["t1", "t2"]);
}

/// An empty list would read as "nothing old".
#[tokio::test]
async fn an_unreadable_langfuse_is_none_not_nothing() {
    let server = FakeServer::trying([Ok(Response::new(500, ""))]);
    let finder = LangfuseTraceFinder::new(project(server));
    assert_eq!(finder.find_traces_before(cutoff()).await, None);
}

// --- the sweep ---------------------------------------------------------------

struct FakeFinder {
    found: Option<Vec<String>>,
    cutoffs: Shared<Vec<DateTime<Utc>>>,
}

#[async_trait]
impl ExpiredTraceFinder for FakeFinder {
    async fn find_traces_before(&self, cutoff: DateTime<Utc>) -> Option<Vec<String>> {
        self.cutoffs.lock().push(cutoff);
        self.found.clone()
    }
}

/// One sweep over an index that expires `expired` and a search that finds `found`.
async fn swept(
    expired: &[&str],
    found: Option<&str>,
) -> (RetentionSweep, Arc<FakeTraceIndex>, Arc<FakeFinder>) {
    let index = Arc::new(FakeTraceIndex {
        expired: expired.iter().map(|&id| id.into()).collect(),
        ..FakeTraceIndex::default()
    });
    let finder = Arc::new(FakeFinder {
        found: found.map(|id| vec![id.into()]),
        cutoffs: Shared::default(),
    });
    let retention = TraceRetention::new(index.clone(), finder.clone(), TimeDelta::days(90));
    (retention.sweep(now()).await.unwrap(), index, finder)
}

#[tokio::test]
async fn the_sweep_marks_indexed_and_found_traces_before_the_cutoff() {
    let (sweep, index, finder) = swept(&["a", "b"], Some("c")).await;
    let expected = RetentionSweep {
        expired: 2,
        found: Some(1),
    };
    assert_eq!(sweep, expected);
    assert_eq!(index.cutoffs.get(), [cutoff()]);
    assert_eq!(finder.cutoffs.get(), [cutoff()]);
    assert_eq!(index.recorded_expired.get(), [["c"]]);
}

#[tokio::test]
async fn an_unreadable_langfuse_still_expires_the_index() {
    let (sweep, index, _) = swept(&["a"], None).await;
    let expected = RetentionSweep {
        expired: 1,
        found: None,
    };
    assert_eq!(sweep, expected);
    assert!(index.recorded_expired.lock().is_empty());
}

// --- draining the shared deletion queue --------------------------------------

fn queue(pending: impl IntoIterator<Item = String>) -> Arc<FakeTraceIndex> {
    Arc::new(FakeTraceIndex {
        requested: Shared::new(pending.into_iter().collect()),
        ..FakeTraceIndex::default()
    })
}

/// A backlog far larger than one batch must not hold back an opt-out marked after it.
#[tokio::test]
async fn an_opt_out_behind_a_retention_backlog_is_deleted_in_the_same_pass() {
    let server = FakeServer::answering(&json!({}));
    let backlog = (0..250).map(|n| format!("expired-{n:04}"));
    let index = queue(backlog.chain(["opted-out".into()]));
    let deleter = LangfuseTraceDeleter::new(project(server.clone()));
    let withdrawal = TraceWithdrawal::new(index.clone(), Arc::new(deleter), None);
    assert_eq!(withdrawal.drain_pending().await.unwrap(), 251);
    assert!(index.pending().is_empty());
    let last = server.bodies().pop().unwrap();
    let last = last["traceIds"].as_array().unwrap().last().cloned();
    assert_eq!(last, Some(json!("opted-out")));
}

#[tokio::test]
async fn a_refused_deletion_stops_the_drain() {
    let index = queue(["a", "b", "c"].map(String::from));
    let server = FakeServer::trying([Ok(Response::new(503, ""))]);
    let deleter = LangfuseTraceDeleter::new(project(server.clone()));
    let withdrawal = TraceWithdrawal::new(index.clone(), Arc::new(deleter), None);
    assert_eq!(withdrawal.drain_in_batches(1).await.unwrap(), 0);
    assert_eq!(index.pending(), ["a", "b", "c"]);
    assert_eq!(server.calls(), 1);
}
