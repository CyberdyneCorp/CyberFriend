//! The Langfuse exporter, deleter and search: what each costs when Langfuse misbehaves.
//!
//! Who is traced, and what a deletion does to the index, is tested in the core file of this name.
use std::{sync::Arc, time::Duration};

use cyberfriend_adapters::{
    http::{HttpError, Request, Response},
    tracing::langfuse::{LangfuseTraceDeleter, LangfuseTraceFinder, LangfuseTracer},
};
use cyberfriend_core::{
    app::reasoning::{contract::RunTracer, tracing::TraceWithdrawal},
    domain::identity::PersonRef,
    ports::tracing::{TraceDeleter, TraceFinder},
    testing::{
        reasoning::asker,
        traces::{FakeTraceIndex, run_trace},
    },
};
use serde_json::{Value, json};
use tokio::time::Instant;

use super::support::{FakeServer, Hanging, SECRET_KEY, accepting, capture_logs, page, project};

fn refused() -> HttpError {
    HttpError::Connection("refused".into())
}

fn unreachable() -> Arc<FakeServer> {
    FakeServer::trying([Err(refused())])
}

fn rejecting(status: u16) -> Arc<FakeServer> {
    let body = json!({"message": "Invalid request data"});
    FakeServer::trying([Ok(Response::json(status, &body))])
}

/// Exporting never fails, and a trace nobody stored is not indexed.
async fn is_swallowed(server: Arc<FakeServer>) {
    let index = Arc::new(FakeTraceIndex::default());
    let tracer = LangfuseTracer::new(project(server)).with_index(index.clone());
    tracer.trace(&run_trace(asker())).await.unwrap();
    assert!(index.askers.lock().is_empty());
}

#[tokio::test]
async fn the_langfuse_adapter_swallows_an_unreachable_destination() {
    is_swallowed(unreachable()).await;
}

#[tokio::test]
async fn the_langfuse_adapter_swallows_a_rejected_export() {
    is_swallowed(rejecting(401)).await;
}

#[tokio::test(start_paused = true)]
async fn a_slow_destination_is_abandoned_at_the_timeout() {
    let limit = Duration::from_millis(50);
    let project = project(Arc::new(Hanging)).with_timeout(limit);
    let started = Instant::now();
    let tracer = LangfuseTracer::new(project);
    tracer.trace(&run_trace(asker())).await.unwrap();
    assert!(started.elapsed() < Duration::from_millis(100));
}

/// Neither key is in what is logged or printed, whatever goes wrong.
#[tokio::test]
async fn the_keys_are_in_no_log_or_debug_output() {
    let logs = capture_logs();
    let project = project(rejecting(401));
    let tracer = LangfuseTracer::new(project.clone());
    let deleter = LangfuseTraceDeleter::new(project.clone());
    let finder = LangfuseTraceFinder::new(project.clone());
    tracer.trace(&run_trace(asker())).await.unwrap();
    deleter.delete_traces(&["a".into()]).await;
    finder.find_traces_by_user(7).await;
    let logged = logs.text();
    for event in ["export_failed", "delete_failed", "search_failed"] {
        assert!(logged.contains(&format!("tracing.{event}")), "{event}");
    }
    // As Basic credentials it would be `cGs6c2stbGYtc2VjcmV0`.
    for text in [logged, format!("{project:?} {deleter:?} {finder:?}")] {
        assert!(
            !text.contains(SECRET_KEY) && !text.contains("cGs6"),
            "{text}"
        );
    }
}

// --- deletion ---------------------------------------------------------

#[tokio::test]
async fn the_deleter_reports_failure_rather_than_raising() {
    let deleter = LangfuseTraceDeleter::new(project(unreachable()));
    assert!(!deleter.delete_traces(&["trace-a".into()]).await);
}

/// The index after one export of a run by `person`.
async fn indexed(person: PersonRef) -> Arc<FakeTraceIndex> {
    let index = Arc::new(FakeTraceIndex::default());
    let tracer = LangfuseTracer::new(project(accepting())).with_index(index.clone());
    tracer.trace(&run_trace(person)).await.unwrap();
    index
}

/// A web result has no message ids and gets no tombstone: recording one would leave a deletion
/// chasing something that cannot be deleted.
#[tokio::test]
async fn only_corpus_evidence_is_recorded_for_deletion() {
    let index = indexed(asker()).await;
    assert!(index.by_message.lock().keys().eq(&[101, 102]));
}

/// Without it an opt-out cannot find the traces of the person's questions.
#[tokio::test]
async fn the_asker_is_recorded_with_the_export() {
    let person = PersonRef::new("discord", 7);
    let index = indexed(person.clone()).await;
    let askers: Vec<_> = index.askers.lock().values().cloned().collect();
    assert_eq!(askers, [Some(person)]);
}

/// A newer Langfuse that answers the DELETE with a 400 has not deleted anything; confirming it would
/// lose the deletion for good.
#[tokio::test]
async fn a_refused_deletion_leaves_the_traces_pending() {
    let server = rejecting(400);
    let index = Arc::new(FakeTraceIndex::holding(42, &["trace-a"]));
    let deleter = LangfuseTraceDeleter::new(project(server.clone()));
    let withdrawal = TraceWithdrawal::new(index.clone(), Arc::new(deleter), None);
    assert!(withdrawal.mark_message(42).await.unwrap());
    withdrawal.retry_pending().await.unwrap();

    assert_eq!(server.bodies(), [json!({"traceIds": ["trace-a"]})]);
    assert_eq!(server.requests.lock()[0].method, "DELETE");
    assert!(index.confirmed.lock().is_empty());
    assert_eq!(index.pending(), ["trace-a"]);
}

// --- the Langfuse search backstop ---------------------------------------

fn row(id: &str, name: &str, environment: &str) -> Value {
    json!({"id": id, "name": name, "environment": environment, "userId": "7"})
}

/// A shared project holds other apps' and environments' traces under the same user id; the server's
/// filter is not trusted to exclude them.
#[tokio::test]
async fn the_search_returns_only_this_apps_traces_in_this_environment() {
    let rows = [
        row("ours-fixed", "fixed", "production"),
        row("ours-loop", "loop", "production"),
        row("foreign-env", "fixed", "staging"),
        row("foreign-name", "checkout", "production"),
    ];
    let server = FakeServer::answering(&page(&rows, 1));
    let finder = LangfuseTraceFinder::new(project(server.clone()));
    let found = finder.find_traces_by_user(7).await.unwrap();
    assert_eq!(found, ["ours-fixed", "ours-loop"]);

    let requests = server.requests.get();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "GET");
    assert_eq!(request.url.path(), "/api/public/traces");
    assert_eq!(request.param("userId").unwrap(), "7");
    assert_eq!(request.param("environment").unwrap(), "production");
}

#[tokio::test]
async fn the_search_reads_every_page() {
    let paged = |request: &Request| -> Result<Response, HttpError> {
        let number = request.param("page").unwrap();
        let row = row(&format!("trace-{number}"), "fixed", "production");
        Ok(Response::json(200, &page(&[row], 3)))
    };
    let finder = LangfuseTraceFinder::new(project(Arc::new(paged)));
    let found = finder.find_traces_by_user(7).await.unwrap();
    assert_eq!(found, ["trace-1", "trace-2", "trace-3"]);
}

#[tokio::test]
async fn a_refused_search_reports_failure_rather_than_raising() {
    let finder = LangfuseTraceFinder::new(project(rejecting(400)));
    assert_eq!(finder.find_traces_by_user(7).await, None);
}
