//! Obligations have to come out of history, not only out of the live stream.
//!
//! The live worker sees a message only because capture submits it. Everything backfill imports,
//! which is most of what a channel contains, is offered to nothing, so "what did people ask me to
//! do?" would answer from whatever happened since the last deploy and look entirely healthy.
//!
//! These tests are about the second half: that the corpus itself is the queue, that a message is
//! read once and not paid for twice, that an edit racing its own extraction is read again rather
//! than marked done, and that one bad batch costs a retry instead of the pass.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        asks::{
            extraction::ExtractionService,
            model::{
                Ask, AskCandidate, Correction, CorrectionOutcome, ExtractedAsk, Extraction,
                ObligationRequest, ReportedAsk, StateRefresh,
            },
            ports::{AskExtractor, AskStore},
            resolution::{ObservedDirectory, StaticDirectory},
            worker::{BacklogExtractionWorker, BacklogLimits, ExtractionWorker},
        },
        decisions::model::{ExtractedDecision, decision_key},
    },
    domain::{
        identity::{PersonRef, Viewer},
        messages::Message,
    },
    testing::{
        Shared,
        ask_extractor::StubExtractor,
        ask_store::FakeAskStore,
        builders::{
            alice, bob, cara, extracted, mentioning, message, open_channel, private_channel, reply,
            t0,
        },
        decision_store::FakeDecisionStore,
        extraction_ledger::FakeLedger,
    },
};

fn nobody() -> Arc<StaticDirectory> {
    Arc::new(StaticDirectory::default())
}

fn worker(extractor: Arc<dyn AskExtractor>, store: Arc<dyn AskStore>) -> ExtractionWorker {
    ExtractionWorker::new(ExtractionService::new(extractor, store, nobody()))
}

struct Backlog {
    corpus: Arc<FakeLedger>,
    extractor: Arc<StubExtractor>,
    asks: Arc<FakeAskStore>,
    worker: BacklogExtractionWorker,
}

/// A pass over `messages`, whose every candidate is one ask.
fn backlog(messages: impl IntoIterator<Item = Message>) -> Backlog {
    backlog_reading(messages, BacklogLimits::default())
}

fn backlog_reading(messages: impl IntoIterator<Item = Message>, limits: BacklogLimits) -> Backlog {
    let corpus = Arc::new(FakeLedger::default());
    corpus.import(messages);
    let extractor = Arc::new(StubExtractor::asks([extracted()]));
    let asks = Arc::new(FakeAskStore::default());
    let live = Arc::new(worker(extractor.clone(), asks.clone()));
    let worker = BacklogExtractionWorker::new(live, corpus.clone()).with_limits(limits);
    Backlog {
        corpus,
        extractor,
        asks,
        worker,
    }
}

impl Backlog {
    async fn run(&self) -> usize {
        self.worker.run_once().await.unwrap()
    }
}

/// A message carrying a plausible addressee, so it is worth a model call.
fn asked(id: i64) -> Message {
    message(id, alice(), "can you review this?")
}

fn at(message: Message, minutes: i64) -> Message {
    Message {
        created_at: t0() + TimeDelta::minutes(minutes),
        ..message
    }
}

fn in_private(message: Message) -> Message {
    Message {
        channel: private_channel(),
        ..message
    }
}

fn many(count: i64) -> Vec<Message> {
    (0..count).map(|n| at(asked(1000 + n), n)).collect()
}

// --- the backlog itself -----------------------------------------------------

/// The whole point: backfill imported it, so nothing ever offered it.
#[tokio::test]
async fn history_that_was_never_streamed_is_extracted() {
    let source = mentioning(10, alice(), "@bob can you review this?", [bob()]);
    let backlog = backlog([source]);
    assert_eq!(backlog.run().await, 1);
    assert_eq!(backlog.asks.all().len(), 1);
}

#[tokio::test]
async fn an_extracted_message_is_not_paid_for_twice() {
    let backlog = backlog([asked(10)]);
    assert_eq!(backlog.run().await, 1);
    assert_eq!(backlog.run().await, 0);
    assert_eq!(backlog.extractor.calls.lock().len(), 1);
}

