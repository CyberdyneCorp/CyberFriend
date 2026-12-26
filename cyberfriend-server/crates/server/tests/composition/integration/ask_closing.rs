//! Closing an obligation, with a tick or by saying so.
//!
//! Messages, reactions and the state pass go through ingest as it is composed. Whose tick counts is
//! a join condition, what may be read is a WHERE clause, and the spelling of an emoji has to be the
//! one the closing statement compares against.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_adapters::discord::events::{Emoji, Reaction};
use cyberfriend_core::{
    app::{
        ask::{AskService, CorrectionRequest},
        asks::{
            corrections::CorrectionService,
            model::{CorrectionOutcome, CorrectionResolution, ObligationRequest},
            ports::AskStore,
        },
        clock::fixed_clock,
        ingest::Deletion,
    },
    domain::identity::{PersonRef, Viewer},
    ports::acl::AclResolver,
    testing::{ask_extractor::StubExtractor, builders::extracted},
};
use cyberfriend_postgres::asks_postgres::PostgresAskStore;
use cyberfriend_server::{
    composition::{AskParts, GuildReaders, ask_policy, build_ask_service},
    entrypoints::ingest::Ingest,
};

use super::support::{ALICE, BOB, CARA, TestDatabase, capture, message, moment, process, viewer};
use crate::support::{Answers, GENERAL, LEADERSHIP, person, readers, settings};

const ASKING: &str = "@bob can you review the migration?";

fn asked_at() -> DateTime<Utc> {
    moment("2026-09-10T09:00:00Z")
}

fn reacted_at() -> DateTime<Utc> {
    asked_at() + TimeDelta::minutes(5)
}

/// Discord's answer, pinned. What matters is that whatever it is gets bound into the SQL.
struct Pinned;

#[async_trait]
impl AclResolver for Pinned {
    async fn resolve_viewer(&self, person: &PersonRef) -> anyhow::Result<Viewer> {
        Ok(match person.platform_user_id {
            ALICE => viewer(ALICE, &[GENERAL, LEADERSHIP]),
            BOB => viewer(BOB, &[GENERAL]),
            nobody => viewer(nobody, &[]),
        })
    }
}

struct Closing {
    db: TestDatabase,
    ingest: Ingest,
    asks: AskService,
    store: Arc<PostgresAskStore>,
}

/// Alice has asked Bob for something, in `place`; also gives the key of that ask.
async fn seeded(place: i64) -> (Closing, String) {
    let db = TestDatabase::new().await;
    let extractor = Arc::new(StubExtractor::asks([extracted()]));
    let ingest = process(&db, &extractor, reacted_at());
    let store = Arc::new(PostgresAskStore::new(db.pool()));
    let policy = ask_policy(&settings(&[])).unwrap();
    let pinned = GuildReaders {
        acl: Arc::new(Pinned),
        ..readers()
    };
    let clock = fixed_clock(reacted_at());
    let asks = build_ask_service(pinned, Answers::saying(""), AskParts::default(), clock)
        .with_corrections(Arc::new(CorrectionService::new(store.clone(), policy)));
    capture(&ingest, [message(10, ALICE, ASKING, place, asked_at())]).await;
    let key = db.value("SELECT ask_key FROM ask").await;
    let closing = Closing {
        db,
        ingest,
        asks,
        store,
    };
    (closing, key)
}

impl Closing {
    async fn react(&self, who: i64, emoji: &str, custom_id: Option<i64>) {
        let reaction = Reaction {
            message_id: 10,
            user_id: who,
            emoji: Emoji {
                id: custom_id,
                name: Some(emoji.to_owned()),
            },
        };
        self.ingest
            .handler
            .on_reaction_add(&reaction)
            .await
            .unwrap();
    }

    async fn refresh(&self) {
        let state = &self.ingest.asks.as_ref().unwrap().state;
        state
            .refresh(asked_at() + TimeDelta::hours(1))
            .await
            .unwrap();
    }

    async fn status(&self) -> String {
        self.db.value("SELECT status FROM ask").await
    }

    async fn outstanding(&self) -> i64 {
        let request = ObligationRequest::default();
        let bob = viewer(BOB, &[GENERAL]);
        self.store.count_outstanding(&bob, &request).await.unwrap()
    }

    async fn says(
        &self,
        who: i64,
        key: &str,
        resolution: CorrectionResolution,
    ) -> CorrectionOutcome {
        let request = CorrectionRequest {
            actor: person(who),
            ask_key: key.to_owned(),
            resolution,
        };
        self.asks.correct(&request).await.unwrap()
    }

    async fn menu(&self, who: i64) -> Vec<String> {
        let offered = self.asks.correctable(&person(who), 25).await.unwrap();
        offered
            .into_iter()
            .map(|reported| reported.ask.key)
            .collect()
    }
}

// --- the addressee's tick -----------------------------------------------------------------------

#[tokio::test]
async fn the_addressees_tick_closes_the_ask_through_real_sql() {
    let (closing, _) = seeded(GENERAL).await;
    assert_eq!(closing.status().await, "open");
    closing.react(BOB, "✅", None).await;
    closing.refresh().await;
    assert_eq!(closing.status().await, "answered");
    assert_eq!(closing.outstanding().await, 0);
}

