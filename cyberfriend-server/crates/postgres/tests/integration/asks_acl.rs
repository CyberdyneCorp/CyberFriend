//! Ask invariants that only a real database can prove.
//!
//! An ask that escapes its channel leaks more than the quote it came from, and a count that
//! includes an unreadable ask discloses the conversation just as surely. Also here: the state
//! transitions, which are SQL, and the tombstone rule, which spans two tables.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::asks::{
        model::{
            Addressee, Ask, AskKind, AskStatus, Correction, CorrectionOutcome,
            CorrectionResolution, ObligationRequest, StateRefresh, ask_key,
        },
        ports::AskStore,
        state::ACKNOWLEDGING_REACTIONS,
    },
    domain::identity::{ChannelRef, PersonRef},
};
use cyberfriend_postgres::asks_postgres::PostgresAskStore;

use super::support::{TestDatabase, moment, viewer};

const OPEN: i64 = 100;
const PRIVATE: i64 = 300;
const ALICE: i64 = 1;
const BOB: i64 = 2;
const CARA: i64 = 3;
const THREAD: i64 = 77;

fn person(id: i64) -> PersonRef {
    PersonRef::new("discord", id)
}

fn t0() -> DateTime<Utc> {
    moment("2026-09-10T09:00:00Z")
}

fn later() -> DateTime<Utc> {
    t0() + TimeDelta::minutes(5)
}

/// Any obligation, with the default thresholds.
fn any() -> ObligationRequest {
    ObligationRequest::default()
}

/// A request alice made of bob, in the open channel.
fn ask(source: i64) -> Ask {
    ask_of(source, AskKind::Request, Addressee::Person(person(BOB)))
}

fn ask_of(source: i64, kind: AskKind, addressee: Addressee) -> Ask {
    Ask {
        key: ask_key(source, kind, &addressee),
        source_message_id: source,
        channel: ChannelRef::new("discord", OPEN),
        requester: person(ALICE),
        addressee,
        kind,
        text: "review the migration".into(),
        confidence: 0.9,
        asked_at: t0(),
        status: AskStatus::Open,
        thread_id: None,
        closed_at: None,
        closed_by: None,
        ask_id: None,
    }
}

fn in_private(source: i64) -> Ask {
    Ask {
        channel: ChannelRef::new("discord", PRIVATE),
        ..ask(source)
    }
}

fn in_thread(source: i64) -> Ask {
    Ask {
        thread_id: Some(THREAD),
        ..ask(source)
    }
}

/// The store under test, over two channels and three people.
struct Asks {
    db: TestDatabase,
    store: PostgresAskStore,
}