/// This runs forever on a channel that stopped changing months ago.
#[tokio::test]
async fn an_idle_pass_costs_one_query_and_no_model_call() {
    let backlog = backlog([]);
    assert_eq!(backlog.run().await, 0);
    assert_eq!(backlog.corpus.corpus.lock().reads, 1);
    // An empty backlog is not worth counting.
    assert_eq!(backlog.corpus.corpus.lock().counts, 0);
    assert_eq!(backlog.extractor.calls.get(), []);
    assert!(backlog.worker.progress().last_pass_at.is_some());
}

struct EditsWhileExtracting {
    corpus: Arc<FakeLedger>,
}

#[async_trait]
impl AskExtractor for EditsWhileExtracting {
    async fn extract(&self, _: &AskCandidate) -> anyhow::Result<Extraction> {
        self.corpus.edit(10, "can you review this instead?");
        Ok(Extraction::default())
    }
}

/// The mark names the revision that was read, so an edit landing during the model call leaves the
/// message pending instead of being cleared by a mark for text nobody extracted.
#[tokio::test]
async fn a_message_edited_while_it_was_extracted_is_read_again() {
    let corpus = Arc::new(FakeLedger::default());
    corpus.import([asked(10)]);
    let extractor = Arc::new(EditsWhileExtracting {
        corpus: corpus.clone(),
    });
    let live = worker(extractor, Arc::new(FakeAskStore::default()));
    let backlog = BacklogExtractionWorker::new(Arc::new(live), corpus.clone());

    assert_eq!(backlog.run_once().await.unwrap(), 1);
    assert!(corpus.is_pending(10));
    assert_eq!(backlog.run_once().await.unwrap(), 1);
}

/// A store that cannot write the asks of message 10. Nothing else is called on it.
#[derive(Default)]
struct ExplodingStore {
    recorded: Shared<Vec<i64>>,
}

#[async_trait]
impl AskStore for ExplodingStore {
    async fn record_asks(&self, source_message_id: i64, asks: &[Ask]) -> anyhow::Result<u64> {
        anyhow::ensure!(source_message_id != 10, "store unavailable");
        self.recorded.lock().push(source_message_id);
        Ok(asks.len() as u64)
    }

    async fn obligations(
        &self,
        _: &Viewer,
        _: &ObligationRequest,
    ) -> anyhow::Result<Vec<ReportedAsk>> {
        unreachable!()
    }

    async fn count_outstanding(&self, _: &Viewer, _: &ObligationRequest) -> anyhow::Result<i64> {
        unreachable!()
    }

    async fn apply_correction(
        &self,
        _: &Viewer,
        _: &Correction,
    ) -> anyhow::Result<CorrectionOutcome> {
        unreachable!()
    }

    async fn record_reaction(
        &self,
        _: i64,
        _: &PersonRef,
        _: &str,
        _: DateTime<Utc>,
        _: &BTreeSet<String>,
    ) -> anyhow::Result<u64> {
        unreachable!()
    }

    async fn remove_reaction(
        &self,
        _: i64,
        _: &PersonRef,
        _: &str,
        _: &BTreeSet<String>,
    ) -> anyhow::Result<u64> {
        unreachable!()
    }

    async fn refresh_state(
        &self,
        _: DateTime<Utc>,
        _: TimeDelta,
        _: &BTreeSet<String>,
    ) -> anyhow::Result<StateRefresh> {
        unreachable!()
    }
}

/// A worker that dies on one bad batch stops extracting entirely, and the only symptom is that
/// obligations quietly stop appearing.
#[tokio::test]
async fn a_batch_that_fails_is_left_for_the_next_pass() {
    let corpus = Arc::new(FakeLedger::default());
    corpus.import([asked(10), in_private(asked(11))]);
    let store = Arc::new(ExplodingStore::default());
    let extractor = Arc::new(StubExtractor::asks([extracted()]));
    let live = Arc::new(worker(extractor, store.clone()));
    let backlog = BacklogExtractionWorker::new(live, corpus.clone());

    backlog.run_once().await.unwrap();

    assert_eq!(backlog.progress().batches_failed, 1);
    assert!(corpus.is_pending(10));
    assert!(!corpus.is_pending(11));
    assert_eq!(store.recorded.get(), [11]);
}

