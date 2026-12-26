//! Capture a message, extract the ask, answer the question. Only the model is a stub.
use std::{collections::BTreeSet, sync::Arc};

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        asks::{
            answering::ObligationAnswerService,
            model::{AskKind, ExtractedAsk, ObligationRequest},
            obligations::NOTHING_OUTSTANDING,
            ports::AskStore,
            state::ACKNOWLEDGING_REACTIONS,
        },
        clock::fixed_clock,
        ingest::Deletion,
        reasoning::contract::Unrecorded,
    },
    domain::{
        audience::{Audience, DeliveryMode},
        identity::Viewer,
        messages::Message,
    },
    ports::answers::{Answer, AnswerService, Question},
    testing::{ask_extractor::StubExtractor, builders::extracted},
};
use cyberfriend_postgres::asks_postgres::PostgresAskStore;
use cyberfriend_server::{composition::build_obligations, entrypoints::ingest::Ingest};

use super::support::{ALICE, BOB, TestDatabase, capture, message, moment, process, viewer};
use crate::support::{Answers, GENERAL, LEADERSHIP, channel, person, settings};

const ASKING: &str = "@bob can you review the migration?";
const ASKED_TODAY: &str = "what did people ask me today";
const TO_DO: &str = "what do I need to do";

fn now() -> DateTime<Utc> {
    moment("2026-09-10T14:00:00Z")
}

fn this_morning() -> DateTime<Utc> {
    moment("2026-09-10T09:00:00Z")
}

struct Pipeline {
    db: TestDatabase,
    ingest: Ingest,
    extractor: Arc<StubExtractor>,
    store: PostgresAskStore,
    retrieval: Arc<Answers>,
    answers: ObligationAnswerService,
}

async fn pipeline() -> Pipeline {
    finding(extracted()).await
}

/// Every candidate message holds `ask`.
async fn finding(ask: ExtractedAsk) -> Pipeline {
    let db = TestDatabase::new().await;
    let extractor = Arc::new(StubExtractor::asks([ask]));
    let retrieval = Answers::saying("retrieval was consulted");
    let obligations = build_obligations(&settings(&[]), &db).unwrap();
    let answers =
        ObligationAnswerService::new(obligations, Arc::new(Unrecorded(retrieval.clone())))
            .with_clock(fixed_clock(now()));
    Pipeline {
        ingest: process(&db, &extractor, now()),
        store: PostgresAskStore::new(db.pool()),
        db,
        extractor,
        retrieval,
        answers,
    }
}

impl Pipeline {
    async fn capture(&self, messages: impl IntoIterator<Item = Message>) {
        capture(&self.ingest, messages).await;
    }

    /// Alice asks Bob for a review in `#general`, in a thread.
    async fn asked(&self, id: i64) {
        self.capture([in_thread(message(
            id,
            ALICE,
            ASKING,
            GENERAL,
            this_morning(),
        ))])
        .await;
    }

    async fn ask(&self, text: &str, asker: Viewer) -> Answer {
        let audience = Audience {
            mode: DeliveryMode::PublicChannel,
            members: [asker.person.clone()].into(),
            readable_channels: [channel(GENERAL)].into(),
            destination: Some(channel(GENERAL)),
        };
        let question = Question::new(text, asker, audience);
        self.answers.answer(&question).await.unwrap()
    }

    /// What Bob, who reads only `#general`, is told.
    async fn bob_asks(&self, text: &str) -> Answer {
        self.ask(text, viewer(BOB, &[GENERAL])).await
    }

    /// Bob ticks the message, `minutes` after it was said.
    async fn ticked(&self, id: i64, minutes: i64, closes: bool) {
        let at = this_morning() + TimeDelta::minutes(minutes);
        let none = BTreeSet::new();
        let acknowledging = if closes {
            &*ACKNOWLEDGING_REACTIONS
        } else {
            &none
        };
        let bob = person(BOB);
        let recorded = self
            .store
            .record_reaction(id, &bob, "✅", at, acknowledging);
        recorded.await.unwrap();
    }

    async fn unticked(&self, id: i64, who: i64) -> u64 {
        let who = person(who);
        let removed = self
            .store
            .remove_reaction(id, &who, "✅", &ACKNOWLEDGING_REACTIONS);
        removed.await.unwrap()
    }
}