#[tokio::test]
async fn the_close_records_the_event_that_produced_it() {
    let (closing, _) = seeded(GENERAL).await;
    closing.react(BOB, "✅", None).await;
    closing.refresh().await;
    let by: String = closing.db.value("SELECT closed_by FROM ask").await;
    let at: DateTime<Utc> = closing.db.value("SELECT closed_at FROM ask").await;
    assert_eq!((&*by, at), ("reaction", reacted_at()));
}

#[tokio::test]
async fn a_tick_from_anybody_else_closes_nothing() {
    let (closing, _) = seeded(GENERAL).await;
    closing.react(CARA, "✅", None).await;
    closing.react(ALICE, "✅", None).await;
    closing.refresh().await;
    assert_eq!(closing.status().await, "open");
    assert_eq!(closing.outstanding().await, 1);
}

#[tokio::test]
async fn the_same_reaction_twice_is_one_row_and_one_close() {
    let (closing, _) = seeded(GENERAL).await;
    for _ in 0..2 {
        closing.react(BOB, "✅", None).await;
        closing.refresh().await;
    }
    assert_eq!(closing.db.count("ask_reaction").await, 1);
    assert_eq!(closing.status().await, "answered");
}

/// Discord sends ☑ with or without the selector that makes it an emoji. Stored in the other
/// spelling, the row would never close anything.
#[tokio::test]
async fn the_spelling_a_gateway_records_is_one_the_close_matches() {
    let (closing, _) = seeded(GENERAL).await;
    closing.react(BOB, "\u{2611}", None).await;
    closing.refresh().await;
    assert_eq!(closing.status().await, "answered");
}

#[tokio::test]
async fn a_reaction_that_acknowledges_nothing_never_reaches_the_table() {
    let (closing, _) = seeded(GENERAL).await;
    closing.react(BOB, "👀", None).await;
    closing.react(BOB, "white_check_mark", Some(99)).await;
    closing.refresh().await;
    assert_eq!(closing.db.count("ask_reaction").await, 0);
    assert_eq!(closing.status().await, "open");
}

#[tokio::test]
async fn a_reaction_on_a_deleted_message_is_not_kept() {
    let (closing, _) = seeded(GENERAL).await;
    let deletion = Deletion {
        at: Some(asked_at() + TimeDelta::hours(1)),
        ..Deletion::default()
    };
    closing
        .ingest
        .service
        .handle_delete(10, &deletion)
        .await
        .unwrap();
    closing.react(BOB, "✅", None).await;
    assert_eq!(closing.db.count("ask_reaction").await, 0);
    assert_eq!(closing.outstanding().await, 0);
}

// --- the addressee's own word -------------------------------------------------------------------

#[tokio::test]
async fn the_addressee_closes_their_own_ask_from_discord() {
    let (closing, key) = seeded(GENERAL).await;
    let outcome = closing.says(BOB, &key, CorrectionResolution::Done).await;
    assert_eq!(outcome, CorrectionOutcome::Applied);
    assert_eq!(closing.outstanding().await, 0);
}

/// The model never raises again what a person dismissed. The row stays, and is not reported.
#[tokio::test]
async fn a_correction_outranks_every_later_extraction_pass() {
    let (closing, key) = seeded(GENERAL).await;
    closing
        .says(BOB, &key, CorrectionResolution::NotApplicable)
        .await;
    for _ in 0..2 {
        let again = message(10, ALICE, ASKING, GENERAL, asked_at());
        capture(&closing.ingest, [again]).await;
    }
    assert_eq!(closing.outstanding().await, 0);
    assert_eq!(closing.status().await, "open");
}

#[tokio::test]
async fn only_the_addressee_may_correct() {
    let (closing, key) = seeded(GENERAL).await;
    let outcome = closing.says(ALICE, &key, CorrectionResolution::Done).await;
    assert_ne!(outcome, CorrectionOutcome::Applied);
    assert_eq!(closing.outstanding().await, 1);
}

/// Bob cannot read that channel: a hidden ask and an invented one are the same to him. That the
/// surface shows one sentence for every refusal is tested with it.
#[tokio::test]
async fn a_correction_on_an_unreadable_ask_does_not_confirm_it_exists() {
    let (closing, key) = seeded(LEADERSHIP).await;
    let unreadable = closing.says(BOB, &key, CorrectionResolution::Done).await;
    let invented = "999:request:person:discord:2";
    let invented = closing
        .says(BOB, invented, CorrectionResolution::Done)
        .await;
    assert_eq!(unreadable, CorrectionOutcome::UnknownAsk);
    assert_eq!(invented, unreadable);
    let not_theirs = closing.says(ALICE, &key, CorrectionResolution::Done).await;
    assert_ne!(not_theirs, CorrectionOutcome::Applied);
}

/// Alice asked for it, which does not make it hers to close.
#[tokio::test]
async fn the_menu_is_scoped_by_the_same_predicate_the_answers_are() {
    let (closing, key) = seeded(GENERAL).await;
    assert_eq!(closing.menu(BOB).await, [key]);
    assert!(closing.menu(ALICE).await.is_empty());
    assert!(closing.menu(CARA).await.is_empty());
}

#[tokio::test]
async fn a_closed_ask_leaves_the_menu() {
    let (closing, key) = seeded(GENERAL).await;
    closing.react(BOB, "✅", None).await;
    closing.refresh().await;
    assert!(closing.menu(BOB).await.is_empty());
    let outcome = closing.says(BOB, &key, CorrectionResolution::Done).await;
    assert_eq!(outcome, CorrectionOutcome::Applied);
}
