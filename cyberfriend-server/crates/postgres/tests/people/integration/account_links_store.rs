//! Linking a CyberdyneAuth subject to a person, and user sessions.
//!
//! A link is made in one transaction with the code's redemption, only for the consented email's HMAC
//! and an unused, unexpired, unsuperseded code; one subject belongs to one person; a relink or
//! \[Unlink\] ends the subject's user sessions; the bot finds the links nobody has been told about;
//! and opt-out and "delete everything" remove the user sessions with the link.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    admin::user::store::{RefreshedUserTokens, UserSessionRecord, UserSessionStore},
    domain::identity::PersonRef,
    ports::{
        accounts::{
            AccountStore, DiscordProfile, LinkNotice, LinkOutcome, NewLink, ProvisioningLimits,
        },
        feature_requests::{
            FeatureRequestStore, NewSuggestion, SourceKind, StoreVerdict, SuggestionSource,
        },
    },
};
use cyberfriend_postgres::{
    accounts_postgres::PostgresAccountStore,
    feature_requests_postgres::PostgresFeatureRequestStore,
    user_session_postgres::PostgresUserSessionStore,
};

use super::accounts_store::{CODES_PER_DAY, code_ttl};
use crate::{
    seeds::{digest, discord, opt_out, person_id, purge, september},
    support::TestDatabase,
};

const HINT: &str = "l***@example.com";

fn now() -> DateTime<Utc> {
    september(26, 12)
}

fn leo() -> PersonRef {
    discord(9201)
}

fn ana() -> PersonRef {
    discord(9202)
}

fn email(person: &PersonRef) -> String {
    format!("{}@example.com", person.platform_user_id)
}

fn email_hmac(email: &str) -> Vec<u8> {
    digest(&["key", email])
}

async fn consent(store: &PostgresAccountStore, person: &PersonRef, email: &str) {
    let limits = ProvisioningLimits::default();
    let reserved = store
        .reserve(person, &email_hmac(email), 1, now(), &limits)
        .await;
    assert!(reserved.unwrap().granted());
}

async fn issue(store: &PostgresAccountStore, person: &PersonRef, code: &str) {
    let issued = store
        .issue_link_code(person, &digest(&[code]), now(), code_ttl(), CODES_PER_DAY)
        .await;
    assert_eq!(issued.unwrap().retry_at, None);
}

async fn consent_and_code(store: &PostgresAccountStore, person: &PersonRef, code: &str) {
    consent(store, person, &email(person)).await;
    issue(store, person, code).await;
}

async fn link_at(
    store: &PostgresAccountStore,
    (code, email, sub): (&str, &str, &str),
    at: DateTime<Utc>,
) -> LinkOutcome {
    let new = NewLink {
        code_sha256: digest(&[code]),
        email_hmac: email_hmac(email),
        issuer: "https://auth.example.com".to_owned(),
        sub: sub.to_owned(),
        email_hint: HINT.to_owned(),
    };
    store.link(&new, at).await.unwrap()
}

/// Leo's code `c1`, linked to `sub`.
async fn with_leo_linked(store: &PostgresAccountStore, sub: &str) {
    consent_and_code(store, &leo(), "c1").await;
    let linked = link_at(store, ("c1", &email(&leo()), sub), now()).await;
    assert_eq!(linked, LinkOutcome::Linked);
}

fn session(id_hash: &str, sub: &str) -> UserSessionRecord {
    UserSessionRecord {
        id_hash: id_hash.to_owned(),
        sub: sub.to_owned(),
        email: None,
        access_token_enc: b"a".to_vec(),
        refresh_token_enc: Some(b"r".to_vec()),
        id_token_enc: b"i".to_vec(),
        access_expires_at: now() + TimeDelta::minutes(15),
        created_at: now(),
        last_seen_at: now(),
        expires_at: now() + TimeDelta::days(30),
        fresh_auth_at: Some(now()),
        revoked_at: None,
    }
}

async fn person_of(store: &PostgresAccountStore, sub: &str) -> Option<PersonRef> {
    store.linked_person(sub).await.unwrap()
}

// --- linking --------------------------------------------------------------------