fn in_thread(message: Message) -> Message {
    Message {
        thread_id: Some(77),
        ..message
    }
}

#[tokio::test]
async fn a_captured_message_becomes_an_answerable_obligation() {
    let pipeline = pipeline().await;
    pipeline.asked(10).await;
    let answer = pipeline.bob_asks(ASKED_TODAY).await;
    assert!(pipeline.retrieval.seen.get().is_empty());
    let [citation] = &answer.citations[..] else {
        panic!("{:?}", answer.citations)
    };
    assert_eq!(
        (citation.message_id, &*citation.author_display),
        (10, "alice")
    );
    // Whoever reads it can open the message it was read out of.
    assert_eq!(citation.url, "https://discord.com/channels/7/100/10");
    assert!(
        answer.text.contains("review the migration"),
        "{}",
        answer.text
    );
}

#[tokio::test]
async fn nothing_outstanding_is_a_successful_answer() {
    let pipeline = pipeline().await;
    let answer = pipeline.bob_asks("what do I need to do today").await;
    assert_eq!(answer.text, NOTHING_OUTSTANDING);
    assert!(!answer.abstained);
    assert!(pipeline.retrieval.seen.get().is_empty());
}

#[tokio::test]
async fn asks_in_unreadable_channels_are_not_returned_reported_or_counted() {
    let pipeline = pipeline().await;
    let hidden = message(11, ALICE, ASKING, LEADERSHIP, this_morning());
    pipeline.capture([hidden]).await;
    let answer = pipeline.bob_asks(ASKED_TODAY).await;
    assert_eq!(answer.text, NOTHING_OUTSTANDING);
    assert!(answer.citations.is_empty());
    let request = ObligationRequest::default();
    // The row is there: it is the filter that hides it.
    for (readable, expected) in [(&[GENERAL][..], 0), (&[GENERAL, LEADERSHIP], 1)] {
        let bob = viewer(BOB, readable);
        let count = pipeline
            .store
            .count_outstanding(&bob, &request)
            .await
            .unwrap();
        assert_eq!(count, expected, "{readable:?}");
    }
}

#[tokio::test]
async fn a_deleted_source_message_stops_the_ask_immediately() {
    let pipeline = pipeline().await;
    pipeline.asked(12).await;
    assert_eq!(pipeline.bob_asks(ASKED_TODAY).await.citations.len(), 1);
    let deletion = Deletion {
        at: Some(now()),
        channel: Some(channel(GENERAL)),
        created_at: Some(this_morning()),
    };
    let service = &pipeline.ingest.service;
    service.handle_delete(12, &deletion).await.unwrap();
    assert_eq!(
        pipeline.bob_asks(ASKED_TODAY).await.text,
        NOTHING_OUTSTANDING
    );
}

/// Nothing about this is a judgement, and no model is asked.
#[tokio::test]
async fn an_ask_the_addressee_answered_leaves_the_list() {
    let pipeline = pipeline().await;
    pipeline.asked(13).await;
    assert_eq!(pipeline.bob_asks(TO_DO).await.citations.len(), 1);
    let later = this_morning() + TimeDelta::minutes(5);
    let done = in_thread(message(14, BOB, "done, merged it", GENERAL, later));
    let done = Message {
        reply_to_id: Some(13),
        ..done
    };
    pipeline.capture([done]).await;
    let state = &pipeline.ingest.asks.as_ref().unwrap().state;
    assert_eq!(state.refresh(now()).await.unwrap().answered_by_reply, 1);
    assert_eq!(pipeline.bob_asks(TO_DO).await.text, NOTHING_OUTSTANDING);
}

/// A batch is tried again, or a window formed again. A second entry would read as a second ask.
#[tokio::test]
async fn reprocessing_the_same_message_does_not_duplicate_the_ask() {
    let pipeline = pipeline().await;
    let captured = message(15, ALICE, ASKING, GENERAL, this_morning());
    let edited = Message {
        content: "@bob can you review the migration!".into(),
        ..captured.clone()
    };
    pipeline.capture([captured]).await;
    pipeline.capture([edited]).await;
    assert_eq!(pipeline.bob_asks(ASKED_TODAY).await.citations.len(), 1);
}

