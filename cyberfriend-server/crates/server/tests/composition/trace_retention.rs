//! Traces are deleted when their time is up, where there are any.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{clock::fixed_clock, reasoning::tracing::TraceRetention},
    ports::tracing::ExpiredTraceFinder,
    testing::traces::FakeTraceIndex,
};
use cyberfriend_server::{
    composition::{
        build_trace_retention, build_trace_withdrawal, build_tracer, build_tracing_notice,
    },
    entrypoints::ingest::loops::trace_retention_loop,
    health::HealthState,
};

use crate::{
    ingesting::{job_names, run_for},
    support::{TRACED, capture_logs, events, load, logged, no_database, now, sealed, settings},
};

const DAY: Duration = Duration::from_secs(86_400);

#[test]
fn traces_are_kept_ninety_days_by_default() {
    assert_eq!(settings(&[]).trace_retention_days, 90);
}

#[test]
fn the_retention_period_is_read_from_the_environment() {
    assert_eq!(
        settings(&[("TRACE_RETENTION_DAYS", "30")]).trace_retention_days,
        30
    );
}

/// Zero would delete every trace on the next sweep, this minute's too.
#[test]
fn a_zero_retention_period_is_refused() {
    let refused = load(&[("TRACE_RETENTION_DAYS", "0")])
        .unwrap_err()
        .to_string();
    assert!(
        refused.to_uppercase().contains("TRACE_RETENTION_DAYS"),
        "{refused}"
    );
}

#[tokio::test]
async fn build_trace_retention_is_off_without_tracing() {
    let built = build_trace_retention(&settings(&[]), &no_database(), &sealed());
    assert!(built.unwrap().is_none());
}

/// Switching tracing off stops the deletions too, and the notice that questions are recorded.
#[tokio::test]
async fn nothing_is_deleted_when_tracing_is_disabled_with_keys_still_set() {
    let settings = settings(&[&TRACED[..], &[("TRACING_ENABLED", "false")]].concat());
    let (pool, http) = (no_database(), sealed());
    assert!(
        build_trace_retention(&settings, &pool, &http)
            .unwrap()
            .is_none()
    );
    assert!(
        build_trace_withdrawal(&settings, &pool, &http)
            .unwrap()
            .is_none()
    );
    assert!(build_tracer(&settings, &pool, &http).unwrap().is_none());
    assert!(build_tracing_notice(&settings, &pool, fixed_clock(now())).is_none());
}

/// Without it traces are kept for ever.
#[tokio::test]
async fn ingest_starts_the_retention_sweep() {
    assert!(job_names(&TRACED).contains(&"trace_retention"));
}

/// An error that escaped would end ingest, not skip a day.
#[tokio::test(start_paused = true)]
async fn a_failed_sweep_does_not_end_the_retention_loop() {
    capture_logs();
    let (state, clock) = (HealthState::default(), fixed_clock(now()));
    let retention = build_trace_retention(&settings(&TRACED), &no_database(), &sealed());
    let retention = retention.unwrap().unwrap();
    let sweeps = trace_retention_loop(retention, state.clone(), DAY, clock);
    run_for(DAY * 5 / 2, sweeps).await;
    assert_eq!(events(&logged(), "tracing.retention_failed").len(), 3);
    assert!(!state.report().details.contains_key("trace_retention"));
}

struct Older;

#[async_trait]
impl ExpiredTraceFinder for Older {
    async fn find_traces_before(&self, _: DateTime<Utc>) -> Option<Vec<String>> {
        Some(vec!["t3".into()])
    }
}

#[tokio::test(start_paused = true)]
async fn a_sweep_marks_what_is_past_the_period_and_says_how_much() {
    let index = Arc::new(FakeTraceIndex {
        expired: vec!["t1".into(), "t2".into()],
        ..FakeTraceIndex::default()
    });
    let retention = TraceRetention::new(index.clone(), Arc::new(Older), TimeDelta::days(30));
    let state = HealthState::default();
    let sweeps = trace_retention_loop(retention, state.clone(), DAY, fixed_clock(now()));
    run_for(DAY / 2, sweeps).await;
    assert_eq!(index.cutoffs.get(), [now() - TimeDelta::days(30)]);
    assert_eq!(index.pending(), ["t1", "t2", "t3"]);
    let said = &state.report().details["trace_retention"];
    assert_eq!((&said["expired"], &said["found"]), (&2.into(), &1.into()));
}
