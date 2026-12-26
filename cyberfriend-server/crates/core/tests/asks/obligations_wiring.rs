//! Obligation questions are answered from rows, and captured messages reach the extractor.
//!
//! The parts of the pipeline are tested one by one elsewhere; these drive them put together.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use cyberfriend_core::{
    app::{
        asks::{
            answering::ObligationAnswerService,
            extraction::ExtractionService,
            model::{Ask, AskKind, AskPolicy, ExtractedAsk},
            obligations::{NOTHING_OUTSTANDING, ObligationService},
            resolution::{ObservedDirectory, PersonDirectory, StaticDirectory},
            worker::ExtractionWorker,
        },
        clock::fixed_clock,
        reasoning::{contract::RunAnswerService, contract::Unrecorded, features},
        routing::{ObligationIntent, obligation_question},
    },
    domain::{
        audience::{Audience, DeliveryMode},
        identity::{ChannelRef, PersonRef},
        messages::Message,
    },
    ports::answers::{Answer, AnswerService, Question},
    testing::{
        Shared,
        ask_extractor::StubExtractor,
        ask_store::FakeAskStore,
        builders::{
            alice, ask, bob, cara, extracted, mentioning, message, open_channel, private_channel,
            reply, viewer,
        },
    },
};

const ASKED_TODAY: &str = "what did people ask me today";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 10, 14, 0, 0).unwrap()
}

fn weeks_ago() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 8, 1, 9, 0, 0).unwrap()
}

// --- which questions are obligation questions -------------------------------

#[test]
fn obligation_questions_are_recognised() {
    use ObligationIntent::{AskedOfMe, MyObligations};
    for (text, intent) in [
        ("what did people ask me today", AskedOfMe),
        ("what has anyone asked me this week", AskedOfMe),
        ("did sam ask me to do anything yesterday", AskedOfMe),
        ("what do I need to do today", MyObligations),
        ("what's on my plate", MyObligations),
        ("anything outstanding for me", MyObligations),
        ("what did I promise last week", MyObligations),
        ("is anyone waiting on me", MyObligations),
    ] {
        let asked = obligation_question(text);
        assert_eq!(asked.map(|asked| asked.intent), Some(intent), "{text}");
    }
}

#[test]
fn everything_else_is_left_to_retrieval() {
    for text in [
        "what happened in #infra yesterday",
        "who deployed the api last week",
        // About somebody else's duties: answering it from the asker's own rows would be wrong, and
        // quietly so.
        "what does sam need to do",
        "what did sam promise about the migration",
        // Two lines of enquiry. An obligation filter answers one thing, so the loop keeps it and can
        // ask this as one of its sub-goals.
        "what did sam ask me and whether I replied",
        "who asked me something? and what did I miss?",
        // Reaching an external system is not a question about `ask` rows.
        "what linear tickets are assigned to me",
    ] {
        assert!(obligation_question(text).is_none(), "{text}");
    }
}

/// The span the question names, as of [`now`].
fn asked_about(text: &str) -> (DateTime<Utc>, Option<DateTime<Utc>>) {
    let asked = obligation_question(text).unwrap();
    asked.period.unwrap().bounds(now())
}

fn september(day: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, day, 0, 0, 0).unwrap()
}

/// Somebody asking at 14:00 what was asked of them today is not asking about yesterday evening.
#[test]
fn the_named_period_is_a_day_not_a_rolling_window() {
    assert_eq!(asked_about(ASKED_TODAY), (september(10), None));
}

#[test]
fn yesterday_is_bounded_at_both_ends() {
    let span = asked_about("what did people ask me yesterday");
    assert_eq!(span, (september(9), Some(september(10))));
}

#[test]
fn deciding_costs_no_model_call() {
    let asked = obligation_question("what do I need to do").unwrap();
    assert_eq!(asked.model_calls, 0);
}

// --- the answer path --------------------------------------------------------

/// Stands in for the reasoning service, and counts being reached.
#[derive(Default)]
struct Retrieval(Shared<Vec<String>>);

#[async_trait]
impl AnswerService for Retrieval {
    async fn answer(&self, question: &Question) -> anyhow::Result<Answer> {
        self.0.lock().push(question.text.clone());
        Ok(Answer::new("from retrieval"))
    }
}

