//! Console sign-in records against a real database.
//!
//! The unit tests run the flow over in-memory stores; these assert the same contract survives the
//! real schema: a login is consumed once, a session's `bytea` and `text[]` columns round-trip,
//! revoked and idle sessions are not live, and `config_audit.operator_display` is written while the
//! append-only trigger still refuses UPDATE and DELETE.
use std::collections::BTreeSet;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    admin::{
        audit::{ChangeRecordStore, applied},
        auth::Actor,
        oidc::store::{
            ADMIN_PURPOSE, LoginRecord, LoginStore, RefreshedTokens, SessionRecord, SessionStore,
        },
    },
    ports::configuration::ConfigurationStore,
};
use cyberfriend_postgres::{
    admin_postgres::PostgresChangeRecord,
    admin_session_postgres::{PostgresLoginStore, PostgresSessionStore},
    config_postgres::PostgresConfigurationStore,
};

use crate::{
    seeds::{refusal, september},
    support::TestDatabase,
};

const EMAIL: &str = "ana@cyberdyne.test";

fn now() -> DateTime<Utc> {
    september(1, 12)
}

fn idle() -> TimeDelta {
    TimeDelta::hours(12)
}

fn minutes(count: i64) -> DateTime<Utc> {
    now() + TimeDelta::minutes(count)
}

fn person() -> Actor {
    Actor {
        name: "oidc:ana-sub".to_owned(),
        display: Some(EMAIL.to_owned()),
    }
}

fn login(state_hash: &str, expires_at: DateTime<Utc>) -> LoginRecord {
    LoginRecord {
        state_hash: state_hash.to_owned(),
        nonce_hash: "n1".to_owned(),
        verifier_enc: b"\x00sealed-verifier".to_vec(),
        binding_hash: "b1".to_owned(),
        expires_at,
        purpose: ADMIN_PURPOSE.to_owned(),
        link_code_hash: None,
        max_age: None,
    }
}

fn session() -> SessionRecord {
    SessionRecord {
        id_hash: "h1".to_owned(),
        sub: "ana-sub".to_owned(),
        email: Some(EMAIL.to_owned()),
        roles: vec!["admin".to_owned(), "operator".to_owned()],
        access_token_enc: b"\x01access".to_vec(),
        refresh_token_enc: Some(b"\x02refresh".to_vec()),
        id_token_enc: b"\x03id".to_vec(),
        access_expires_at: minutes(15),
        created_at: now(),
        last_seen_at: now(),
        expires_at: now() + TimeDelta::days(30),
        revoked_at: None,
    }
}

fn refreshed(at: DateTime<Utc>) -> RefreshedTokens {
    RefreshedTokens {
        roles: vec!["operator".to_owned()],
        access_token_enc: b"\x11new-access".to_vec(),
        refresh_token_enc: Some(b"\x12new-refresh".to_vec()),
        id_token_enc: b"\x03id".to_vec(),
        access_expires_at: at + TimeDelta::minutes(15),
        expires_at: at + TimeDelta::days(30),
    }
}

/// A store holding [`session`].
async fn signed_in(db: &TestDatabase) -> PostgresSessionStore {
    let sessions = PostgresSessionStore::new(db.pool());
    sessions.create(session()).await.unwrap();
    sessions
}

async fn states(db: &TestDatabase) -> BTreeSet<String> {
    let states: Vec<String> = db.values("SELECT state_hash FROM admin_login").await;
    states.into_iter().collect()
}

#[tokio::test]
async fn a_login_is_consumed_exactly_once() {
    let db = TestDatabase::new().await;
    let logins = PostgresLoginStore::new(db.pool());
    // Every column, the ones only a user's sign-in sets included.
    let of_a_user = LoginRecord {
        purpose: "user".to_owned(),
        link_code_hash: Some("c1".to_owned()),
        max_age: Some(0),
        ..login("s2", minutes(10))
    };
    for record in [login("s1", minutes(10)), of_a_user] {
        logins.begin(record.clone(), now()).await.unwrap();
        let state = &record.state_hash;
        let first = logins.consume(state, now()).await.unwrap();
        assert_eq!(first.as_ref(), Some(&record));
        assert_eq!(logins.consume(state, now()).await.unwrap(), None);
    }
}

#[tokio::test]
async fn an_expired_login_is_not_consumed() {
    let db = TestDatabase::new().await;
    let logins = PostgresLoginStore::new(db.pool());
    logins
        .begin(login("s1", now()), minutes(-10))
        .await
        .unwrap();
    assert_eq!(logins.consume("s1", now()).await.unwrap(), None);
}

#[tokio::test]
async fn old_logins_are_dropped_when_a_new_one_begins() {
    let db = TestDatabase::new().await;
    let logins = PostgresLoginStore::new(db.pool());
    let ago = |days| now() - TimeDelta::days(days);
    logins.begin(login("old", ago(2)), ago(3)).await.unwrap();
    logins
        .begin(login("new", minutes(10)), now())
        .await
        .unwrap();
    assert_eq!(states(&db).await, BTreeSet::from(["new".to_owned()]));
}

/// `/auth/login` is public: the table holds at most ten minutes of it.
#[tokio::test]
async fn used_and_expired_logins_are_dropped_at_once() {
    let db = TestDatabase::new().await;
    let logins = PostgresLoginStore::new(db.pool());
    logins
        .begin(login("used", minutes(10)), now())
        .await
        .unwrap();
    logins.consume("used", now()).await.unwrap();
    for (state, expires_at) in [("expired", minutes(1)), ("live", minutes(12))] {
        logins.begin(login(state, expires_at), now()).await.unwrap();
    }
    logins
        .begin(login("new", minutes(10)), minutes(2))
        .await
        .unwrap();
    let expected = BTreeSet::from(["live".to_owned(), "new".to_owned()]);
    assert_eq!(states(&db).await, expected);
}