#[tokio::test]
async fn a_mark_that_cannot_be_written_costs_a_repeat_not_the_pass() {
    let backlog = backlog([asked(10)]);
    backlog.corpus.corpus.lock().fail_records = true;
    assert_eq!(backlog.run().await, 1);
    assert_eq!(backlog.asks.all().len(), 1);
    assert!(backlog.corpus.is_pending(10));
}

/// Extraction is a model call per candidate, so a pass that read a year of archive in one go would
/// spend the budget in a minute.
#[tokio::test]
async fn one_pass_reads_a_bounded_slice_of_history() {
    let limits = BacklogLimits {
        messages_per_pass: 10,
        batch_messages: 5,
        ..BacklogLimits::default()
    };
    let backlog = backlog_reading(many(50), limits);
    assert_eq!(backlog.run().await, 10);
    assert_eq!(backlog.extractor.calls.lock().len(), 10);
    assert_eq!(backlog.worker.progress().batches, 2);
}

fn reading(messages_per_pass: usize) -> BacklogLimits {
    BacklogLimits {
        messages_per_pass,
        ..BacklogLimits::default()
    }
}

/// Recent obligations are the ones somebody still cares about.
#[tokio::test]
async fn the_newest_history_drains_first() {
    let backlog = backlog_reading([asked(10), at(asked(11), 60 * 24 * 30)], reading(1));
    backlog.run().await;
    let calls = backlog.extractor.calls.get();
    let read: Vec<_> = calls
        .iter()
        .map(|c| c.message.platform_message_id)
        .collect();
    assert_eq!(read, [11]);
}

/// A window is a conversation in one room; mixing two is context that never happened.
#[tokio::test]
async fn each_channel_is_extracted_as_its_own_conversation() {
    let elsewhere = in_private(message(11, cara(), "can you deploy it?"));
    let backlog = backlog([asked(10), elsewhere, at(asked(12), 1)]);
    backlog.run().await;
    let calls = backlog.extractor.calls.get();
    assert_eq!(calls.len(), 3);
    for call in calls {
        let channel = &call.message.channel;
        assert!(call.context.iter().all(|said| said.channel == *channel));
    }
}

/// A channel that left the indexing scope must not go on being paid for.
#[tokio::test]
async fn only_channels_in_scope_are_read() {
    let backlog = backlog([asked(10), in_private(asked(11))]);
    let worker = backlog.worker.with_channels(vec![open_channel()]);
    assert_eq!(worker.run_once().await.unwrap(), 1);
    assert!(backlog.corpus.is_pending(11));
}

/// A message read back out of the corpus has to bring its own mentions, or every "@bob can you..."
/// in history arrives looking like chatter.
#[tokio::test]
async fn a_backfilled_mention_still_says_who_the_ask_fell_to() {
    let source = mentioning(10, alice(), "@bob can you review this?", [bob()]);
    let backlog = backlog([source]);
    backlog.run().await;
    let asks = backlog.asks.all();
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].addressee.person(), Some(&bob()));
}

/// Otherwise every prose name in the archive resolves to nobody.
#[tokio::test]
async fn names_are_learned_from_backfilled_history() {
    let corpus = Arc::new(FakeLedger::default());
    let greeting = Message {
        author_display: "Cara".into(),
        ..message(9, cara(), "morning all")
    };
    let content = "could you get cara to review the migration";
    corpus.import([greeting, message(10, alice(), content)]);

    let to_cara = ExtractedAsk {
        addressee_hint: Some("cara".into()),
        ..extracted()
    };
    let directory = Arc::new(ObservedDirectory::default());
    let asks = Arc::new(FakeAskStore::default());
    let extraction = ExtractionService::new(
        Arc::new(StubExtractor::asks([to_cara])),
        asks.clone(),
        directory.clone(),
    );
    let live = ExtractionWorker::new(extraction).with_directory(directory);
    BacklogExtractionWorker::new(Arc::new(live), corpus)
        .run_once()
        .await
        .unwrap();

    // "morning all" is a group address, so it is read too.
    let mut asks = asks.all().into_iter();
    let ask = asks.find(|ask| ask.source_message_id == 10).unwrap();
    assert_eq!(ask.addressee.person(), Some(&cara()));
}

