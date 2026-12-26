//! Triage and status news against a real database.
//!
//! The console's list and its audited change, and what the bot's sweep may claim: a message is due
//! only for an author who said Yes, once per status change, and never for somebody who opted out,
//! erased their data, turned notifications off or closed their direct messages.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::{
        feature_requests::{
            FeatureRequestStore, FeatureRequestTriage, RequestStatus, StatusNews, StatusNewsStore,
            TriageChange, TriageRefusal,
        },
        notifications::NotificationQueue,
    },
};
use cyberfriend_postgres::{
    feature_requests_postgres::{
        PostgresFeatureRequestStore, PostgresFeatureRequestTriage, PostgresStatusNewsStore,
    },
    notify_postgres::PostgresNotificationQueue,
};

use super::feature_requests_store::{ana, leo, suggestion};
use crate::{
    seeds::{opt_out, person_id, purge, september},
    support::TestDatabase,
};

type News = (PersonRef, i64, RequestStatus);

fn now() -> DateTime<Utc> {
    september(26, 12)
}

async fn suggest_as(
    db: &TestDatabase,
    person: &PersonRef,
    words: &str,
    notify: bool,
    name: &str,
) -> i64 {
    let store = PostgresFeatureRequestStore::new(db.pool());
    let new = suggestion(person, words, name);
    let id = store.submit(&new, now(), 5).await.unwrap().request_id;
    let id = id.unwrap();
    if notify {
        assert!(store.set_notify(person, id, true).await.unwrap());
    }
    id
}

async fn suggest(db: &TestDatabase, person: &PersonRef, words: &str, notify: bool) -> i64 {
    suggest_as(db, person, words, notify, "").await
}

/// Leo's suggestion, of whose changes he asked to hear.
async fn followed(db: &TestDatabase) -> i64 {
    suggest(db, &leo(), "dark mode", true).await
}

fn to_status(status: RequestStatus) -> TriageChange {
    TriageChange {
        status: Some(status),
        ..TriageChange::default()
    }
}

async fn set_status(db: &TestDatabase, request_id: i64, status: RequestStatus) {
    let triaged = PostgresFeatureRequestTriage::new(db.pool())
        .triage(request_id, &to_status(status), "ana", now())
        .await;
    assert_eq!(triaged.unwrap().unwrap().after.status, status);
}

async fn claim(db: &TestDatabase, limit: usize) -> Vec<StatusNews> {
    let store = PostgresStatusNewsStore::new(db.pool());
    store.claim_status_news(limit).await.unwrap()
}

/// What a sweep has to send, and to whom.
async fn due(db: &TestDatabase) -> Vec<News> {
    let claimed = claim(db, 50).await.into_iter();
    claimed
        .map(|news| (news.person, news.request_id, news.status))
        .collect()
}

// --- the console's list and change ----------------------------------------------

#[tokio::test]
async fn the_list_is_newest_first_with_names_and_same_text_counts() {
    let db = TestDatabase::new().await;
    let first = suggest_as(&db, &leo(), "Dark mode, please", false, "Leo").await;
    let second = suggest_as(&db, &ana(), "dark mode please", false, "Ana").await;
    set_status(&db, first, RequestStatus::Planned).await;

    let triage = PostgresFeatureRequestTriage::new(db.pool());
    let page = triage.triage_page(None, 0, 10).await.unwrap();
    assert_eq!(page.total, 2);
    let listed: Vec<_> = page
        .entries
        .iter()
        .map(|e| (e.id, e.person_name.as_str(), e.same_text_elsewhere))
        .collect();
    assert_eq!(listed, [(second, "Ana", 1), (first, "Leo", 1)]);

    let planned = triage
        .triage_page(Some(RequestStatus::Planned), 0, 10)
        .await;
    let planned = planned.unwrap();
    let ids: Vec<_> = planned.entries.iter().map(|e| e.id).collect();
    assert_eq!((planned.total, ids), (1, vec![first]));
}