#[tokio::test]
async fn a_code_links_its_person_once() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    consent_and_code(&store, &leo(), "c1").await;
    let address = email(&leo());
    for (minute, expected) in [(1, LinkOutcome::Linked), (2, LinkOutcome::BadCode)] {
        let at = now() + TimeDelta::minutes(minute);
        let outcome = link_at(&store, ("c1", &address, "sub-leo"), at).await;
        assert_eq!(outcome, expected);
    }
    assert_eq!(person_of(&store, "sub-leo").await, Some(leo()));
    assert_eq!(person_of(&store, "sub-unknown").await, None);
    let hint: String = db.value("SELECT email_hint FROM person_account_link").await;
    assert_eq!(hint, HINT);
}

#[tokio::test]
async fn another_email_links_nothing_and_leaves_the_code_usable() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    consent_and_code(&store, &leo(), "c1").await;
    let mallory = ("c1", "mallory@example.com", "sub-m");
    let refused = link_at(&store, mallory, now()).await;
    assert_eq!(refused, LinkOutcome::OtherEmail);
    assert_eq!(person_of(&store, "sub-m").await, None);
    let owner = link_at(&store, ("c1", &email(&leo()), "sub-leo"), now()).await;
    assert_eq!(owner, LinkOutcome::Linked);
}

#[tokio::test]
async fn an_ended_code_links_nothing() {
    let a_minute_later = now() + TimeDelta::minutes(1);
    let too_late = now() + code_ttl() + TimeDelta::seconds(1);
    for (case, code, at) in [
        ("expired", "c1", too_late),
        ("superseded", "c1", a_minute_later),
        ("unknown", "nope", a_minute_later),
    ] {
        let db = TestDatabase::new().await;
        let store = PostgresAccountStore::new(db.pool());
        consent_and_code(&store, &leo(), "c1").await;
        if case == "superseded" {
            issue(&store, &leo(), "c2").await;
        }
        let outcome = link_at(&store, (code, &email(&leo()), "sub-leo"), at).await;
        assert_eq!(outcome, LinkOutcome::BadCode, "{case}");
        assert_eq!(person_of(&store, "sub-leo").await, None, "{case}");
    }
}

#[tokio::test]
async fn one_subject_is_linked_to_one_person() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    with_leo_linked(&store, "shared-sub").await;
    consent(&store, &ana(), &email(&leo())).await;
    issue(&store, &ana(), "c2").await;
    let taken = link_at(&store, ("c2", &email(&leo()), "shared-sub"), now()).await;
    assert_eq!(taken, LinkOutcome::SubjectTaken);
    assert_eq!(person_of(&store, "shared-sub").await, Some(leo()));
}

/// Two people linking one subject at the same time: neither sees the other's link, and the unique
/// `sub` refuses the second. Nothing of the refused one is written, so its code still works.
#[tokio::test]
async fn a_subject_taken_while_linking_writes_nothing() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    consent_and_code(&store, &leo(), "c1").await;
    consent_and_code(&store, &ana(), "c2").await;
    let leos = person_id(&db, &leo()).await;
    let mut first = db.begin().await.unwrap();
    sqlx::query("INSERT INTO person_account_link (person_id, issuer, sub) VALUES ($1, 'i', 's')")
        .bind(leos)
        .execute(&mut *first)
        .await
        .unwrap();
    let address = email(&ana());
    let second = link_at(&store, ("c2", &address, "s"), now());
    let let_go_when_it_waits = async {
        let waiting = "pg_stat_activity WHERE datname = current_database() \
                       AND wait_event_type = 'Lock'";
        while db.count(waiting).await < 1 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        first.commit().await.unwrap();
    };
    let (second, ()) = tokio::join!(second, let_go_when_it_waits);
    assert_eq!(second, LinkOutcome::SubjectTaken);
    assert_eq!(person_of(&store, "s").await, Some(leo()));
    let own = link_at(&store, ("c2", &address, "sub-ana"), now()).await;
    assert_eq!(own, LinkOutcome::Linked);
}

