//! What tracing sends, keeps and deletes, over the transport of the process.
use std::{sync::Arc, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_adapters::http::{HttpClient, Method, Request};
use cyberfriend_core::{
    app::ingest::Deletion,
    ports::tracing::TraceIndex,
    testing::{ask_extractor::StubExtractor, traces::run_trace},
};
use cyberfriend_postgres::trace_postgres::PostgresTraceIndex;
use cyberfriend_server::{
    composition::{
        AskParts, Edges, build_answer_stack, build_ask_service, build_opt_out,
        build_trace_retention, build_trace_withdrawal, build_tracer,
    },
    entrypoints::ingest::run_jobs,
};
use serde_json::{Value, json};

use super::support::{ALICE, TestDatabase, assembled, message};
use crate::{
    ingesting::ingest_edges,
    support::{GENERAL, LEAD, TRACED, Web, ask, edges_on, now, person, readers, settings},
};

const STAGING: (&str, &str) = ("LANGFUSE_ENVIRONMENT", "staging");

fn traced() -> Vec<(&'static str, &'static str)> {
    [&TRACED[..], &[STAGING]].concat()
}

/// A Langfuse that holds no traces and accepts everything.
fn langfuse() -> Arc<Web> {
    Web::answering(200, json!({"data": [], "meta": {"totalPages": 1}}))
}

fn over(web: &Arc<Web>) -> Arc<dyn HttpClient> {
    web.clone()
}

/// The path and the body of everything posted.
fn exported(web: &Web) -> Vec<Value> {
    let requests = web.requests.lock();
    let posted = requests
        .iter()
        .filter(|request| request.method == Method::POST);
    let batches = posted.map(|request| serde_json::from_slice::<Value>(&request.body).unwrap());
    let events = batches.flat_map(|batch| batch["batch"].as_array().unwrap().clone());
    events
        .filter(|event| event["type"] == "trace-create")
        .collect()
}

fn queried(request: &Request, name: &str) -> Option<String> {
    let mut query = request.url.query_pairs();
    query.find_map(|(key, value)| (key == name).then(|| value.into_owned()))
}

/// Built and handed to the seam in front of every answer: one run, one trace.
#[tokio::test]
async fn an_answered_question_is_exported_once_and_indexed() {
    let db = TestDatabase::new().await;
    let web = langfuse();
    let edges = Edges {
        http: web.clone(),
        ..edges_on(db.pool())
    };
    let stack = build_answer_stack(&settings(&traced()), true, &edges)
        .await
        .unwrap();
    assert_eq!(stack.capabilities.trace_retention_days, Some(90));
    let parts = AskParts {
        tracer: Some(stack.tracer.clone()),
        ..AskParts::default()
    };
    let asks = build_ask_service(readers(), stack.answers, parts, edges.clock.clone());
    for question in ["what do I need to do", "what can you do?"] {
        web.requests.lock().clear();
        ask(&asks, LEAD, question, Some(GENERAL)).await;
        let traces = exported(&web);
        assert_eq!(traces.len(), 1, "{question}");
        assert_eq!(traces[0]["body"]["environment"], "staging", "{question}");
        assert_eq!(traces[0]["body"]["input"]["question"], *question);
    }
    assert!(web.hosts().iter().eq(["langfuse.example"]));
    assert_eq!(
        db.count(format!("trace_export WHERE asker_platform_user_id = {LEAD}").as_str())
            .await,
        2
    );
}

#[tokio::test]
async fn somebody_who_opted_out_is_not_traced() {
    let db = TestDatabase::new().await;
    db.person(&person(ALICE), "Alice").await;
    let web = langfuse();
    let tracer = build_tracer(&settings(&traced()), &db, &over(&web))
        .unwrap()
        .unwrap();
    tracer.trace(&run_trace(person(ALICE))).await.unwrap();
    assert_eq!(exported(&web).len(), 1);
    db.opt_out(&person(ALICE)).await;
    web.requests.lock().clear();
    tracer.trace(&run_trace(person(ALICE))).await.unwrap();
    assert!(exported(&web).is_empty());
}

/// Otherwise a deleted message stays legible in every trace that quotes it. The whole way: ingest is
/// told of the deletion, and Langfuse is asked for it.
#[tokio::test]
async fn a_deleted_message_takes_its_traces_with_it() {
    let db = TestDatabase::new().await;
    let web = langfuse();
    let edges = cyberfriend_server::entrypoints::ingest::IngestEdges {
        http: web.clone(),
        ..ingest_edges(db.pool(), Arc::new(StubExtractor::default()))
    };
    let process = assembled(edges, &traced());
    let said = message(10, ALICE, "the price is 40m", GENERAL, now());
    process.service.capture(&said).await.unwrap();
    let index = PostgresTraceIndex::new(db.pool());
    index.record_export("t1", &[10], Some(&person(LEAD))).await;

    let mut jobs = process.jobs().unwrap();
    jobs.retain(|job| job.name == "trace_withdrawal");
    tokio::spawn(run_jobs(jobs));
    // Past its first pass, so that only the deletion can wake it: the next is minutes away.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(web.requests.lock().is_empty());

    process
        .service
        .handle_delete(10, &Deletion::default())
        .await
        .unwrap();
    let deleted = "trace_export WHERE deleted_at IS NOT NULL";
    let confirmed = async {
        while db.count(deleted).await == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let confirmed = tokio::time::timeout(Duration::from_secs(20), confirmed).await;
    confirmed.expect("the trace is still there");

    {
        let requests = web.requests.lock();
        let [request] = &requests[..] else {
            panic!("{} requests", requests.len())
        };
        assert_eq!(request.method, Method::DELETE);
        assert_eq!(request.host(), "langfuse.example");
        assert!(String::from_utf8_lossy(&request.body).contains("t1"));
    }
}

/// For traces from before the index knew who asked: an opt-out queues a search, which only our own
/// environment is read for.
#[tokio::test]
async fn an_opt_out_is_searched_for_in_our_environment() {
    let db = TestDatabase::new().await;
    db.person(&person(ALICE), "Alice").await;
    build_opt_out(&db)
        .opt_out(&person(ALICE), "")
        .await
        .unwrap();
    let web = langfuse();
    let withdrawal = build_trace_withdrawal(&settings(&traced()), &db, &over(&web));
    withdrawal.unwrap().unwrap().search_askers().await.unwrap();
    let requests = web.requests.lock();
    assert!(!requests.is_empty());
    for request in requests.iter() {
        assert_eq!(queried(request, "environment").as_deref(), Some("staging"));
        assert_eq!(request.host(), "langfuse.example");
    }
}

#[tokio::test]
async fn the_retention_sweep_marks_what_is_past_the_configured_days() {
    let db = TestDatabase::new().await;
    let now: DateTime<Utc> = now();
    for (id, days) in [("old", 31), ("recent", 29)] {
        let at = now - TimeDelta::days(days);
        db.run(format!(
            "INSERT INTO trace_export (trace_id, created_at) VALUES ('{id}', '{at}')"
        ))
        .await;
    }
    let web = langfuse();
    let changes = [&traced()[..], &[("TRACE_RETENTION_DAYS", "30")]].concat();
    let retention = build_trace_retention(&settings(&changes), &db, &over(&web));
    let swept = retention.unwrap().unwrap().sweep(now).await.unwrap();
    assert_eq!((swept.expired, swept.found), (1, Some(0)));
    let marked: Vec<String> = db
        .values("SELECT trace_id FROM trace_export WHERE deletion_requested_at IS NOT NULL")
        .await;
    assert_eq!(marked, ["old"]);
    let requests = web.requests.lock();
    assert_eq!(
        queried(&requests[0], "environment").as_deref(),
        Some("staging")
    );
}
