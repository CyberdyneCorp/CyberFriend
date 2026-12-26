//! What a person is told is kept is what the database still holds after an erasure, and an erasure
//! that stopped half-way is finished by ingest.
use std::{sync::Arc, time::Duration};

use chrono::{TimeDelta, Utc};
use cyberfriend_adapters::discord::privacy::kept_section;
use cyberfriend_core::{
    app::{clock::fixed_clock, language::Language},
    ports::{
        privacy::{ERASED_NAME, ErasureCounts, ErasureMode, ErasureStore},
        store::Store,
    },
    testing::ask_extractor::StubExtractor,
};
use cyberfriend_postgres::erasure_postgres::PostgresErasureStore;
use cyberfriend_server::{
    composition::{build_privacy, retention_facts},
    entrypoints::ingest::run_jobs,
};

use super::support::{ALICE, TestDatabase, message, moment, process};
use crate::support::{GENERAL, person, settings};

#[tokio::test]
async fn after_erasure_the_kept_list_matches_the_rows_that_remain() {
    let db = TestDatabase::new().await;
    let id = db.person(&person(ALICE), "Alice Real Name").await;
    db.run(format!(
        "INSERT INTO person_fact (person_id, kind, value) VALUES ({id}, 'email', 'a@example.com');
         INSERT INTO notification_preference (person_id, enabled) VALUES ({id}, FALSE);
         INSERT INTO media_usage (person_id, month, purpose, seconds)
             VALUES ({id}, DATE '2026-09-01', 'question', 75);"
    ))
    .await;
    let clock = fixed_clock(moment("2026-09-20T12:00:00Z"));
    let retention = retention_facts(&settings(&[]));
    let privacy = build_privacy(&db, retention, clock);
    let before = privacy.report(&person(ALICE)).await.unwrap().inventory;
    assert_eq!(
        (before.voice_seconds_this_month, before.facts.len()),
        (75, 1)
    );

    privacy
        .erase(&person(ALICE), ErasureMode::Erase)
        .await
        .unwrap();

    let name: String = db
        .value(format!("SELECT display_name FROM person WHERE id = {id}"))
        .await;
    assert_eq!(name, ERASED_NAME);
    let report = privacy.report(&person(ALICE)).await.unwrap();
    let held = &report.inventory;
    assert_eq!(held.notifications.enabled, None);
    assert_eq!(held.voice_seconds_this_month, 0);
    assert!(held.facts.is_empty());
    assert!(held.archiving);
    let kept = kept_section(&report.retention, Language::English).description(Language::English);
    assert!(
        kept.contains("Your name and preferences are cleared"),
        "{kept}"
    );
    assert!(
        kept.contains("An anonymous total of voice minutes"),
        "{kept}"
    );
}

/// The bot recorded the request and was stopped before it did anything.
#[tokio::test]
async fn ingest_finishes_an_erasure_the_bot_left_open() {
    let db = TestDatabase::new().await;
    let id = db.person(&person(ALICE), "Alice Real Name").await;
    // Long enough after the request for the sweep to take it over.
    let later = Utc::now() + TimeDelta::minutes(10);
    let ingest = process(&db, &Arc::new(StubExtractor::default()), later);
    let said = message(10, ALICE, "my own words", GENERAL, Utc::now());
    ingest.store.upsert_messages(&[said]).await.unwrap();
    db.run(format!(
        "INSERT INTO person_fact (person_id, kind, value) VALUES ({id}, 'email', 'a@example.com')"
    ))
    .await;
    PostgresErasureStore::new(db.pool())
        .open(
            &person(ALICE),
            ErasureMode::Erase,
            &ErasureCounts::default(),
        )
        .await
        .unwrap();
    let still_open = "erasure_request WHERE completed_at IS NULL";
    assert_eq!(db.count(still_open).await, 1);

    let mut jobs = ingest.jobs().unwrap();
    jobs.retain(|job| job.name == "erasure");
    assert_eq!(jobs.len(), 1);
    let finished = async {
        while db.count(still_open).await > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        ended = run_jobs(jobs) => panic!("the sweep ended: {ended:?}"),
        done = tokio::time::timeout(Duration::from_secs(10), finished) => {
            assert!(done.is_ok(), "the erasure was not finished");
        }
    }

    assert_eq!(db.count("person_fact").await, 0);
    let readable = "message WHERE deleted_at IS NULL OR content LIKE '%my own words%'";
    assert_eq!(db.count(readable).await, 0);
}