#[tokio::test]
async fn a_relink_ends_the_old_accounts_sessions() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    let sessions = PostgresUserSessionStore::new(db.pool());
    with_leo_linked(&store, "old-sub").await;
    sessions.create(session("h-old", "old-sub")).await.unwrap();
    issue(&store, &leo(), "c2").await;
    let relinked = link_at(&store, ("c2", &email(&leo()), "new-sub"), now()).await;
    assert_eq!(relinked, LinkOutcome::Linked);
    assert_eq!(person_of(&store, "old-sub").await, None);
    assert_eq!(person_of(&store, "new-sub").await, Some(leo()));
    let live = "user_session WHERE sub = 'old-sub' AND revoked_at IS NULL";
    assert_eq!(db.count(live).await, 0);
}

#[tokio::test]
async fn unlinking_ends_the_subjects_sessions() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    let sessions = PostgresUserSessionStore::new(db.pool());
    with_leo_linked(&store, "sub-leo").await;
    sessions.create(session("h1", "sub-leo")).await.unwrap();
    assert!(store.unlink(&leo()).await.unwrap());
    assert!(!store.unlink(&leo()).await.unwrap());
    assert_eq!(person_of(&store, "sub-leo").await, None);
    let live = sessions.live("h1", now(), TimeDelta::hours(12)).await;
    assert_eq!(live.unwrap(), None);
}

#[tokio::test]
async fn each_link_is_announced_once() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    with_leo_linked(&store, "sub-leo").await;
    consent_and_code(&store, &ana(), "c2").await;
    let later = now() + TimeDelta::seconds(1);
    link_at(&store, ("c2", &email(&ana()), "sub-ana"), later).await;

    let notices = store.unannounced_links(10).await.unwrap();
    let notice = |person, sub: &str| LinkNotice {
        person,
        sub: sub.to_owned(),
        email_hint: HINT.to_owned(),
    };
    let anas = notice(ana(), "sub-ana");
    assert_eq!(notices, [notice(leo(), "sub-leo"), anas.clone()]);
    // Ana's direct message fails this time.
    store.mark_announced(&notices[0], now()).await.unwrap();
    // Only the one not yet told.
    assert_eq!(store.unannounced_links(10).await.unwrap(), [anas]);
}

/// The "not you? \[Unlink\]" message matters most when the account changes.
#[tokio::test]
async fn a_relink_to_a_new_account_is_announced_again() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    with_leo_linked(&store, "old-sub").await;
    let first = store.unannounced_links(10).await.unwrap();
    store.mark_announced(&first[0], now()).await.unwrap();
    assert!(store.unannounced_links(10).await.unwrap().is_empty());
    issue(&store, &leo(), "c2").await;
    let later = now() + TimeDelta::minutes(1);
    link_at(&store, ("c2", &email(&leo()), "new-sub"), later).await;
    let expected = LinkNotice {
        person: leo(),
        sub: "new-sub".to_owned(),
        email_hint: HINT.to_owned(),
    };
    assert_eq!(store.unannounced_links(10).await.unwrap(), [expected]);
}

#[tokio::test]
async fn announcing_twice_keeps_the_first_time() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    with_leo_linked(&store, "sub-leo").await;
    let notice = store.unannounced_links(10).await.unwrap().remove(0);
    for at in [now(), now() + TimeDelta::hours(1)] {
        store.mark_announced(&notice, at).await.unwrap();
    }
    let told: DateTime<Utc> = db
        .value("SELECT notified_at FROM person_account_link")
        .await;
    assert_eq!(told, now());
}

#[tokio::test]
async fn a_live_code_names_its_holder_without_using_it() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    consent_and_code(&store, &leo(), "c1").await;
    db.run("UPDATE person SET display_name = 'Leo'").await;
    let profile = DiscordProfile {
        person: leo(),
        display_name: "Leo".to_owned(),
    };
    let holder = |code: &'static str, at| {
        let store = &store;
        async move { store.code_holder(&digest(&[code]), at).await.unwrap() }
    };
    assert_eq!(holder("c1", now()).await.as_ref(), Some(&profile));
    assert_eq!(holder("c1", now() + code_ttl()).await, None);
    assert_eq!(holder("nope", now()).await, None);
    let linked = link_at(&store, ("c1", &email(&leo()), "sub-leo"), now()).await;
    assert_eq!(linked, LinkOutcome::Linked);
    // A used code names nobody.
    assert_eq!(holder("c1", now()).await, None);
    let linked = store.linked_profile("sub-leo").await.unwrap();
    assert_eq!(linked, Some(profile));
    assert_eq!(store.linked_profile("sub-unknown").await.unwrap(), None);
}

