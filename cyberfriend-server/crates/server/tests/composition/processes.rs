//! What the ingest process runs, and what each switch takes out of it.
use std::time::Duration;

use cyberfriend_core::app::scope::ScopeProvider;
use cyberfriend_server::{
    config::Settings,
    entrypoints::ingest::{Ingest, run_jobs},
    health::HealthState,
};

use crate::{
    ingesting::{EVERYTHING_OFF, assembled, ingest_edges, job_names},
    support::{SECRET, TRACED, load, no_database, settings},
};

const ALWAYS: [&str; 12] = [
    "scope",
    "gateway",
    "live",
    "backfill",
    "naming",
    "reconcile",
    "history",
    "windows",
    "embeddings",
    "memory",
    "accounts",
    "erasure",
];

#[tokio::test]
async fn a_switch_removes_its_jobs_and_nothing_else() {
    assert_eq!(job_names(&EVERYTHING_OFF), ALWAYS);
    let asks = ["extraction", "ask_backlog", "ask_state"];
    let quiet = job_names(&[("NOTIFICATIONS_ENABLED", "false")]);
    assert_eq!(quiet, [&ALWAYS[..], &asks].concat());
    assert_eq!(job_names(&[]), [&ALWAYS[..], &asks, &["notify"]].concat());
    let sweeps = ["trace_withdrawal", "trace_retention"];
    let traced = job_names(&TRACED);
    assert_eq!(traced, [&ALWAYS[..], &sweeps, &asks, &["notify"]].concat());
}

/// Notifications are read off the asks, so without extraction there is nothing to queue.
#[tokio::test]
async fn switching_extraction_off_takes_notifications_with_it() {
    let names = job_names(&[("ASK_EXTRACTION_ENABLED", "false")]);
    assert_eq!(names, ALWAYS);
}

#[tokio::test]
async fn the_environment_scopes_the_process_until_configuration_is_read() {
    let process = assembled(&[("INDEXED_CHANNEL_IDS", "")]);
    assert!(process.scope.current().is_empty());
}

/// One that ended without an error does not stop the others; a failure does, and is named.
#[tokio::test(start_paused = true)]
async fn the_first_failure_ends_the_process() {
    let process = assembled(&[]);
    let mut jobs = process.jobs().unwrap();
    // The connection is the one job here that fails for good: nothing answers at that address.
    jobs.retain(|job| ["scope", "live", "gateway"].contains(&job.name));
    assert_eq!(jobs.len(), 3);
    let ended = tokio::time::timeout(Duration::from_secs(600), run_jobs(jobs)).await;
    let failure = ended.expect("still running").unwrap_err();
    let failure = format!("{failure:#}");
    assert!(failure.contains("gateway"), "{failure}");
    assert!(!failure.contains(SECRET), "{failure}");
}

#[tokio::test]
async fn nothing_to_run_ends_quietly() {
    run_jobs(Vec::new()).await.unwrap();
}

/// Refused at boot and not on the first message.
#[test]
fn bounds_that_cannot_work_are_refused_and_named() {
    for (name, value) in [
        ("EMBEDDING_DIMENSIONS", "0"),
        ("WINDOW_MAX_MESSAGES", "-1"),
        ("ASK_EXTRACTION_WINDOW_MESSAGES", "-1"),
    ] {
        let build = |settings: Settings| -> anyhow::Result<()> {
            let runtime = tokio::runtime::Runtime::new()?;
            let _entered = runtime.enter();
            let edges = ingest_edges(no_database(), Default::default());
            let process =
                Ingest::build(settings, edges, &Default::default(), HealthState::default())?;
            process.jobs().map(drop)
        };
        let refused = match load(&[(name, value)]) {
            Err(refused) => refused.to_string(),
            Ok(settings) => build(settings).expect_err(name).to_string(),
        };
        assert!(refused.to_uppercase().contains(name), "{name}: {refused}");
    }
    assert_eq!(settings(&[]).embedding_dimensions, 1536);
}
