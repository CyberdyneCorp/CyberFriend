//! Obligation questions are answered from what was extracted, and extraction runs.
use std::{sync::Arc, time::Duration};

use cyberfriend_core::{
    app::{
        ask::AskService,
        asks::{
            answering::ObligationAnswerService,
            extraction::ExtractionService,
            model::{Addressee, AddresseeSignal, Ask, AskCandidate, AskKind, AskPolicy},
            obligations::{NOTHING_OUTSTANDING, ObligationService},
            ports::AskExtractor,
            resolution::StaticDirectory,
            worker::ExtractionWorker,
        },
        clock::fixed_clock,
        disclosure::SUPPRESSED_ANSWER,
        reasoning::contract::Unrecorded,
    },
    testing::{
        ask_extractor::StubExtractor, ask_store::FakeAskStore, builders::ask_of,
        extraction_ledger::FakeLedger,
    },
};
use cyberfriend_server::{
    composition::{
        AskParts, AskPipelineEdges, build_answer_stack, build_ask_extractor, build_ask_pipeline,
        build_ask_service,
    },
    entrypoints::ingest::loops::{extraction_loop, live_loop},
    health::HealthState,
};
use serde_json::{Value, json};

use crate::{
    ingesting::{ShakyStore, job_names, live_source, run_for, said, service_for},
    support::{
        Answers, Embeddings, GENERAL, LEAD, LEADERSHIP, Web, ask, channel, edges, no_database, now,
        person, readers, settings,
    },
};

const REQUEST: &str = "can you review the migration?";
const ASKED_TODAY: &str = "what did people ask me today";

#[tokio::test]
async fn the_ingest_entrypoint_starts_the_extraction_pass() {
    let names = job_names(&[]);
    assert!(
        names.contains(&"extraction") && names.contains(&"ask_state"),
        "{names:?}"
    );
}

fn worker(extractor: Arc<StubExtractor>) -> Arc<ExtractionWorker> {
    let store = Arc::new(FakeAskStore::default());
    let service = ExtractionService::new(extractor, store, Arc::new(StaticDirectory::default()));
    Arc::new(ExtractionWorker::new(service).with_window_messages(1))
}

/// Only what was stored: an ask points at the row of its message.
#[tokio::test(start_paused = true)]
async fn the_live_loop_hands_captured_messages_to_the_extractor() {
    let store = ShakyStore::unwindowed([]);
    store.fail_next_write.set(true);
    let source = live_source();
    source.publish(said(1, "lost", 0));
    source.publish(said(2, REQUEST, 1));
    let worker = worker(Arc::default());
    let (state, clock) = (HealthState::default(), fixed_clock(now()));
    let live = live_loop(
        source,
        service_for(&store),
        state,
        Some(worker.clone()),
        clock,
    );
    run_for(Duration::from_secs(1), live).await;
    assert_eq!(worker.progress().queued, 1);
}

async fn extracting(extractor: StubExtractor) -> Value {
    let worker = worker(Arc::new(extractor));
    worker.submit(said(1, REQUEST, 0));
    let state = HealthState::default();
    let idle = Duration::from_secs(5);
    run_for(
        Duration::from_secs(12),
        extraction_loop(worker.clone(), state.clone(), idle),
    )
    .await;
    state.report().details["asks_extraction"].clone()
}

/// A stalled extractor would be invisible otherwise.
#[tokio::test(start_paused = true)]
async fn the_extraction_loop_reports_its_progress_to_the_health_state() {
    let progress = extracting(StubExtractor::default()).await;
    assert_eq!(
        (&progress["queued"], &progress["windows"]),
        (&0.into(), &1.into())
    );
}

#[tokio::test(start_paused = true)]
async fn the_extraction_loop_survives_its_own_failures() {
    let progress = extracting(StubExtractor::failing()).await;
    assert_eq!(progress["failed"], 1, "{progress}");
}