#[tokio::test]
async fn a_change_returns_the_row_before_and_after() {
    let db = TestDatabase::new().await;
    let original = suggest(&db, &leo(), "dark mode", false).await;
    let copy = suggest(&db, &ana(), "night mode", false).await;
    let change = TriageChange {
        status: Some(RequestStatus::Duplicate),
        admin_note: Some(Some("same as dark mode".to_owned())),
        duplicate_of: Some(Some(original)),
    };
    let at = now() + TimeDelta::hours(1);
    let triage = PostgresFeatureRequestTriage::new(db.pool());
    let triaged = triage.triage(copy, &change, "oidc:ana-sub", at).await;
    let triaged = triaged.unwrap().unwrap();
    assert_eq!(triaged.before.status, RequestStatus::New);
    let after = triaged.after;
    assert_eq!(after.status, RequestStatus::Duplicate);
    assert_eq!(after.duplicate_of, Some(original));
    assert_eq!(after.admin_note.as_deref(), Some("same as dark mode"));
    assert_eq!(after.updated_by.as_deref(), Some("oidc:ana-sub"));
    assert_eq!(after.updated_at, at);
}

#[tokio::test]
async fn an_unknown_row_or_duplicate_target_changes_nothing() {
    let db = TestDatabase::new().await;
    let mine = suggest(&db, &leo(), "dark mode", false).await;
    let triage = PostgresFeatureRequestTriage::new(db.pool());
    let of_nothing = TriageChange {
        duplicate_of: Some(Some(mine + 100)),
        ..to_status(RequestStatus::Duplicate)
    };
    for (id, change, refusal) in [
        (
            mine + 100,
            to_status(RequestStatus::Done),
            TriageRefusal::NotFound,
        ),
        (mine, of_nothing, TriageRefusal::UnknownDuplicate),
    ] {
        let refused = triage.triage(id, &change, "ana", now()).await.unwrap();
        assert_eq!(refused.unwrap_err(), refusal);
    }
    let page = triage.triage_page(None, 0, 10).await.unwrap();
    let statuses: Vec<_> = page.entries.iter().map(|e| e.status).collect();
    assert_eq!(statuses, [RequestStatus::New]);
}

// --- status news ------------------------------------------------------------------

#[tokio::test]
async fn one_message_per_status_change_to_an_author_who_asked() {
    let db = TestDatabase::new().await;
    let mine = followed(&db).await;
    // Nothing has changed yet.
    assert_eq!(due(&db).await, []);
    for status in [RequestStatus::Planned, RequestStatus::Done] {
        set_status(&db, mine, status).await;
        assert_eq!(due(&db).await, [(leo(), mine, status)]);
        assert_eq!(due(&db).await, []);
    }
}

#[tokio::test]
async fn no_message_without_the_yes() {
    let db = TestDatabase::new().await;
    let theirs = suggest(&db, &ana(), "light mode", false).await;
    set_status(&db, theirs, RequestStatus::Planned).await;
    assert_eq!(due(&db).await, []);
}

#[tokio::test]
async fn a_change_undone_before_the_sweep_sends_nothing() {
    let db = TestDatabase::new().await;
    let mine = followed(&db).await;
    set_status(&db, mine, RequestStatus::Planned).await;
    set_status(&db, mine, RequestStatus::New).await;
    assert_eq!(due(&db).await, []);
}

/// The sweep met closed direct messages: it records that and puts the claim back.
#[tokio::test]
async fn undeliverable_people_are_skipped_until_they_reopen() {
    let db = TestDatabase::new().await;
    let mine = followed(&db).await;
    set_status(&db, mine, RequestStatus::Planned).await;
    let store = PostgresStatusNewsStore::new(db.pool());
    for news in claim(&db, 50).await {
        store
            .record_undeliverable(&news.person, now())
            .await
            .unwrap();
        store.release(&news).await.unwrap();
    }
    let marked: DateTime<Utc> = db
        .value(format!(
            "SELECT undeliverable_at FROM notification_preference WHERE person_id = {}",
            person_id(&db, &leo()).await
        ))
        .await;
    assert_eq!(marked, now());
    // The next sweep does not even try.
    assert_eq!(due(&db).await, []);

    // `/notifications on` clears the mark; the change is then told once.
    let queue = PostgresNotificationQueue::new(db.pool());
    queue.set_enabled(&leo(), true).await.unwrap();
    assert_eq!(due(&db).await, [(leo(), mine, RequestStatus::Planned)]);
    assert_eq!(due(&db).await, []);
}

