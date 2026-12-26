//! "What did I miss?" from the composed ask service down to the corpus.
use std::sync::Arc;

use cyberfriend_core::{
    app::{ask::AskService, clock::fixed_clock, reasoning::features},
    ports::store::SearchBackend,
    testing::traces::CapturingTracer,
};
use cyberfriend_server::composition::{AskParts, build_ask_service, build_catch_up};

use crate::support::{
    Answers, Chat, Corpus, GENERAL, LEAD, ask, channel, hit, now, readers, settings,
};

fn compose(
    corpus: &Arc<Corpus>,
    answers: &Arc<Answers>,
    wired: bool,
) -> (AskService, Arc<CapturingTracer>) {
    let clock = fixed_clock(now());
    let search: Arc<dyn SearchBackend> = corpus.clone();
    let chat = Arc::new(Chat::default());
    let catchup = build_catch_up(&settings(&[]), &search, chat, clock.clone());
    let tracer = Arc::new(CapturingTracer::default());
    let parts = AskParts {
        catchup: wired.then(|| Arc::new(catchup)),
        tracer: Some(tracer.clone()),
        ..AskParts::default()
    };
    let asks = build_ask_service(readers(), answers.clone(), parts, clock);
    (asks, tracer)
}

const ASKED: &str = "what did I miss in <#100>?";

/// The summary is written over the backend the answer stack holds, as one answer and not two, and is
/// traced although it never reaches the answer chain: also what
/// `the_bot_process_hands_the_stacks_tracer_to_the_ask_service` read out of the composition.
#[tokio::test]
async fn the_composed_summariser_reaches_the_corpus_through_the_search_backend() {
    let corpus = Corpus::holding([hit(42, GENERAL, "we shipped the pricing page")]);
    let answers = Answers::saying("searched the corpus");
    let (asks, tracer) = compose(&corpus, &answers, true);

    let answer = ask(&asks, LEAD, ASKED, Some(GENERAL)).await;

    let cited: Vec<_> = answer.citations.iter().map(|c| c.channel.clone()).collect();
    assert_eq!(cited, [channel(GENERAL)]);
    assert!(answers.seen.get().is_empty());
    assert_eq!(
        corpus.viewers.get()[0].visible_channels,
        [channel(GENERAL)].into()
    );
    let traces = tracer.0.get();
    let [traced] = &traces[..] else {
        panic!("{} traces", traces.len())
    };
    assert_eq!(traced.record.feature, features::CORPUS_CATCHUP);
}

/// Without it the question is searched for: never refused, and under the same access.
#[tokio::test]
async fn build_ask_service_accepts_the_summariser_directly() {
    for wired in [true, false] {
        let corpus = Corpus::holding([hit(42, GENERAL, "we shipped the pricing page")]);
        let answers = Answers::saying("searched the corpus");
        let (asks, _) = compose(&corpus, &answers, wired);
        let answer = ask(&asks, LEAD, ASKED, Some(GENERAL)).await;
        assert_eq!(answer.text != "searched the corpus", wired);
        assert_eq!(corpus.queries.get().is_empty(), !wired);
    }
}
