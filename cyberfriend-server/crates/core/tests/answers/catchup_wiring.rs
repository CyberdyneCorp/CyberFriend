//! Catch-up through the front door. That the running process hands it down is tested with
//! composition.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        ask::AskService,
        catchup::{CHANNEL_UNAVAILABLE, CatchUpService, QUIET_PERIOD},
        clock::fixed_clock,
        reasoning::{evidence::Evidence, features},
    },
    domain::identity::Channels,
    testing::traces::CapturingTracer,
};

use crate::support::{
    corpus::{Retrieval, Writer, channels, window},
    front::{GENERAL, LEADERSHIP, Recording, Room, answer_to, front, in_dm, in_general, reply},
    utc,
};

const LEAD: i64 = 1;
const STAFF: i64 = 3;

struct Bot {
    asks: AskService,
    retrieval: Arc<Retrieval>,
    /// The ordinary answer service. A catch-up must never reach it.
    answers: Arc<Recording>,
}

impl Bot {
    fn over(items: impl IntoIterator<Item = Evidence>) -> Self {
        let answers = Recording::saying("searched the corpus");
        let retrieval = Retrieval::finding(items);
        let writer = Writer::new("They shipped pricing.");
        let catchup = CatchUpService::new(retrieval.clone(), writer)
            .with_clock(fixed_clock(utc("2026-09-17T14:30:00Z")));
        let asks = front(&Room::with_leadership(), answers.clone());
        Self {
            asks: asks.with_catchup(Arc::new(catchup)),
            retrieval,
            answers,
        }
    }

    fn scopes(&self) -> Vec<Channels> {
        let viewers = self.retrieval.viewers().into_iter();
        viewers.map(|viewer| viewer.visible_channels).collect()
    }
}

fn pricing() -> Evidence {
    window(GENERAL, 42, "we shipped the pricing page")
}

fn reorg() -> Evidence {
    window(LEADERSHIP, 43, "the reorg is on")
}

#[tokio::test]
async fn a_catch_up_asked_through_the_built_bot_is_summarised() {
    let bot = Bot::over([pricing()]);
    let answer = answer_to(&bot.asks, in_general(LEAD, "what did I miss in <#100>?")).await;
    assert!(answer.text.contains("They shipped pricing."));
    assert_eq!(answer.source_channels(), channels(&[GENERAL]));
    // One answer, not two.
    assert!(bot.answers.seen().is_empty());
    assert_eq!(bot.scopes(), [channels(&[GENERAL])]);
}

/// The lead may read #leadership; #general may not, so neither may this answer.
#[tokio::test]
async fn a_catch_up_on_a_channel_the_room_cannot_read_is_refused_there() {
    let bot = Bot::over([reorg()]);
    let answer = answer_to(&bot.asks, in_general(LEAD, "catch me up on <#300>")).await;
    assert_eq!(answer.text, CHANNEL_UNAVAILABLE);
    assert!(answer.citations.is_empty());
    assert!(bot.retrieval.viewers().is_empty());
}

/// If the two differed, the refusal would answer "does #leadership exist" for anyone who cared to try
/// ids.
#[tokio::test]
async fn the_same_refusal_reaches_someone_with_no_access_at_all() {
    let bot = Bot::over([reorg()]);
    for asker in [LEAD, STAFF] {
        let said = reply(&bot.asks, in_general(asker, "catch me up on <#300>")).await;
        assert_eq!(said, CHANNEL_UNAVAILABLE, "{asker}");
    }
}

#[tokio::test]
async fn a_private_catch_up_uses_the_askers_own_access() {
    let bot = Bot::over([reorg()]);
    let said = reply(&bot.asks, in_dm(LEAD, "catch me up on <#300>")).await;
    assert!(said.contains("They shipped pricing."));
    assert_eq!(bot.scopes(), [channels(&[LEADERSHIP])]);
}

#[tokio::test]
async fn a_quiet_channel_is_reported_quiet_through_the_bot() {
    let bot = Bot::over([]);
    let request = in_general(STAFF, "o que eu perdi em <#100> hoje?");
    assert!(reply(&bot.asks, request).await.contains(QUIET_PERIOD));
}

/// No summariser: the question is searched for, never refused, and under exactly the same access.
#[tokio::test]
async fn an_unwired_deployment_answers_the_question_from_the_corpus() {
    let answers = Recording::saying("searched the corpus");
    let asks = front(&Room::with_leadership(), answers.clone());
    let text = "what did I miss in <#100>?";
    let said = reply(&asks, in_general(LEAD, text)).await;
    assert_eq!(said, "searched the corpus");
    assert_eq!(answers.asked(), [text]);
}

#[tokio::test]
async fn an_ordinary_question_still_reaches_the_answer_service() {
    let bot = Bot::over([pricing()]);
    let said = reply(&bot.asks, in_general(LEAD, "who owns billing?")).await;
    assert_eq!(said, "searched the corpus");
    assert!(bot.retrieval.viewers().is_empty());
}

#[tokio::test]
async fn a_catch_up_through_the_built_bot_is_traced_as_corpus_catchup() {
    let traces = Arc::new(CapturingTracer::default());
    let bot = Bot::over([pricing()]);
    let asks = bot.asks.with_tracer(traces.clone());

    answer_to(&asks, in_general(LEAD, "what did I miss in <#100>?")).await;

    let traced = traces.0.get();
    let [run] = &traced[..] else {
        panic!("one run");
    };
    assert_eq!(run.record.feature, features::CORPUS_CATCHUP);
    assert_eq!(run.record.evidence_window_ids, [42]);
    assert_eq!(run.evidence[0].window_id, 42);
    assert!(bot.answers.seen().is_empty());
}