/// Bob reads `readable`, and asks where everybody can read `audience`.
fn question(text: &str, readable: &[ChannelRef], audience: &[ChannelRef]) -> Question {
    let audience = Audience {
        mode: DeliveryMode::PublicChannel,
        members: BTreeSet::new(),
        readable_channels: audience.iter().cloned().collect(),
        destination: None,
    };
    Question::new(text, viewer(bob(), readable.iter().cloned()), audience)
}

struct Answers {
    service: ObligationAnswerService,
    store: Arc<FakeAskStore>,
    retrieval: Arc<Retrieval>,
}

impl Answers {
    fn over(asks: impl IntoIterator<Item = Ask>) -> Self {
        let store = Arc::new(FakeAskStore::holding(asks));
        for ask in store.all() {
            let id = ask.source_message_id;
            let source = Message {
                channel: ask.channel,
                ..message(id, ask.requester, "can you review the migration?")
            };
            store.messages.lock().insert(id, source);
        }
        let retrieval = Arc::new(Retrieval::default());
        let policy = AskPolicy {
            min_confidence: 0.6,
            ..AskPolicy::default()
        };
        let obligations = ObligationService::new(store.clone(), policy);
        let fallback = Arc::new(Unrecorded(retrieval.clone()));
        Self {
            service: ObligationAnswerService::new(obligations, fallback)
                .with_clock(fixed_clock(now())),
            store,
            retrieval,
        }
    }

    /// Asked by Bob, in and of the open channel.
    async fn answer(&self, text: &str) -> Answer {
        let open = [open_channel()];
        self.answer_to(&question(text, &open, &open)).await
    }

    async fn answer_to(&self, question: &Question) -> Answer {
        self.service.answer(question).await.unwrap()
    }
}

fn cited(answer: &Answer) -> Vec<i64> {
    answer.citations.iter().map(|c| c.message_id).collect()
}

fn private_ask() -> Ask {
    Ask {
        channel: private_channel(),
        ..ask(10)
    }
}

/// The motivating case. Retrieval must not be consulted at all.
#[tokio::test]
async fn an_obligation_question_never_reaches_similarity_search() {
    let answers = Answers::over([ask(10)]);
    let answer = answers.answer(ASKED_TODAY).await;
    assert!(answers.retrieval.0.get().is_empty());
    assert_eq!(cited(&answer), [10]);
}

#[tokio::test]
async fn every_other_question_is_passed_through_untouched() {
    let answers = Answers::over([]);
    let asked = "what happened in infra yesterday";
    let answer = answers.answer(asked).await;
    assert_eq!(answers.retrieval.0.get(), [asked]);
    assert_eq!(answer.text, "from retrieval");
}

#[tokio::test]
async fn nothing_outstanding_is_a_successful_answer() {
    let answers = Answers::over([]);
    let answer = answers.answer("what do I need to do today").await;
    assert_eq!(answer.text, NOTHING_OUTSTANDING);
    assert!(!answer.abstained);
    assert!(answers.retrieval.0.get().is_empty());
}

/// The viewer filter, through the composed path rather than the store.
#[tokio::test]
async fn asks_from_unreadable_channels_are_not_reported_or_counted() {
    let answers = Answers::over([private_ask()]);

    let answer = answers.answer(ASKED_TODAY).await;

    assert_eq!(answer.text, NOTHING_OUTSTANDING);
    assert!(answer.citations.is_empty());
    let obligations = ObligationService::new(answers.store.clone(), AskPolicy::default());
    let restricted = viewer(bob(), [open_channel()]);
    let count = obligations.outstanding_count(&restricted).await;
    assert_eq!(count.unwrap(), 0);
}

/// An ask is a summary, and summaries travel. Asking in a public channel must not publish an ask
/// from a channel the room cannot read.
#[tokio::test]
async fn the_audience_narrows_the_viewer_the_asker_reads_as() {
    let answers = Answers::over([private_ask()]);
    // Bob can read the private channel; the room Bob is asking in cannot.
    let both = [open_channel(), private_channel()];

    let in_public = question(ASKED_TODAY, &both, &[open_channel()]);
    let answer = answers.answer_to(&in_public).await;
    assert_eq!(answer.text, NOTHING_OUTSTANDING);

    let in_private = question(ASKED_TODAY, &both, &both);
    assert_eq!(cited(&answers.answer_to(&in_private).await), [10]);
}