/// Counters that only rise say the pass ran; they cannot say it is keeping up.
#[tokio::test]
async fn progress_says_how_much_is_left() {
    let backlog = backlog_reading(many(5), reading(2));
    backlog.run().await;
    let reported = backlog.worker.progress().as_json();
    assert_eq!(reported["messages"], 2);
    assert_eq!(reported["recorded"], 2);
    assert_eq!(reported["pending"], 3);
    assert!(reported["last_pass_at"].is_f64());

    backlog.run().await;
    backlog.run().await;
    assert_eq!(backlog.worker.progress().pending, 0);
}

#[tokio::test]
async fn a_deleted_message_is_never_offered_for_extraction() {
    let deleted = Message {
        deleted_at: Some(t0()),
        ..asked(10)
    };
    let backlog = backlog([deleted]);
    assert_eq!(backlog.run().await, 0);
    assert_eq!(backlog.extractor.calls.get(), []);
}

// --- an edited message is read with the conversation it was said in ---------

/// Finds the decision only when the proposal it settles is in view.
///
/// What a real model does with "fechou, vamos com isso": the conclusion names nothing, so read on
/// its own it concludes nothing.
#[derive(Default)]
struct NeedsTheProposal {
    read: Shared<Vec<String>>,
}

#[async_trait]
impl AskExtractor for NeedsTheProposal {
    async fn extract(&self, candidate: &AskCandidate) -> anyhow::Result<Extraction> {
        self.read.lock().push(candidate.message.content.clone());
        let mut shown = candidate.context.iter();
        let deploy = ExtractedDecision {
            summary: "O deploy passa a ser na sexta".into(),
            topic: "deploy".into(),
            confidence: 0.9,
        };
        let is_settled = shown.any(|said| said.content.contains("deploy na sexta?"));
        Ok(Extraction {
            asks: vec![],
            decisions: is_settled.then_some(deploy).into_iter().collect(),
        })
    }
}

/// A typo fix must not withdraw the decision.
///
/// After an edit only the edited message is pending, so the backlog pass reads it on its own. Shown
/// alone, a conclusion that only names what was chosen in the message before it reads as no
/// decision, and the re-run replaces the message's decisions with that nothing.
#[tokio::test]
async fn an_edited_conclusion_is_read_with_the_proposal_it_settled() {
    let corpus = Arc::new(FakeLedger::default());
    corpus.import([
        message(9, bob(), "bora fazer o deploy na sexta?"),
        at(message(10, alice(), "fechou, vamos com isso"), 1),
    ]);
    let decisions = Arc::new(FakeDecisionStore::default());
    let extractor = Arc::new(NeedsTheProposal::default());
    let store = Arc::new(FakeAskStore::default());
    let extraction = ExtractionService::new(extractor.clone(), store, nobody())
        .with_decisions(decisions.clone());
    let live = Arc::new(ExtractionWorker::new(extraction));
    let backlog = BacklogExtractionWorker::new(live, corpus.clone());
    let key = decision_key(10, "deploy");
    backlog.run_once().await.unwrap();
    assert!(decisions.decisions.lock().contains_key(&key));

    let edited = "fechou, vamos com isso!";
    corpus.edit(10, edited);
    assert_eq!(backlog.run_once().await.unwrap(), 1);

    assert_eq!(extractor.read.get().last().unwrap(), edited);
    let kept = decisions.decisions.lock()[&key].clone();
    assert_eq!(kept.evidence_message_ids, [10, 9]);
}