/// Stored, because that is how the threshold is tuned.
#[tokio::test]
async fn a_sub_threshold_extraction_is_recorded_but_never_reported() {
    let doubtful = ExtractedAsk {
        confidence: 0.2,
        ..extracted()
    };
    let pipeline = finding(doubtful).await;
    pipeline.asked(16).await;
    assert_eq!(
        pipeline.bob_asks(ASKED_TODAY).await.text,
        NOTHING_OUTSTANDING
    );
    assert_eq!(
        pipeline.db.count("ask WHERE source_message_id = 16").await,
        1
    );
}

/// A promise is owed by whoever made it, and nobody asked it of them.
#[tokio::test]
async fn a_commitment_counts_towards_what_i_need_to_do_only() {
    let promise = ExtractedAsk {
        kind: AskKind::Commitment,
        ..extracted()
    };
    let pipeline = finding(promise).await;
    let promised = message(
        17,
        BOB,
        "i'll push the fix tonight",
        GENERAL,
        this_morning(),
    );
    pipeline.capture([promised]).await;
    assert_eq!(pipeline.bob_asks(TO_DO).await.citations.len(), 1);
    assert_eq!(
        pipeline.bob_asks(ASKED_TODAY).await.text,
        NOTHING_OUTSTANDING
    );
}

/// What keeps the cost in proportion to the traffic that matters.
#[tokio::test]
async fn only_messages_with_a_plausible_addressee_are_paid_for() {
    let pipeline = pipeline().await;
    let said = |id, content| message(id, ALICE, content, GENERAL, this_morning());
    pipeline
        .capture([
            said(18, "deploy finished, no errors in the log"),
            said(19, "can you take a look at the migration"),
        ])
        .await;
    let read = pipeline.extractor.calls.get();
    let read: Vec<_> = read
        .iter()
        .map(|call| call.message.platform_message_id)
        .collect();
    assert_eq!(read, [19]);
}

/// Otherwise a tick left for some earlier reason closes the ask before anybody has read it.
#[tokio::test]
async fn a_reaction_predating_the_ask_does_not_close_it() {
    let pipeline = pipeline().await;
    pipeline.asked(21).await;
    pipeline.ticked(21, -60, false).await;
    let state = &pipeline.ingest.asks.as_ref().unwrap().state;
    state.refresh(now()).await.unwrap();
    assert_ne!(pipeline.bob_asks(TO_DO).await.text, NOTHING_OUTSTANDING);
}

#[tokio::test]
async fn a_reaction_after_the_ask_does_close_it() {
    let pipeline = pipeline().await;
    pipeline.asked(22).await;
    pipeline.ticked(22, 5, false).await;
    let state = &pipeline.ingest.asks.as_ref().unwrap().state;
    assert_eq!(state.refresh(now()).await.unwrap().answered_by_reaction, 1);
}

/// The pass runs every five minutes. A tick that did nothing for that long would look broken.
#[tokio::test]
async fn a_tick_closes_the_ask_without_waiting_for_the_state_pass() {
    let pipeline = pipeline().await;
    pipeline.asked(31).await;
    pipeline.ticked(31, 1, true).await;
    assert_eq!(pipeline.bob_asks(TO_DO).await.text, NOTHING_OUTSTANDING);
}

/// A tick that cannot be taken back teaches people not to use it.
#[tokio::test]
async fn removing_the_tick_reopens_the_ask() {
    let pipeline = pipeline().await;
    pipeline.asked(32).await;
    pipeline.ticked(32, 1, true).await;
    assert_eq!(pipeline.bob_asks(TO_DO).await.text, NOTHING_OUTSTANDING);
    assert_eq!(pipeline.unticked(32, BOB).await, 1);
    assert_ne!(pipeline.bob_asks(TO_DO).await.text, NOTHING_OUTSTANDING);
}

#[tokio::test]
async fn somebody_elses_tick_removal_reopens_nothing() {
    let pipeline = pipeline().await;
    pipeline.asked(33).await;
    pipeline.ticked(33, 1, true).await;
    assert_eq!(pipeline.unticked(33, ALICE).await, 0);
    assert_eq!(pipeline.bob_asks(TO_DO).await.text, NOTHING_OUTSTANDING);
}