#[tokio::test]
async fn a_sub_threshold_extraction_is_never_reported_as_an_obligation() {
    let unsure = Ask {
        confidence: 0.2,
        ..ask(10)
    };
    let answer = Answers::over([unsure]).answer("what do I need to do").await;
    assert_eq!(answer.text, NOTHING_OUTSTANDING);
}

#[tokio::test]
async fn what_was_asked_of_me_is_filtered_by_the_named_day() {
    let today = Ask {
        asked_at: now(),
        ..ask(10)
    };
    let earlier = Ask {
        requester: cara(),
        asked_at: weeks_ago(),
        ..ask(11)
    };
    let answer = Answers::over([today, earlier]).answer(ASKED_TODAY).await;
    assert_eq!(cited(&answer), [10]);
}

/// A request made last Tuesday and still open is the first thing that answer should contain.
#[tokio::test]
async fn what_i_need_to_do_ignores_the_named_period() {
    let earlier = Ask {
        asked_at: weeks_ago(),
        ..ask(10)
    };
    let answers = Answers::over([earlier]);
    let answer = answers.answer("what do I need to do today").await;
    assert_eq!(cited(&answer), [10]);
}

/// The trace of the run says which feature answered, and that nothing was spent on it.
#[tokio::test]
async fn the_run_is_recorded_as_an_obligations_run_that_cost_nothing() {
    let answers = Answers::over([ask(10)]);
    let open = [open_channel()];
    let asked = question(ASKED_TODAY, &open, &open);
    let run = answers.service.answer_run(&asked).await.unwrap();
    assert_eq!(run.record.feature, features::OBLIGATIONS);
    assert_eq!(run.record.spend.model_calls, 0);
}

// --- the extraction pass ----------------------------------------------------

struct Pass {
    worker: ExtractionWorker,
    store: Arc<FakeAskStore>,
    extractor: Arc<StubExtractor>,
}

impl Pass {
    /// A worker that extracts after every `window_messages`.
    fn over(extractor: StubExtractor, window_messages: usize) -> Self {
        Self::knowing(
            Arc::new(StaticDirectory::default()),
            extractor,
            window_messages,
        )
    }

    fn knowing(
        directory: Arc<dyn PersonDirectory>,
        extractor: StubExtractor,
        window_messages: usize,
    ) -> Self {
        let store = Arc::new(FakeAskStore::default());
        let extractor = Arc::new(extractor);
        let extraction = ExtractionService::new(extractor.clone(), store.clone(), directory);
        Self {
            worker: ExtractionWorker::new(extraction).with_window_messages(window_messages),
            store,
            extractor,
        }
    }

    /// Submits one message and lets the worker look once.
    async fn say(&self, message: Message) -> usize {
        assert!(self.worker.submit(message));
        self.worker.run_once().await
    }

    fn addressees_of(&self, message_id: i64) -> Vec<Option<PersonRef>> {
        let asks = self.store.all().into_iter();
        let recorded = asks.filter(|ask| ask.source_message_id == message_id);
        recorded.map(|a| a.addressee.person().cloned()).collect()
    }
}

fn asking() -> StubExtractor {
    StubExtractor::asks([extracted()])
}

fn asked_of_bob(id: i64) -> Message {
    mentioning(id, alice(), "can you review this", [bob()])
}

#[tokio::test]
async fn a_submitted_message_reaches_the_extractor() {
    let pass = Pass::over(asking(), 1);
    assert_eq!(pass.say(asked_of_bob(10)).await, 1);
    assert_eq!(pass.extractor.calls.get().len(), 1);
    assert_eq!(pass.store.all().len(), 1);
}

#[tokio::test]
async fn only_messages_with_a_plausible_addressee_are_paid_for() {
    let pass = Pass::over(asking(), 2);
    pass.worker.submit(message(10, alice(), "deploy finished"));
    let addressed = "can you take a look at the migration";
    pass.say(message(11, alice(), addressed)).await;

    let calls = pass.extractor.calls.get().into_iter();
    let paid: Vec<_> = calls.map(|c| c.message.platform_message_id).collect();
    assert_eq!(paid, [11]);
}

