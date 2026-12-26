//! One ingest process at a time, or everything said would be stored twice without an error.
use std::{sync::Arc, time::Duration};

use cyberfriend_core::testing::ask_extractor::StubExtractor;
use cyberfriend_server::{
    entrypoints::ingest::{ingest, replica::Replica},
    health::HealthState,
};
use sqlx::postgres::PgConnectOptions;
use tokio::time::timeout;

use super::support::TestDatabase;
use crate::{
    ingesting::ingest_edges,
    support::{capture_logs, events, logged, settings},
};

const RETRY: Duration = Duration::from_millis(20);
const A_WHILE: Duration = Duration::from_millis(300);
const LONG: Duration = Duration::from_secs(10);

fn options(db: &TestDatabase) -> PgConnectOptions {
    (*db.connect_options()).clone()
}

#[tokio::test]
async fn a_second_process_waits_until_the_first_is_gone() {
    capture_logs();
    let db = TestDatabase::new().await;
    let first = Replica::wait_every(options(&db), RETRY).await;
    let second = Replica::wait_every(options(&db), RETRY);
    tokio::pin!(second);
    assert!(
        timeout(A_WHILE, &mut second).await.is_err(),
        "two processes ingest"
    );
    assert_eq!(
        events(&logged(), "ingest.waiting_for_other_replica").len(),
        1
    );
    // However it ended: the lock is gone with the connection.
    drop(first);
    timeout(LONG, second)
        .await
        .expect("the lock was not released");
}

/// What the subcommand runs, while another process holds the right to ingest.
#[tokio::test]
async fn nothing_is_started_before_it_is_this_process_s_turn() {
    capture_logs();
    let db = TestDatabase::new().await;
    let other = Replica::wait_every(options(&db), RETRY).await;
    let url = std::env::var("TEST_DATABASE_URL").unwrap();
    let name: String = db.value("SELECT current_database()::text").await;
    let (server, _) = url.rsplit_once('/').unwrap();
    let settings = settings(&[("DATABASE_URL", &format!("{server}/{name}"))]);
    let edges = ingest_edges(db.pool(), Arc::new(StubExtractor::default()));
    let environ = std::collections::HashMap::new();
    let process = ingest(settings, edges, &environ, HealthState::default());
    tokio::pin!(process);
    assert!(timeout(A_WHILE, &mut process).await.is_err());
    let log = logged();
    assert!(events(&log, "ingest.starting").is_empty(), "{log}");
    assert_eq!(events(&log, "ingest.waiting_for_other_replica").len(), 1);

    drop(other);
    // It then starts, and ends because there is no Discord to connect to.
    let ended = timeout(Duration::from_secs(60), process)
        .await
        .expect("still running");
    let failure = format!("{:#}", ended.unwrap_err());
    assert!(failure.contains("gateway"), "{failure}");
    assert_eq!(events(&logged(), "ingest.starting").len(), 1);
}

/// Ends the connections that hold the lock, as a restart of the database does.
async fn cut(db: &TestDatabase) {
    db.run(
        "SELECT pg_terminate_backend(pid) FROM pg_locks
         WHERE locktype = 'advisory' AND granted
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .await;
}

#[tokio::test]
async fn a_lost_lock_is_taken_again() {
    let db = TestDatabase::new().await;
    let holding = Replica::wait_every(options(&db), RETRY).await.hold();
    tokio::pin!(holding);
    cut(&db).await;
    assert!(timeout(A_WHILE, &mut holding).await.is_err(), "it gave up");
    let other = timeout(A_WHILE, Replica::wait_every(options(&db), RETRY)).await;
    assert!(other.is_err(), "the lock was not taken again");
}

/// Somebody else was faster: this process must end, not run beside it.
#[tokio::test]
async fn a_process_that_was_replaced_ends() {
    let db = TestDatabase::new().await;
    let replaced = Replica::wait_every(options(&db), RETRY).await;
    cut(&db).await;
    let _other = Replica::wait_every(options(&db), RETRY).await;
    let ended = timeout(LONG, replaced.hold()).await.expect("still running");
    let failure = ended.unwrap_err().to_string();
    assert!(
        failure.contains("another ingest process took over"),
        "{failure}"
    );
}