#[tokio::test]
async fn a_transient_failure_is_retried() {
    let db = TestDatabase::new().await;
    let mine = followed(&db).await;
    set_status(&db, mine, RequestStatus::Planned).await;
    let failed = claim(&db, 50).await.remove(0);
    let store = PostgresStatusNewsStore::new(db.pool());
    store.release(&failed).await.unwrap();
    assert_eq!(due(&db).await, [(leo(), mine, RequestStatus::Planned)]);
}

#[tokio::test]
async fn notifications_off_means_no_message() {
    let db = TestDatabase::new().await;
    let mine = followed(&db).await;
    let queue = PostgresNotificationQueue::new(db.pool());
    queue.set_enabled(&leo(), false).await.unwrap();
    set_status(&db, mine, RequestStatus::Planned).await;
    assert_eq!(due(&db).await, []);
}

#[tokio::test]
async fn nothing_is_sent_after_an_opt_out() {
    let db = TestDatabase::new().await;
    let mine = followed(&db).await;
    set_status(&db, mine, RequestStatus::Planned).await;
    opt_out(&db, &leo()).await;
    assert_eq!(due(&db).await, []);
}

#[tokio::test]
async fn nothing_is_sent_after_erasure() {
    let db = TestDatabase::new().await;
    let mine = followed(&db).await;
    set_status(&db, mine, RequestStatus::Planned).await;
    purge(&db, &leo()).await;
    assert_eq!(due(&db).await, []);
}

/// Answering No after Yes leaves `notified_status` set; only the opt-in guard keeps the change from
/// being announced.
#[tokio::test]
async fn no_message_after_yes_then_no() {
    let db = TestDatabase::new().await;
    let mine = followed(&db).await;
    let store = PostgresFeatureRequestStore::new(db.pool());
    assert!(store.set_notify(&leo(), mine, false).await.unwrap());
    set_status(&db, mine, RequestStatus::Planned).await;
    assert_eq!(due(&db).await, []);
}

/// The purge normally deletes the rows. If it ever missed them, the claim must skip them itself: the
/// row guard would drop the UPDATE, but rows picked and then dropped would fill every batch and
/// starve everyone else.
#[tokio::test]
async fn an_opted_out_persons_leftover_rows_neither_send_nor_block() {
    let db = TestDatabase::new().await;
    let theirs = followed(&db).await;
    let mine = suggest(&db, &ana(), "light mode", true).await;
    for id in [theirs, mine] {
        set_status(&db, id, RequestStatus::Planned).await;
    }
    let leo = person_id(&db, &leo()).await;
    db.run(format!(
        "ALTER TABLE person_opt_out DISABLE TRIGGER USER; \
         INSERT INTO person_opt_out (person_id) VALUES ({leo}); \
         ALTER TABLE person_opt_out ENABLE TRIGGER USER"
    ))
    .await;
    let claimed = claim(&db, 1).await;
    let claimed: Vec<_> = claimed.iter().map(|n| (&n.person, n.request_id)).collect();
    assert_eq!(claimed, [(&ana(), mine)]);
}

#[tokio::test]
async fn the_message_goes_to_the_account_the_suggestion_came_from() {
    let db = TestDatabase::new().await;
    let mine = followed(&db).await;
    // The same person on another platform, with a lower account id.
    let id = person_id(&db, &leo()).await;
    db.run(format!(
        "INSERT INTO person_platform_id (platform, platform_user_id, person_id) \
         VALUES ('another', 1, {id})"
    ))
    .await;
    set_status(&db, mine, RequestStatus::Planned).await;
    assert_eq!(due(&db).await, [(leo(), mine, RequestStatus::Planned)]);
}

/// While the first message is in flight the status moves on and another sweep claims and sends the
/// newer change.
#[tokio::test]
async fn a_late_put_back_does_not_undo_a_newer_claim() {
    let db = TestDatabase::new().await;
    let mine = followed(&db).await;
    set_status(&db, mine, RequestStatus::Planned).await;
    let stale = claim(&db, 10).await.remove(0);
    set_status(&db, mine, RequestStatus::Done).await;
    let newer = claim(&db, 10).await.remove(0);
    assert_eq!(newer.status, RequestStatus::Done);
    let store = PostgresStatusNewsStore::new(db.pool());
    store.release(&stale).await.unwrap();
    assert_eq!(due(&db).await, []);
}