impl Asks {
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        for channel in [OPEN, PRIVATE] {
            db.channel(channel).await;
        }
        for (id, name) in [(ALICE, "alice"), (BOB, "bob"), (CARA, "cara")] {
            db.person(&person(id), name).await;
        }
        let store = PostgresAskStore::new(db.pool());
        Self { db, store }
    }

    /// A message to hang asks on.
    async fn message(&self, id: i64, author: i64, channel: i64) {
        self.message_at(id, author, channel, t0(), None).await;
    }

    async fn message_at(
        &self,
        id: i64,
        author: i64,
        channel: i64,
        at: DateTime<Utc>,
        thread: Option<i64>,
    ) {
        sqlx::query(
            "INSERT INTO message (id, channel_id, author_person_id, content, created_at, thread_id) \
             SELECT $1, $2, person_id, 'can you review the migration?', $3, $4 \
             FROM person_platform_id WHERE platform = 'discord' AND platform_user_id = $5",
        )
        .bind(id)
        .bind(channel)
        .bind(at)
        .bind(thread)
        .bind(author)
        .execute(&*self.db)
        .await
        .unwrap();
    }

    async fn record(&self, source: i64, asks: &[Ask]) {
        self.store.record_asks(source, asks).await.unwrap();
    }

    /// The source messages of what is reported to this person reading these channels.
    async fn sources(&self, who: i64, channels: &[i64], request: &ObligationRequest) -> Vec<i64> {
        let who = viewer(&person(who), channels);
        let found = self.store.obligations(&who, request).await.unwrap();
        found.iter().map(|r| r.ask.source_message_id).collect()
    }

    async fn count(&self, who: i64, channels: &[i64], request: &ObligationRequest) -> i64 {
        let who = viewer(&person(who), channels);
        self.store.count_outstanding(&who, request).await.unwrap()
    }

    /// What bob has outstanding in the open channel.
    async fn bobs(&self) -> i64 {
        self.count(BOB, &[OPEN], &any()).await
    }

    async fn refresh(&self, now: DateTime<Utc>) -> StateRefresh {
        self.store
            .refresh_state(now, TimeDelta::days(21), &ACKNOWLEDGING_REACTIONS)
            .await
            .unwrap()
    }

    async fn react(&self, who: i64) {
        let closed = self
            .store
            .record_reaction(10, &person(who), "✅", later(), &[].into())
            .await
            .unwrap();
        assert_eq!(closed, 0, "nothing to acknowledge with was given");
    }

    async fn correct(
        &self,
        who: i64,
        key: &str,
        resolution: CorrectionResolution,
    ) -> CorrectionOutcome {
        let correction = Correction {
            ask_key: key.into(),
            by: person(who),
            resolution,
        };
        let who = viewer(&person(who), &[OPEN]);
        self.store
            .apply_correction(&who, &correction)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn asks_in_unreadable_channels_are_not_returned_or_counted() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.message(20, ALICE, PRIVATE).await;
    asks.record(10, &[ask(10)]).await;
    asks.record(20, &[in_private(20)]).await;

    assert_eq!(asks.sources(BOB, &[OPEN], &any()).await, [10]);
    assert_eq!(asks.count(BOB, &[OPEN], &any()).await, 1);
    assert_eq!(asks.count(BOB, &[OPEN, PRIVATE], &any()).await, 2);
}

/// An unconstrained query here would return every obligation in the server.
#[tokio::test]
async fn a_viewer_with_no_channels_reads_nothing() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.record(10, &[ask(10)]).await;

    assert!(asks.sources(BOB, &[], &any()).await.is_empty());
    assert_eq!(asks.count(BOB, &[], &any()).await, 0);
}

#[tokio::test]
async fn only_the_viewers_own_asks_are_returned() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.message(11, ALICE, OPEN).await;
    asks.record(10, &[ask(10)]).await;
    let caras = ask_of(11, AskKind::Request, Addressee::Person(person(CARA)));
    asks.record(11, &[caras]).await;

    assert_eq!(asks.sources(BOB, &[OPEN], &any()).await, [10]);
}

#[tokio::test]
async fn a_commitment_is_returned_to_the_person_who_made_it() {
    let asks = Asks::new().await;
    asks.message(10, BOB, OPEN).await;
    let promise = Ask {
        requester: person(BOB),
        ..ask_of(10, AskKind::Commitment, Addressee::Person(person(BOB)))
    };
    asks.record(10, &[promise]).await;

    let bob = viewer(&person(BOB), &[OPEN]);
    let found = asks.store.obligations(&bob, &any()).await.unwrap();
    let kinds: Vec<_> = found.iter().map(|r| r.ask.kind).collect();
    assert_eq!(kinds, [AskKind::Commitment]);

    let without = ObligationRequest {
        kinds: [AskKind::Request, AskKind::Question].into(),
        include_commitments: false,
        ..any()
    };
    assert!(asks.sources(BOB, &[OPEN], &without).await.is_empty());
}

#[tokio::test]
async fn a_group_ask_is_nobodys_personal_obligation() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    let team = ask_of(10, AskKind::Request, Addressee::group("the team"));
    asks.record(10, &[team]).await;
    assert_eq!(asks.bobs().await, 0);
}