/// A worker that dies on one bad batch stops extracting entirely, and the only symptom is that
/// obligations quietly stop appearing.
#[tokio::test]
async fn a_batch_that_raises_does_not_end_the_pass() {
    let pass = Pass::over(asking(), 1);
    pass.store.refused.lock().insert(10);

    pass.say(asked_of_bob(10)).await;
    pass.say(asked_of_bob(11)).await;

    assert_eq!(pass.worker.progress().batches_failed, 1);
    assert_eq!(pass.store.all().len(), 1);
}

#[tokio::test]
async fn an_unreadable_message_costs_one_extraction_not_the_pass() {
    let pass = Pass::over(StubExtractor::failing(), 1);
    pass.say(asked_of_bob(10)).await;
    let progress = pass.worker.progress();
    assert_eq!((progress.failed, progress.batches_failed), (1, 0));
}

/// Otherwise the last few messages of every conversation sit in memory until the next one starts.
#[tokio::test(start_paused = true)]
async fn a_partial_batch_is_extracted_once_the_channel_goes_quiet() {
    let pass = Pass::over(asking(), 50);
    assert_eq!(pass.say(asked_of_bob(10)).await, 0);
    tokio::time::advance(Duration::from_secs(31)).await;
    assert_eq!(pass.worker.run_once().await, 1);
    assert_eq!(pass.extractor.calls.get().len(), 1);
}

#[tokio::test]
async fn a_full_queue_costs_asks_and_never_ingestion() {
    let worker = Pass::over(asking(), 20).worker.with_max_queued(1);
    assert!(worker.submit(message(10, alice(), "one")));
    assert!(!worker.submit(message(11, alice(), "two")));
    assert_eq!(worker.progress().dropped, 1);
}

#[tokio::test]
async fn progress_is_reportable_and_shows_a_stall() {
    let pass = Pass::over(asking(), 1);
    assert_eq!(pass.worker.progress().last_flush_at, None);
    pass.worker.submit(asked_of_bob(10));
    assert_eq!(pass.worker.progress().queued, 1);

    pass.worker.run_once().await;

    let reported = pass.worker.progress().as_json();
    assert_eq!(reported["queued"], 0);
    assert_eq!(reported["candidates"], 1);
    assert_eq!(reported["recorded"], 1);
    assert!(!reported["last_flush_at"].is_null());
}

/// The carried tail is why: the parent was extracted in an earlier batch.
#[tokio::test]
async fn a_reply_resolves_to_the_person_replied_to_across_batches() {
    let pass = Pass::over(asking(), 1);
    let parent = "you should take a look at the migration";
    pass.say(message(10, cara(), parent)).await;
    pass.say(reply(11, alice(), "can you handle it", 10)).await;
    assert_eq!(pass.addressees_of(11), [Some(cara())]);
}

/// Without this the ingest process resolves every prose name to nobody.
#[tokio::test]
async fn names_are_learned_from_the_conversation() {
    let naming_cara = StubExtractor::asks([ExtractedAsk {
        addressee_hint: Some("cara".into()),
        ..extracted()
    }]);
    let directory = Arc::new(ObservedDirectory::default());
    let mut pass = Pass::knowing(directory.clone(), naming_cara, 1);
    pass.worker = pass.worker.with_directory(directory);

    // `author_display` is what the platform said about the author at the time, and it is the only
    // roster the ingest process has.
    let greeting = Message {
        author_display: "Cara".into(),
        ..message(9, cara(), "morning all")
    };
    pass.say(greeting).await;
    // A candidate by second-person address, naming somebody in prose: no mention, no reply, and the
    // only route to an addressee is the name.
    let asked = "could you get cara to review the migration";
    pass.say(message(10, alice(), asked)).await;

    assert_eq!(pass.addressees_of(10), [Some(cara())]);
}

#[test]
fn a_name_two_people_answer_to_resolves_to_neither() {
    let directory = ObservedDirectory::default();
    directory.learn("alex", &alice());
    directory.learn("alex", &bob());
    assert_eq!(directory.resolve("alex"), None);
}

#[tokio::test]
async fn a_commitment_is_owed_by_the_person_who_made_it() {
    let promise = ExtractedAsk {
        kind: AskKind::Commitment,
        ..extracted()
    };
    let pass = Pass::over(StubExtractor::asks([promise]), 1);
    pass.say(message(10, alice(), "i'll push the fix tonight"))
        .await;
    assert_eq!(pass.addressees_of(10), [Some(alice())]);
    assert_eq!(pass.store.all()[0].kind, AskKind::Commitment);
}
