//! Feature requests against a real database: the bounds the store decides.
//!
//! Resubmission is one row, the rolling daily limit is part of the insert, an opted-out person
//! stores nothing, and recording an opt-out (or deleting the person, or erasing them through
//! `purge_person_derived`) removes what they suggested.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::feature_requests::{
        DEFAULT_DAILY_LIMIT, FeatureRequestStore, NewSuggestion, RequestStatus, SourceKind,
        StoreResult, StoreVerdict, SuggestionSource,
    },
};
use cyberfriend_postgres::feature_requests_postgres::PostgresFeatureRequestStore;
use futures_util::future::join_all;

use crate::{
    seeds::{delete_person, digest, discord, opt_out, purge, september, wider_pool},
    support::TestDatabase,
};

fn now() -> DateTime<Utc> {
    september(25, 12)
}

pub fn leo() -> PersonRef {
    discord(7)
}

pub fn ana() -> PersonRef {
    discord(9)
}

/// Texts that differ only in case and punctuation share a hash, as the service computes it.
pub fn suggestion(person: &PersonRef, text: &str, display_name: &str) -> NewSuggestion {
    let folded = text.to_lowercase().replace(['!', ','], "");
    NewSuggestion {
        person: person.clone(),
        text: text.to_owned(),
        normalized_hash: digest(&[&folded]),
        language: Some("en".to_owned()),
        source: SuggestionSource {
            kind: SourceKind::Command,
            platform: "discord".to_owned(),
            guild_id: Some(1),
            channel_id: Some(100),
        },
        display_name: display_name.to_owned(),
    }
}

async fn submit_at(
    store: &PostgresFeatureRequestStore,
    person: &PersonRef,
    text: &str,
    at: DateTime<Utc>,
) -> StoreResult {
    let suggestion = suggestion(person, text, "");
    let result = store.submit(&suggestion, at, DEFAULT_DAILY_LIMIT).await;
    result.unwrap()
}

async fn submit(
    store: &PostgresFeatureRequestStore,
    person: &PersonRef,
    text: &str,
) -> StoreResult {
    submit_at(store, person, text, now()).await
}

async fn texts(db: &TestDatabase) -> Vec<String> {
    db.values("SELECT text FROM feature_request ORDER BY id")
        .await
}

/// Leo wants a dark mode and Ana a light one.
async fn with_one_each(db: &TestDatabase) -> PostgresFeatureRequestStore {
    let store = PostgresFeatureRequestStore::new(db.pool());
    submit(&store, &leo(), "dark mode").await;
    submit(&store, &ana(), "light mode").await;
    store
}

async fn own_texts(store: &PostgresFeatureRequestStore, person: &PersonRef) -> Vec<String> {
    let own = store.for_person(person, 10).await.unwrap();
    own.into_iter().map(|request| request.text).collect()
}

#[tokio::test]
async fn a_suggestion_is_stored_with_its_source_and_nothing_else() {
    let db = TestDatabase::new().await;
    let store = PostgresFeatureRequestStore::new(db.pool());
    let result = submit(&store, &leo(), "Dark mode, please!").await;
    assert_eq!(result.verdict, StoreVerdict::Stored);
    assert!(result.request_id.is_some());
    let rows: Vec<(String, String, Option<i64>, Option<i64>)> =
        sqlx::query_as("SELECT text, source_kind, guild_id, channel_id FROM feature_request")
            .fetch_all(&*db)
            .await
            .unwrap();
    let (text, kind) = ("Dark mode, please!".to_owned(), "command".to_owned());
    assert_eq!(rows, [(text, kind, Some(1), Some(100))]);
}

#[tokio::test]
async fn resubmitting_is_idempotent_and_gives_the_existing_number() {
    let db = TestDatabase::new().await;
    let store = PostgresFeatureRequestStore::new(db.pool());
    let first = submit(&store, &leo(), "Dark mode, please!").await;
    let again = submit(&store, &leo(), "dark mode please").await;
    assert_eq!(again.verdict, StoreVerdict::Duplicate);
    assert_eq!(again.request_id, first.request_id);
    assert_eq!(texts(&db).await.len(), 1);
}

#[tokio::test]
async fn the_same_words_from_two_people_are_two_suggestions() {
    let db = TestDatabase::new().await;
    let store = PostgresFeatureRequestStore::new(db.pool());
    for person in [leo(), ana()] {
        submit(&store, &person, "dark mode").await;
    }
    assert_eq!(texts(&db).await.len(), 2);
}

#[tokio::test]
async fn the_sixth_in_24_hours_is_refused_and_not_stored() {
    let db = TestDatabase::new().await;
    let store = PostgresFeatureRequestStore::new(db.pool());
    let hour = |n| now() + TimeDelta::hours(n);
    for n in 0..5 {
        let result = submit_at(&store, &leo(), &format!("idea {n}"), hour(n)).await;
        assert_eq!(result.verdict, StoreVerdict::Stored);
    }
    let refused = submit_at(&store, &leo(), "idea 5", hour(4)).await;
    assert_eq!(refused.verdict, StoreVerdict::Limited);
    assert_eq!(texts(&db).await.len(), 5);
    // A resubmission is still answered with its number at the limit.
    let resubmitted = submit_at(&store, &leo(), "idea 0", hour(4)).await;
    assert!(resubmitted.request_id.is_some());
    // And the window rolls: 24 hours after the first, one more is taken.
    let next_day = hour(24) + TimeDelta::minutes(1);
    let taken = submit_at(&store, &leo(), "idea 5", next_day).await;
    assert_eq!(taken.verdict, StoreVerdict::Stored);
}