#[tokio::test]
async fn a_session_round_trips() {
    let db = TestDatabase::new().await;
    let sessions = signed_in(&db).await;
    let live = sessions.live("h1", now(), idle()).await.unwrap();
    assert_eq!(live, Some(session()));
    let other = sessions.live("other", now(), idle()).await.unwrap();
    assert_eq!(other, None);
}

#[tokio::test]
async fn an_idle_or_expired_session_is_not_live() {
    let db = TestDatabase::new().await;
    let sessions = signed_in(&db).await;
    let too_late = now() + idle() + TimeDelta::seconds(1);
    let live = sessions.live("h1", too_late, idle()).await.unwrap();
    assert_eq!(live, None);
    let month = now() + TimeDelta::days(30);
    sessions
        .touch("h1", month - TimeDelta::hours(1))
        .await
        .unwrap();
    let live = sessions.live("h1", month, idle()).await.unwrap();
    assert_eq!(live, None);
    // It was seen an hour ago: it is the 30 days that ended it.
    let just_before = month - TimeDelta::seconds(1);
    let live = sessions.live("h1", just_before, idle()).await.unwrap();
    assert!(live.is_some());
}

#[tokio::test]
async fn a_refresh_replaces_the_tokens() {
    let db = TestDatabase::new().await;
    let sessions = signed_in(&db).await;
    let later = minutes(14);
    let stored = sessions.refreshed("h1", refreshed(later), later).await;
    assert!(stored.unwrap());
    let new = refreshed(later);
    let expected = SessionRecord {
        roles: new.roles,
        access_token_enc: new.access_token_enc,
        refresh_token_enc: new.refresh_token_enc,
        id_token_enc: new.id_token_enc,
        access_expires_at: new.access_expires_at,
        expires_at: new.expires_at,
        last_seen_at: later,
        ..session()
    };
    let live = sessions.live("h1", later, idle()).await.unwrap();
    assert_eq!(live, Some(expected));
}

#[tokio::test]
async fn a_refresh_after_sign_out_writes_nothing() {
    let db = TestDatabase::new().await;
    let sessions = signed_in(&db).await;
    sessions.revoke("h1", now()).await.unwrap();
    let stored = sessions.refreshed("h1", refreshed(now()), now()).await;
    assert!(!stored.unwrap());
    let kept: Vec<u8> = db
        .value("SELECT refresh_token_enc FROM admin_session")
        .await;
    assert_eq!(kept, b"\x02refresh");
}

#[tokio::test]
async fn a_revoked_session_is_returned_once_and_never_live_again() {
    let db = TestDatabase::new().await;
    let sessions = signed_in(&db).await;
    let revoked = sessions.revoke("h1", now()).await.unwrap().unwrap();
    assert_eq!(revoked.id_token_enc, b"\x03id");
    assert_eq!(sessions.revoke("h1", now()).await.unwrap(), None);
    let live = sessions.live("h1", now(), idle()).await.unwrap();
    assert_eq!(live, None);
}

// --- the change record -------------------------------------------------

/// A record in which the signed-in person changed one setting.
async fn with_a_change(db: &TestDatabase) -> PostgresChangeRecord {
    let record = PostgresChangeRecord::new(db.pool());
    let change = applied(&person(), "retention_days", Some("30"), Some("90"));
    record.record(&change.unwrap(), None).await.unwrap();
    record
}

#[tokio::test]
async fn a_signed_in_change_is_recorded_with_the_email() {
    let db = TestDatabase::new().await;
    let record = with_a_change(&db).await;
    let entries = record.recent(100).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].operator, "oidc:ana-sub");
    assert_eq!(entries[0].operator_display.as_deref(), Some(EMAIL));
}

#[tokio::test]
async fn a_setting_stored_after_sign_in_carries_the_email() {
    let db = TestDatabase::new().await;
    let store = PostgresConfigurationStore::new(db.pool());
    let Actor { name, display } = person();
    let (key, display) = ("ask_min_confidence", display.as_deref());
    store.put(key, "0.7", &name, display).await.unwrap();
    store
        .record_refusal("discord_token", &name, "no", display)
        .await
        .unwrap();
    store.clear(key, &name, display).await.unwrap();
    let record = PostgresChangeRecord::new(db.pool());
    let entries = record.recent(100).await.unwrap();
    let shown: Vec<_> = entries
        .iter()
        .map(|entry| entry.operator_display.as_deref())
        .collect();
    assert_eq!(shown, [Some(EMAIL); 3]);
}

#[tokio::test]
async fn the_record_is_still_append_only_after_0031() {
    let db = TestDatabase::new().await;
    let record = with_a_change(&db).await;
    for statement in [
        "UPDATE config_audit SET operator_display = 'someone@else'",
        "UPDATE config_audit SET operator = 'oidc:mallory'",
        "DELETE FROM config_audit",
    ] {
        let message = refusal(&db, statement).await;
        assert!(message.contains("append-only"), "{statement}: {message}");
        let entries = record.recent(100).await.unwrap();
        assert_eq!(entries.len(), 1, "{statement}");
        assert_eq!(entries[0].operator_display.as_deref(), Some(EMAIL));
    }
}
