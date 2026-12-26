//! The channels an operator stores are the ones the assembled ingest process works on, from one
//! moment to the next. Each process here starts with #general alone in its environment.
use std::{sync::Arc, time::Duration};

use chrono::{TimeDelta, Utc};
use cyberfriend_adapters::discord::client::Connection;
use cyberfriend_core::{
    app::scope::ScopeProvider,
    ports::{configuration::ConfigurationStore, store::Store},
    testing::ask_extractor::StubExtractor,
};
use cyberfriend_postgres::config_postgres::PostgresConfigurationStore;
use cyberfriend_server::entrypoints::ingest::{Ingest, IngestEdges, Job, run_jobs};
use tokio::task::JoinSet;

use super::support::{ALICE, TestDatabase, assembled, message};
use crate::{
    ingesting::{EVERYTHING_OFF, ingest_edges},
    support::{GENERAL, GUILD, LEADERSHIP, channel},
    wire::{self, DiscordWire, guild, member, text_channel},
};

const FROM_THE_ENVIRONMENT: (&str, &str) = ("INDEXED_CHANNEL_IDS", "100");

async fn store_scope(db: &TestDatabase, channels: &str) {
    PostgresConfigurationStore::new(db.pool())
        .put("indexed_channel_ids", channels, "ana", None)
        .await
        .unwrap();
}

/// The process over `db` and a Discord where everybody reads both channels.
async fn process(db: &TestDatabase, extractor: &Arc<StubExtractor>) -> (DiscordWire, Ingest) {
    let channels = [
        text_channel(GENERAL, "general", &[]),
        text_channel(LEADERSHIP, "leadership", &[]),
    ];
    let members = [member(ALICE, "alice", &[])];
    let discord = DiscordWire::start(&[guild(GUILD, wire::READ, &[], &channels, &members)]).await;
    let edges = ingest_edges(db.pool(), extractor.clone());
    let edges = IngestEdges {
        discord: Connection {
            rest_url: discord.rest_url(),
            gateway_url: Some(discord.gateway_url()),
            ..edges.discord.clone()
        },
        ..edges
    };
    (discord, assembled(edges, &[FROM_THE_ENVIRONMENT]))
}

/// Runs only these jobs of the process, until the result is dropped.
fn running(process: &Ingest, names: &[&str]) -> JoinSet<anyhow::Result<()>> {
    let mut jobs: Vec<Job> = process.jobs().unwrap();
    jobs.retain(|job| names.contains(&job.name));
    assert_eq!(jobs.len(), names.len());
    let mut running = JoinSet::new();
    running.spawn(run_jobs(jobs));
    running
}

fn has_read(discord: &DiscordWire, channel: i64) -> bool {
    let path = format!("/channels/{channel}/messages");
    discord.requests().iter().any(|r| r.path.contains(&path))
}

async fn until_read(discord: &DiscordWire, channel: i64) {
    let what = format!("a read of {channel}");
    let read = |discord: &DiscordWire| has_read(discord, channel).then_some(());
    discord.until(&what, read).await;
}

async fn until(what: &str, mut is_so: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if is_so() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("it never happened: {what}");
}

/// From the rows the console writes, and with every feature switched off too.
#[tokio::test]
async fn ingest_main_builds_the_live_scope_and_runs_its_refresh_unconditionally() {
    let db = TestDatabase::new().await;
    store_scope(&db, "300").await;
    for changes in [&EVERYTHING_OFF[..], &[]] {
        let changes = [changes, &[FROM_THE_ENVIRONMENT]].concat();
        let edges = ingest_edges(db.pool(), Arc::new(StubExtractor::default()));
        let ingest = assembled(edges, &changes);
        assert_eq!(ingest.scope.current(), [GENERAL].into());
        let _running = running(&ingest, &["scope"]);
        let is_applied = || ingest.scope.current() == [LEADERSHIP].into();
        until("the stored scope is in force", is_applied).await;
    }
}

/// Every job here is built, and most of them run, before the scope changes: one that held a copy of
/// it would go on with the channels of the environment.
#[tokio::test]
async fn ingest_main_hands_every_scoped_job_the_provider_not_a_copy() {
    let db = TestDatabase::new().await;
    let extractor = Arc::new(StubExtractor::default());

    // Capture, and backfill. The next sweep is a quarter of an hour away, so it is the change of
    // scope that wakes it.
    let (discord, ingest) = process(&db, &extractor).await;
    let backfilling = running(&ingest, &["gateway", "backfill"]);
    until_read(&discord, GENERAL).await;
    assert!(!has_read(&discord, LEADERSHIP));
    assert!(!ingest.service.is_indexed(&channel(LEADERSHIP)));
    store_scope(&db, "100 300").await;
    ingest.scope.refresh().await;
    assert!(ingest.service.is_indexed(&channel(LEADERSHIP)));
    until_read(&discord, LEADERSHIP).await;
    drop(backfilling);

    // Reconciliation and the backlog of extraction: built with #general, run without it.
    store_scope(&db, "300").await;
    let (discord, ingest) = process(&db, &extractor).await;
    assert_eq!(ingest.scope.current(), [GENERAL].into());
    let mut jobs = ingest.jobs().unwrap();
    jobs.retain(|job| ["gateway", "reconcile", "ask_backlog"].contains(&job.name));
    assert_eq!(jobs.len(), 3);
    let ask = "@bob can you review the migration?";
    // Past the minutes left to live capture, and past what reconciliation compares with Discord.
    let said_at = Utc::now() - TimeDelta::days(60);
    let asked = [(10, GENERAL), (11, LEADERSHIP)]
        .map(|(id, place)| message(id, ALICE, ask, place, said_at));
    ingest.store.upsert_messages(&asked).await.unwrap();
    ingest.scope.refresh().await;
    let mut running = JoinSet::new();
    running.spawn(run_jobs(jobs));
    until_read(&discord, LEADERSHIP).await;
    until("the backlog is read", || !extractor.calls.lock().is_empty()).await;
    assert!(!has_read(&discord, GENERAL));
    let pending = |place: i64| {
        let channels = [channel(place)];
        let store = ingest.store.clone();
        async move { store.pending_extraction_count(10, &channels).await.unwrap() }
    };
    for _ in 0..1000 {
        if pending(LEADERSHIP).await == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!((pending(LEADERSHIP).await, pending(GENERAL).await), (0, 1));
}
