//! "What did Ana say about pricing?" from the composed ask service down to the corpus.
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use cyberfriend_core::{
    app::{ask::AskService, clock::fixed_clock},
    domain::search::PersonCandidate,
    ports::store::SearchBackend,
};
use cyberfriend_server::composition::{AskParts, build_ask_service, build_said_by};

use crate::support::{
    Answers, Chat, Corpus, GENERAL, STAFF, ask, hit, now, person, readers, settings,
};

struct Bot {
    asks: AskService,
    corpus: Arc<Corpus>,
    answers: Arc<Answers>,
}

fn bot() -> Bot {
    let corpus = Arc::new(Corpus {
        hits: vec![hit(42, GENERAL, "Ana: pricing goes up")],
        people: vec![PersonCandidate {
            ref_: person(21),
            display: "Ana".into(),
        }],
        ..Corpus::default()
    });
    let search: Arc<dyn SearchBackend> = corpus.clone();
    let clock = fixed_clock(now());
    let chat = Arc::new(Chat::default());
    let route = build_said_by(&settings(&[]), &search, chat, clock.clone());
    let answers = Answers::saying("searched the corpus");
    let parts = AskParts {
        said_by: Some(Arc::new(route)),
        ..AskParts::default()
    };
    Bot {
        asks: build_ask_service(readers(), answers.clone(), parts, clock),
        corpus,
        answers,
    }
}

#[tokio::test]
async fn a_said_by_question_through_the_built_bot_is_answered_by_the_route() {
    let bot = bot();
    let asked = "what did Ana say about pricing?";
    let answer = ask(&bot.asks, STAFF, asked, Some(GENERAL)).await;
    assert_ne!(answer.text, "searched the corpus");
    let queries = bot.corpus.queries.get();
    let authors: Vec<_> = queries.into_iter().map(|query| query.authors).collect();
    assert_eq!(authors, [Some([person(21)].into())]);
    assert!(bot.answers.seen.get().is_empty(), "one answer, not two");
}

/// "Today" begins at the deployment's midnight: 03:00 UTC in São Paulo.
#[tokio::test]
async fn the_composed_route_reads_the_deployment_timezone() {
    let bot = bot();
    let asked = "what did Ana say about pricing today?";
    ask(&bot.asks, STAFF, asked, Some(GENERAL)).await;
    let midnight = Utc.with_ymd_and_hms(2026, 3, 1, 3, 0, 0).unwrap();
    let queries = bot.corpus.queries.get();
    let since: Vec<_> = queries.into_iter().map(|query| query.since).collect();
    assert_eq!(since, [Some(midnight)]);
}

#[tokio::test]
async fn an_unknown_name_falls_through_to_the_answer_service() {
    let bot = bot();
    for asked in [
        "what did the release notes say about pricing?",
        "what did Zed say about pricing?",
    ] {
        let answer = ask(&bot.asks, STAFF, asked, None).await;
        assert_eq!(answer.text, "searched the corpus", "{asked}");
    }
    assert_eq!(bot.answers.seen.get().len(), 2);
    assert!(bot.corpus.queries.get().is_empty());
}

#[tokio::test]
async fn catch_up_and_obligation_questions_are_not_captured() {
    let bot = bot();
    for asked in ["o que o João me pediu?", "what did I miss in <#100>?"] {
        ask(&bot.asks, STAFF, asked, Some(GENERAL)).await;
    }
    assert!(bot.corpus.queries.get().is_empty());
    assert_eq!(bot.answers.seen.get().len(), 2);
}