#[tokio::test]
async fn a_deleted_source_message_stops_the_ask_being_reported() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.record(10, &[ask(10)]).await;
    assert_eq!(asks.bobs().await, 1);

    asks.db
        .run("UPDATE message SET deleted_at = now() WHERE id = 10")
        .await;
    assert!(asks.sources(BOB, &[OPEN], &any()).await.is_empty());
    assert_eq!(asks.bobs().await, 0);
}

#[tokio::test]
async fn recording_the_same_asks_twice_does_not_duplicate() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.record(10, &[ask(10)]).await;
    asks.record(10, &[ask(10)]).await;
    assert_eq!(asks.bobs().await, 1);
}

#[tokio::test]
async fn an_ask_no_longer_extracted_is_withdrawn() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.record(10, &[ask(10)]).await;
    asks.record(10, &[]).await;
    assert_eq!(asks.bobs().await, 0);
}

#[tokio::test]
async fn low_confidence_asks_are_filtered_in_the_query() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    let weak = Ask {
        confidence: 0.2,
        ..ask(10)
    };
    asks.record(10, &[weak]).await;
    for (min_confidence, expected) in [(0.6, 0), (0.0, 1)] {
        let request = ObligationRequest {
            min_confidence,
            ..any()
        };
        let counted = asks.count(BOB, &[OPEN], &request).await;
        assert_eq!(counted, expected, "{min_confidence}");
    }
}

#[tokio::test]
async fn the_period_is_applied() {
    let asks = Asks::new().await;
    let long_ago = t0() - TimeDelta::days(30);
    asks.message_at(10, ALICE, OPEN, long_ago, None).await;
    asks.message(11, ALICE, OPEN).await;
    let old = Ask {
        asked_at: long_ago,
        ..ask(10)
    };
    asks.record(10, &[old]).await;
    asks.record(11, &[ask(11)]).await;

    let recent = ObligationRequest {
        since: Some(t0() - TimeDelta::days(1)),
        ..any()
    };
    assert_eq!(asks.sources(BOB, &[OPEN], &recent).await, [11]);
}

// --- state -------------------------------------------------------------

/// Alice's ask in a thread, and what bob then said, in the thread or beside it.
async fn answered_in(thread: Option<i64>) -> Asks {
    let asks = Asks::new().await;
    asks.message_at(10, ALICE, OPEN, t0(), Some(THREAD)).await;
    asks.message_at(11, BOB, OPEN, later(), thread).await;
    asks.record(10, &[in_thread(10)]).await;
    asks
}

#[tokio::test]
async fn a_reply_in_thread_by_the_addressee_closes_the_ask() {
    let asks = answered_in(Some(THREAD)).await;
    assert_eq!(asks.refresh(later()).await.answered_by_reply, 1);
    assert_eq!(asks.bobs().await, 0);
}

#[tokio::test]
async fn unrelated_chatter_does_not_close_the_ask() {
    let asks = answered_in(None).await;
    assert_eq!(asks.refresh(later()).await.answered_by_reply, 0);
    assert_eq!(asks.bobs().await, 1);
}

#[tokio::test]
async fn an_acknowledging_reaction_closes_the_ask() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.record(10, &[ask(10)]).await;
    asks.react(BOB).await;
    assert_eq!(asks.refresh(later()).await.answered_by_reaction, 1);
    assert_eq!(asks.bobs().await, 0);
}

#[tokio::test]
async fn a_reaction_from_somebody_else_does_not_close_the_ask() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.record(10, &[ask(10)]).await;
    asks.react(CARA).await;
    assert_eq!(asks.refresh(later()).await.answered_by_reaction, 0);
}