// --- user sessions ------------------------------------------------------------------

#[tokio::test]
async fn a_user_session_is_created_refreshed_and_revoked() {
    let db = TestDatabase::new().await;
    let sessions = PostgresUserSessionStore::new(db.pool());
    sessions.create(session("h1", "sub-leo")).await.unwrap();
    let idle = TimeDelta::hours(12);
    let live = sessions.live("h1", now(), idle).await.unwrap();
    assert_eq!(live, Some(session("h1", "sub-leo")));

    let soon = now() + TimeDelta::minutes(1);
    let refreshed = RefreshedUserTokens {
        access_token_enc: b"a2".to_vec(),
        refresh_token_enc: Some(b"r2".to_vec()),
        id_token_enc: b"i2".to_vec(),
        access_expires_at: now() + TimeDelta::minutes(30),
        expires_at: now() + TimeDelta::days(31),
    };
    let stored = sessions.refreshed("h1", refreshed.clone(), soon).await;
    assert!(stored.unwrap());
    let expected = UserSessionRecord {
        access_token_enc: b"a2".to_vec(),
        refresh_token_enc: Some(b"r2".to_vec()),
        id_token_enc: b"i2".to_vec(),
        access_expires_at: refreshed.access_expires_at,
        expires_at: refreshed.expires_at,
        last_seen_at: soon,
        ..session("h1", "sub-leo")
    };
    let live = sessions.live("h1", soon, idle).await.unwrap();
    assert_eq!(live, Some(expected));
    let next_day = now() + TimeDelta::hours(13);
    assert_eq!(sessions.live("h1", next_day, idle).await.unwrap(), None);

    sessions.create(session("h2", "sub-leo")).await.unwrap();
    let revoked = sessions.revoke_subject("sub-leo", now()).await.unwrap();
    assert_eq!(revoked, 2);
    assert_eq!(sessions.revoke("h1", now()).await.unwrap(), None);
    let stored = sessions.refreshed("h1", refreshed, now()).await;
    assert!(!stored.unwrap());
}

// --- purge -------------------------------------------------------------------------

#[tokio::test]
async fn purge_and_opt_out_end_the_persons_user_sessions() {
    for opting_out in [false, true] {
        let db = TestDatabase::new().await;
        let store = PostgresAccountStore::new(db.pool());
        let sessions = PostgresUserSessionStore::new(db.pool());
        with_leo_linked(&store, "sub-leo").await;
        consent_and_code(&store, &ana(), "c2").await;
        link_at(&store, ("c2", &email(&ana()), "sub-ana"), now()).await;
        for (id_hash, sub) in [
            ("h-leo", "sub-leo"),
            ("h-ana", "sub-ana"),
            ("h-unlinked", "sub-nobody"),
        ] {
            sessions.create(session(id_hash, sub)).await.unwrap();
        }
        if opting_out {
            opt_out(&db, &leo()).await;
        } else {
            purge(&db, &leo()).await;
        }
        let remaining: Vec<String> = db.values("SELECT sub FROM user_session ORDER BY sub").await;
        assert_eq!(remaining, ["sub-ana", "sub-nobody"], "{opting_out}");
        assert_eq!(person_of(&store, "sub-leo").await, None, "{opting_out}");
        assert_eq!(person_of(&store, "sub-ana").await, Some(ana()));
    }
}

#[tokio::test]
async fn a_web_suggestion_is_stored_as_web() {
    let db = TestDatabase::new().await;
    let store = PostgresFeatureRequestStore::new(db.pool());
    let suggestion = NewSuggestion {
        person: leo(),
        text: "a dark mode".to_owned(),
        normalized_hash: digest(&["a dark mode"]),
        language: None,
        source: SuggestionSource {
            kind: SourceKind::Web,
            platform: "web".to_owned(),
            guild_id: None,
            channel_id: None,
        },
        display_name: String::new(),
    };
    let stored = store.submit(&suggestion, now(), 5).await.unwrap();
    assert_eq!(stored.verdict, StoreVerdict::Stored);
    let kind: String = db.value("SELECT source_kind FROM feature_request").await;
    assert_eq!(kind, "web");
}
