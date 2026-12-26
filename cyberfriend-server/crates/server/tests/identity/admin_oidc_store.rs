//! The in-memory stores keep the promises of their ports.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_server::admin::oidc::store::{
    ADMIN_PURPOSE, InMemoryLoginStore, InMemorySessionStore, LoginRecord, LoginStore,
    RefreshedTokens, SessionRecord, SessionStore,
};

const NOW: DateTime<Utc> = DateTime::UNIX_EPOCH;
const IDLE: TimeDelta = TimeDelta::hours(12);

fn login(state: &str) -> LoginRecord {
    LoginRecord {
        state_hash: state.into(),
        nonce_hash: "n".into(),
        verifier_enc: vec![1],
        binding_hash: "b".into(),
        expires_at: NOW + TimeDelta::minutes(10),
        purpose: ADMIN_PURPOSE.into(),
        link_code_hash: None,
        max_age: None,
    }
}

fn session() -> SessionRecord {
    SessionRecord {
        id_hash: "id".into(),
        sub: "ana-sub".into(),
        email: None,
        roles: vec!["admin".into()],
        access_token_enc: vec![1],
        refresh_token_enc: Some(vec![2]),
        id_token_enc: vec![3],
        access_expires_at: NOW + TimeDelta::minutes(15),
        created_at: NOW,
        last_seen_at: NOW,
        expires_at: NOW + TimeDelta::days(30),
        revoked_at: None,
    }
}

#[tokio::test]
async fn a_login_is_consumed_once_and_only_before_it_expires() {
    let store = InMemoryLoginStore::default();
    store.begin(login("used"), NOW).await.unwrap();
    store.begin(login("late"), NOW).await.unwrap();
    assert_eq!(
        store.consume("used", NOW).await.unwrap(),
        Some(login("used"))
    );
    assert_eq!(store.consume("used", NOW).await.unwrap(), None);
    assert_eq!(store.consume("unknown", NOW).await.unwrap(), None);
    let later = NOW + TimeDelta::minutes(10);
    assert_eq!(store.consume("late", later).await.unwrap(), None);

    // Beginning another drops what was used or has expired.
    let next = LoginRecord {
        expires_at: later + TimeDelta::minutes(10),
        ..login("next")
    };
    store.begin(next, later).await.unwrap();
    let kept: Vec<String> = store.records.lock().await.keys().cloned().collect();
    assert_eq!(kept, ["next"]);
}

#[tokio::test]
async fn a_session_ends_when_idle_expired_or_revoked() {
    let store = InMemorySessionStore::default();
    store.create(session()).await.unwrap();
    let at = |moment| store.live("id", moment, IDLE);
    assert!(at(NOW).await.unwrap().is_some());
    assert!(at(NOW + IDLE).await.unwrap().is_none());
    store.touch("id", NOW + IDLE).await.unwrap();
    assert!(at(NOW + IDLE).await.unwrap().is_some());
    store.touch("id", NOW + TimeDelta::days(30)).await.unwrap();
    assert!(at(NOW + TimeDelta::days(30)).await.unwrap().is_none());

    let before = store.revoke("id", NOW).await.unwrap().unwrap();
    assert_eq!(before.revoked_at, None);
    assert!(at(NOW).await.unwrap().is_none());
    assert_eq!(store.revoke("id", NOW).await.unwrap(), None);
}

#[tokio::test]
async fn a_refresh_that_lost_to_a_sign_out_writes_nothing() {
    let store = InMemorySessionStore::default();
    store.create(session()).await.unwrap();
    let tokens = RefreshedTokens {
        roles: vec!["operator".into()],
        access_token_enc: vec![7],
        refresh_token_enc: None,
        id_token_enc: vec![9],
        access_expires_at: NOW + TimeDelta::hours(1),
        expires_at: NOW + TimeDelta::days(31),
    };
    let later = NOW + TimeDelta::minutes(5);
    assert!(store.refreshed("id", tokens.clone(), later).await.unwrap());
    let kept = store.records.lock().await["id"].clone();
    assert_eq!(
        (kept.roles, kept.last_seen_at),
        (tokens.roles.clone(), later)
    );
    assert_eq!((kept.refresh_token_enc, kept.created_at), (None, NOW));

    store.revoke("id", later).await.unwrap();
    let newer = RefreshedTokens {
        access_token_enc: vec![8],
        ..tokens
    };
    assert!(!store.refreshed("id", newer, later).await.unwrap());
    assert_eq!(store.records.lock().await["id"].access_token_enc, [7]);
}
