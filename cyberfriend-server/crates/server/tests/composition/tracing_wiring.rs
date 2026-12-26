//! Tracing reaches the bot and the deletions reach ingest, or a deployment refuses to start.
//!
//! What goes over the wire and into the index needs a database: `integration/tracing.rs`.
use cyberfriend_server::composition::{build_answer_stack, build_trace_withdrawal, build_tracer};

use crate::{
    ingesting::job_names,
    support::{TRACED, edges, no_database, sealed, settings},
};

#[tokio::test]
async fn build_tracer_is_off_by_default() {
    let built = build_tracer(&settings(&[]), &no_database(), &sealed());
    assert!(built.unwrap().is_none());
    let stack = build_answer_stack(&settings(&[]), true, &edges())
        .await
        .unwrap();
    assert_eq!(stack.capabilities.trace_retention_days, None);
}

/// An operator who believes that questions are recorded would find out the day somebody asks what
/// went wrong.
#[tokio::test]
async fn half_configured_tracing_is_refused_rather_than_silently_off() {
    for (name, _) in &TRACED[1..] {
        let half: Vec<_> = TRACED.into_iter().filter(|(key, _)| key != name).collect();
        let settings = settings(&half);
        let refused = build_tracer(&settings, &no_database(), &sealed());
        let refused = refused.err().expect(name).to_string();
        assert!(refused.contains(name), "{refused}");
        let stack = build_answer_stack(&settings, true, &edges()).await;
        let refused = stack.err().expect(name).to_string();
        assert!(
            refused.contains(name) && !refused.contains("sk"),
            "{refused}"
        );
    }
}

/// A deletion the destination refused has to be tried again by something.
#[tokio::test]
async fn ingest_starts_the_retry_sweep() {
    assert!(job_names(&TRACED).contains(&"trace_withdrawal"));
    assert!(!job_names(&[]).contains(&"trace_withdrawal"));
}

#[tokio::test]
async fn build_trace_withdrawal_is_off_by_default() {
    let built = build_trace_withdrawal(&settings(&[]), &no_database(), &sealed());
    assert!(built.unwrap().is_none());
}