/// It answers what the process can do before anything can search for that. An obligation is then
/// asked of the database, and no model is asked first.
#[tokio::test]
async fn the_bot_receives_the_obligation_aware_service() {
    let chat = Arc::new(crate::support::Chat::default());
    let mut edges = edges();
    edges.chat = chat.clone();
    let stack = build_answer_stack(&settings(&[]), true, &edges)
        .await
        .unwrap();
    let asks = build_ask_service(
        readers(),
        stack.answers,
        AskParts::default(),
        fixed_clock(now()),
    );
    let described = ask(&asks, LEAD, "what can you do?", Some(GENERAL)).await;
    assert!(described.text.contains("/ask"), "{}", described.text);
    assert!(chat.prompts().is_empty());
}

/// Extraction runs over traffic, not over questions.
#[tokio::test(start_paused = true)]
async fn the_extraction_model_is_the_cheap_one() {
    let web = Web::answering(500, json!({}));
    let settings = settings(&[("CHAT_MODEL", "dear"), ("EXTRACTION_MODEL", "cheap")]);
    let http: Arc<dyn cyberfriend_adapters::http::HttpClient> = web.clone();
    let extractor = build_ask_extractor(&settings, &http, Arc::default());
    let candidate = AskCandidate::new(said(1, REQUEST, 0), AddresseeSignal::SecondPerson);
    assert!(extractor.extract(&candidate).await.is_err());
    let requests = web.requests.lock();
    let sent: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(sent["model"], "cheap");
}

/// What the end-to-end tests put in the extractor's place is what runs.
#[tokio::test]
async fn an_injected_extractor_is_kept_even_when_falsy() {
    let extractor = Arc::new(StubExtractor::default());
    let edges = AskPipelineEdges {
        extractor: extractor.clone(),
        embeddings: Embeddings::of(1536),
        ledger: Arc::new(FakeLedger::default()),
    };
    let pipeline = build_ask_pipeline(&settings(&[]), &no_database(), edges).unwrap();
    pipeline.worker.submit(said(1, REQUEST, 0));
    pipeline.worker.flush_all().await;
    assert_eq!(extractor.calls.lock().len(), 1);
}

/// Somebody asked the lead something in the leadership channel.
fn asked_in_private() -> Ask {
    Ask {
        requester: person(9),
        channel: channel(LEADERSHIP),
        asked_at: now(),
        ..ask_of(20, AskKind::Request, Addressee::Person(person(LEAD)))
    }
}

fn bot() -> (AskService, Arc<Answers>) {
    let store = Arc::new(FakeAskStore::holding([asked_in_private()]));
    let request = said(20, REQUEST, 0);
    store.messages.lock().insert(20, request);
    let retrieval = Answers::saying("from retrieval");
    let clock = fixed_clock(now());
    let obligations = ObligationAnswerService::new(
        ObligationService::new(store, AskPolicy::default()),
        Arc::new(Unrecorded(retrieval.clone())),
    )
    .with_clock(clock.clone());
    let answers = Arc::new(obligations);
    let asks = build_ask_service(readers(), answers, AskParts::default(), clock);
    (asks, retrieval)
}

/// The ask is never gathered, which is different from being dropped on delivery.
#[tokio::test]
async fn an_obligation_answered_in_public_leaks_no_private_ask() {
    let (asks, retrieval) = bot();
    let answer = ask(&asks, LEAD, ASKED_TODAY, Some(GENERAL)).await;
    assert!(retrieval.seen.get().is_empty());
    assert_eq!(answer.text, NOTHING_OUTSTANDING);
    assert_ne!(answer.text, SUPPRESSED_ANSWER);
    assert!(answer.citations.is_empty());
}

#[tokio::test]
async fn the_same_question_asked_privately_answers_in_full() {
    let (asks, _) = bot();
    let answer = ask(&asks, LEAD, ASKED_TODAY, None).await;
    let cited: Vec<_> = answer.citations.iter().map(|c| c.message_id).collect();
    assert_eq!(cited, [20]);
}