#[tokio::test]
async fn the_reply_parent_of_an_edited_message_is_read_from_the_corpus() {
    let answer = at(reply(10, alice(), "fechado", 9), 1);
    let backlog = backlog([message(9, bob(), "deploy na sexta?"), answer]);
    backlog.run().await;
    backlog.corpus.edit(10, "fechado!");
    backlog.run().await;

    let edited = backlog.extractor.calls.get().pop().unwrap();
    assert_eq!(edited.message.content, "fechado!");
    assert_eq!(edited.reply_parent.unwrap().platform_message_id, 9);
}

/// Extracting without it could withdraw a real decision, so it waits.
#[tokio::test]
async fn a_chunk_whose_conversation_cannot_be_read_is_retried() {
    let backlog = backlog([asked(10)]);
    backlog.corpus.corpus.lock().fail_context = true;
    assert_eq!(backlog.run().await, 0);
    assert_eq!(backlog.extractor.calls.get(), []);
    assert!(backlog.corpus.is_pending(10));
    assert_eq!(backlog.worker.progress().batches_failed, 1);
}

// --- the live pass ----------------------------------------------------------

struct Live {
    extractor: Arc<StubExtractor>,
    worker: ExtractionWorker,
}

fn live() -> Live {
    let extractor = Arc::new(StubExtractor::asks([extracted()]));
    let worker = worker(extractor.clone(), Arc::new(FakeAskStore::default()));
    Live { extractor, worker }
}

/// Without this every live message is extracted twice: once from the queue and once from the
/// corpus, on two separate bills.
#[tokio::test]
async fn the_live_pass_records_what_it_extracted() {
    let corpus = Arc::new(FakeLedger::default());
    corpus.import([asked(10)]);
    let worker = live()
        .worker
        .with_window_messages(1)
        .records_through(corpus.clone());
    worker.submit(asked(10));
    worker.run_once().await;

    assert!(!corpus.is_pending(10));
    let backlog = BacklogExtractionWorker::new(Arc::new(worker), corpus);
    assert_eq!(backlog.run_once().await.unwrap(), 0);
}

/// The live pass must not depend on a ledger.
#[tokio::test]
async fn a_worker_with_no_ledger_still_extracts() {
    let worker = live().worker.with_window_messages(1);
    worker.submit(asked(10));
    assert_eq!(worker.run_once().await, 1);
    assert_eq!(worker.progress().recorded, 1);
}

/// The last messages of a conversation must not wait for the next one to start.
#[tokio::test(start_paused = true)]
async fn a_partial_batch_waits_only_so_long() {
    let Live { extractor, worker } = live();
    worker.submit(asked(10));
    assert_eq!(worker.run_once().await, 0);
    assert_eq!(worker.progress().buffered, 1);

    tokio::time::advance(Duration::from_secs(29)).await;
    assert_eq!(worker.run_once().await, 0);
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(worker.run_once().await, 1);
    assert_eq!(extractor.calls.lock().len(), 1);
    assert_eq!(worker.progress().buffered, 0);
}

/// A reply to the previous batch still knows whom it answers, and that batch is not paid for again.
#[tokio::test]
async fn the_last_batch_is_carried_as_reply_parents() {
    let Live { extractor, worker } = live();
    worker.submit(message(9, bob(), "migration is merged"));
    worker.flush_all().await;
    worker.submit(reply(10, alice(), "re-run it please", 9));
    worker.flush_all().await;

    let calls = extractor.calls.get();
    assert_eq!(calls.len(), 1);
    let parent = calls[0].reply_parent.as_ref().unwrap();
    assert_eq!(parent.platform_message_id, 9);
    assert_eq!(calls[0].context, []);
}

/// A full queue costs extractions, never ingestion, and says so.
#[tokio::test]
async fn a_full_queue_drops_and_counts() {
    let worker = live().worker.with_max_queued(1);
    assert!(worker.submit(asked(10)));
    assert!(!worker.submit(asked(11)));
    let progress = worker.progress();
    assert_eq!((progress.queued, progress.dropped), (1, 1));
}