/// Not in the Python suite. Taking the only acknowledgement back opens the ask again; another
/// person's reaction never counted.
#[tokio::test]
async fn removing_the_acknowledging_reaction_reopens_the_ask() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.record(10, &[ask(10)]).await;
    let bob = person(BOB);
    let acknowledging = &ACKNOWLEDGING_REACTIONS;
    let reacted = asks
        .store
        .record_reaction(10, &bob, "✅", later(), acknowledging);
    assert_eq!(reacted.await.unwrap(), 1);
    assert_eq!(asks.bobs().await, 0);

    let cara = person(CARA);
    let removed = asks.store.remove_reaction(10, &cara, "✅", acknowledging);
    assert_eq!(removed.await.unwrap(), 0);
    let removed = asks.store.remove_reaction(10, &bob, "✅", acknowledging);
    assert_eq!(removed.await.unwrap(), 1);
    assert_eq!(asks.bobs().await, 1);
    assert_eq!(asks.db.count("ask_reaction").await, 0);
}

/// Silently closing it would hide exactly what the person asked about.
#[tokio::test]
async fn ageing_marks_stale_and_the_ask_is_still_reported() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.record(10, &[ask(10)]).await;

    let refreshed = asks.refresh(t0() + TimeDelta::days(22)).await;
    assert_eq!(refreshed.marked_stale, 1);
    let bob = viewer(&person(BOB), &[OPEN]);
    let found = asks.store.obligations(&bob, &any()).await.unwrap();
    let statuses: Vec<_> = found.iter().map(|r| r.ask.status).collect();
    assert_eq!(statuses, [AskStatus::Stale]);
}

#[tokio::test]
async fn re_extraction_does_not_reopen_an_answered_ask() {
    let asks = answered_in(Some(THREAD)).await;
    asks.refresh(later()).await;
    asks.record(10, &[in_thread(10)]).await;
    assert_eq!(asks.bobs().await, 0);
}

// --- corrections -------------------------------------------------------

#[tokio::test]
async fn the_addressee_can_correct_their_own_ask() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.record(10, &[ask(10)]).await;
    let outcome = asks
        .correct(BOB, &ask(10).key, CorrectionResolution::NotApplicable)
        .await;
    assert_eq!(outcome, CorrectionOutcome::Applied);
    assert_eq!(asks.bobs().await, 0);
}

#[tokio::test]
async fn somebody_else_cannot_correct_it() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.record(10, &[ask(10)]).await;
    let outcome = asks
        .correct(CARA, &ask(10).key, CorrectionResolution::Done)
        .await;
    assert_eq!(outcome, CorrectionOutcome::NotAddressee);
    assert_eq!(asks.bobs().await, 1);
}

/// The dismissed ask must not reappear when its window is reprocessed.
#[tokio::test]
async fn a_correction_survives_re_extraction() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.record(10, &[ask(10)]).await;
    asks.correct(BOB, &ask(10).key, CorrectionResolution::Done)
        .await;
    asks.record(10, &[ask(10)]).await;
    assert_eq!(asks.bobs().await, 0);
    assert_eq!(asks.db.count("ask_correction").await, 1);
}

/// Pruning it would let the next pass recreate it as a fresh obligation.
#[tokio::test]
async fn a_corrected_ask_is_not_pruned_away() {
    let asks = Asks::new().await;
    asks.message(10, ALICE, OPEN).await;
    asks.record(10, &[ask(10)]).await;
    let outcome = asks
        .correct(BOB, &ask(10).key, CorrectionResolution::Done)
        .await;
    assert_eq!(outcome, CorrectionOutcome::Applied);
    asks.record(10, &[]).await;
    assert_eq!(asks.db.count("ask").await, 1);
}

#[tokio::test]
async fn correcting_an_unreadable_ask_reports_unknown() {
    let asks = Asks::new().await;
    asks.message(20, ALICE, PRIVATE).await;
    asks.record(20, &[in_private(20)]).await;
    let outcome = asks
        .correct(BOB, &ask(20).key, CorrectionResolution::Done)
        .await;
    assert_eq!(outcome, CorrectionOutcome::UnknownAsk);
}