/// Regression: the count in the insert saw only committed rows, so twenty submissions at once were
/// all stored.
#[tokio::test]
async fn parallel_submissions_cannot_pass_the_daily_limit() {
    let db = TestDatabase::new().await;
    let store = PostgresFeatureRequestStore::new(wider_pool(&db, 20).await);
    let first = submit(&store, &leo(), "warm up").await;
    assert_eq!(first.verdict, StoreVerdict::Stored);

    let ideas: Vec<_> = (0..20).map(|n| format!("idea {n}")).collect();
    let person = leo();
    let results = join_all(ideas.iter().map(|idea| submit(&store, &person, idea))).await;

    let count = |verdict| results.iter().filter(|r| r.verdict == verdict).count();
    assert_eq!(count(StoreVerdict::Stored), 4);
    assert_eq!(count(StoreVerdict::Limited), 16);
    assert_eq!(texts(&db).await.len(), 5);
}

#[tokio::test]
async fn an_opted_out_person_stores_nothing() {
    let db = TestDatabase::new().await;
    let store = PostgresFeatureRequestStore::new(db.pool());
    opt_out(&db, &leo()).await;
    let result = submit(&store, &leo(), "dark mode").await;
    assert_eq!(result.verdict, StoreVerdict::OptedOut);
    assert!(texts(&db).await.is_empty());
}

/// Regression: the Discord name was written before the opt-out was seen.
#[tokio::test]
async fn an_opted_out_person_keeps_the_placeholder_name() {
    let db = TestDatabase::new().await;
    let store = PostgresFeatureRequestStore::new(db.pool());
    opt_out(&db, &leo()).await;
    let named = suggestion(&leo(), "dark mode", "Real Name");
    let result = store.submit(&named, now(), 5).await.unwrap();
    assert_eq!(result.verdict, StoreVerdict::OptedOut);
    let name: String = db.value("SELECT display_name FROM person").await;
    assert_eq!(name, leo().platform_user_id.to_string());
}

#[tokio::test]
async fn opting_out_deletes_their_suggestions_and_only_theirs() {
    let db = TestDatabase::new().await;
    let store = with_one_each(&db).await;
    opt_out(&db, &leo()).await;
    assert_eq!(texts(&db).await, ["light mode"]);
    assert!(own_texts(&store, &leo()).await.is_empty());
}

/// The person-row cascade.
#[tokio::test]
async fn deleting_the_person_deletes_their_suggestions() {
    let db = TestDatabase::new().await;
    with_one_each(&db).await;
    delete_person(&db, &leo()).await;
    assert_eq!(texts(&db).await, ["light mode"]);
}

#[tokio::test]
async fn the_listing_is_only_their_own_newest_first() {
    let db = TestDatabase::new().await;
    let store = PostgresFeatureRequestStore::new(db.pool());
    submit(&store, &leo(), "first").await;
    let later = now() + TimeDelta::minutes(1);
    submit_at(&store, &leo(), "second", later).await;
    submit_at(&store, &ana(), "hers", later).await;
    let own = store.for_person(&leo(), 10).await.unwrap();
    let listed: Vec<_> = own.iter().map(|r| (r.text.as_str(), r.status)).collect();
    let new = RequestStatus::New;
    assert_eq!(listed, [("second", new), ("first", new)]);
    assert!(own_texts(&store, &discord(404)).await.is_empty());
}

#[tokio::test]
async fn notify_is_set_only_on_their_own_and_starts_from_the_current_status() {
    let db = TestDatabase::new().await;
    let store = PostgresFeatureRequestStore::new(db.pool());
    let mine = submit(&store, &leo(), "dark mode").await;
    let mine = mine.request_id.unwrap();
    // Ana is a known person, so the refusal below is the statement's person predicate and not the
    // lookup finding nobody.
    submit(&store, &ana(), "light mode").await;

    assert!(!store.set_notify(&ana(), mine, true).await.unwrap());
    let untouched: bool = db
        .value(format!(
            "SELECT notify_on_change FROM feature_request WHERE id = {mine}"
        ))
        .await;
    assert!(!untouched);

    assert!(store.set_notify(&leo(), mine, true).await.unwrap());
    let told_from_here = format!(
        "feature_request WHERE id = {mine} AND notify_on_change AND notified_status = 'new'"
    );
    assert_eq!(db.count(&told_from_here).await, 1);
}

#[tokio::test]
async fn a_placeholder_name_is_replaced_by_the_discord_name() {
    let db = TestDatabase::new().await;
    let store = PostgresFeatureRequestStore::new(db.pool());
    let named = suggestion(&leo(), "dark mode", "Leo");
    store.submit(&named, now(), 5).await.unwrap();
    let name: String = db.value("SELECT display_name FROM person").await;
    assert_eq!(name, "Leo");
}

/// Self-service erasure calls `purge_person_derived` directly, without an opt-out row, so the
/// delete must live in that function, not a trigger.
#[tokio::test]
async fn erasure_deletes_their_suggestions_and_only_theirs() {
    let db = TestDatabase::new().await;
    with_one_each(&db).await;
    purge(&db, &leo()).await;
    assert_eq!(texts(&db).await, ["light mode"]);
}
