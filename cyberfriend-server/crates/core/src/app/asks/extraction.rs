//! Turning candidate messages into recorded asks.
//!
//! Extraction runs here, on ingest, rather than when somebody asks a question. Extracting at query
//! time repeats identical work on every question, costs a full model run each time, and can only see
//! whatever retrieval happened to surface, which is how "what did people ask me today" quietly
//! misses things.
//!
//! Decisions ride the same call. They are written through their own store, in their own transaction:
//! a decision that fails to store must not cost the asks from the same message, nor the other way
//! round.
use std::{collections::BTreeSet, ops::AddAssign, sync::Arc};

use indexmap::{IndexMap, IndexSet};

use super::{
    candidates::CandidateFilter,
    model::{Ask, AskCandidate, AskPolicy, AskStatus, ExtractedAsk, ask_key},
    ports::{AskExtractor, AskStore},
    resolution::{PersonDirectory, resolve_addressee},
};
use crate::{
    app::decisions::{
        model::{Decision, ExtractedDecision, decision_key},
        ports::DecisionStore,
    },
    domain::messages::Message,
    ports::store::ExtractionContext,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtractionReport {
    pub candidates: u64,
    pub extracted: u64,
    pub recorded: u64,
    pub unattributed: u64,
    pub below_threshold: u64,
    pub failed: u64,
    pub decisions: u64,
    pub decisions_failed: u64,
}

impl AddAssign for ExtractionReport {
    fn add_assign(&mut self, one: Self) {
        self.candidates += one.candidates;
        self.extracted += one.extracted;
        self.recorded += one.recorded;
        self.unattributed += one.unattributed;
        self.below_threshold += one.below_threshold;
        self.failed += one.failed;
        self.decisions += one.decisions;
        self.decisions_failed += one.decisions_failed;
    }
}

/// Candidate filter, model call, addressee resolution, write.
pub struct ExtractionService {
    extractor: Arc<dyn AskExtractor>,
    store: Arc<dyn AskStore>,
    directory: Arc<dyn PersonDirectory>,
    candidates: CandidateFilter,
    policy: AskPolicy,
    decisions: Option<Arc<dyn DecisionStore>>,
}

impl ExtractionService {
    pub fn new(
        extractor: Arc<dyn AskExtractor>,
        store: Arc<dyn AskStore>,
        directory: Arc<dyn PersonDirectory>,
    ) -> Self {
        Self {
            extractor,
            store,
            directory,
            candidates: CandidateFilter::default(),
            policy: AskPolicy::default(),
            decisions: None,
        }
    }

    pub fn with_candidates(mut self, candidates: CandidateFilter) -> Self {
        self.candidates = candidates;
        self
    }

    pub fn with_policy(mut self, policy: AskPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Where decisions are recorded. Production always has one; without it they are dropped.
    pub fn with_decisions(mut self, decisions: Arc<dyn DecisionStore>) -> Self {
        self.decisions = Some(decisions);
        self
    }

    /// Extracts from one window's messages and records what was found.
    ///
    /// `around` is [`CandidateFilter::candidates`]'s: reply parents outside the window, and the
    /// corpus's own conversation before a message, for a batch that is not contiguous.
    pub async fn extract_window(
        &self,
        messages: &[Message],
        around: &ExtractionContext,
    ) -> anyhow::Result<ExtractionReport> {
        let candidates = self.candidates.candidates(messages, around);
        let mut report = ExtractionReport::default();
        for candidate in &candidates {
            report += self.extract_candidate(candidate).await?;
        }
        let read: BTreeSet<_> = candidates
            .iter()
            .map(|candidate| candidate.message.platform_message_id)
            .collect();
        let ids = messages.iter().map(|message| message.platform_message_id);
        let skipped: Vec<_> = ids.filter(|id| !read.contains(id)).collect();
        report += self.withdraw_decisions(&skipped).await;
        Ok(report)
    }

    /// One unreadable message must not stop ingest, so a failed model call is counted; a failed
    /// write of its asks is an error.
    pub async fn extract_candidate(
        &self,
        candidate: &AskCandidate,
    ) -> anyhow::Result<ExtractionReport> {
        let message_id = candidate.message.platform_message_id;
        let extracted = match self.extractor.extract(candidate).await {
            Ok(extracted) => extracted,
            Err(error) => {
                let channel = candidate.channel();
                tracing::error!(message_id, %channel, ?error, "asks.extraction_failed");
                return Ok(ExtractionReport {
                    candidates: 1,
                    failed: 1,
                    ..ExtractionReport::default()
                });
            }
        };

        // Deduplicated by key before the write: a model that reports the same obligation twice in
        // one message must not produce two of them.
        let asks = extracted.asks.iter().map(|item| self.ask(candidate, item));
        let unique: IndexMap<_, _> = asks.map(|ask| (ask.key.clone(), ask)).collect();
        let unique: Vec<_> = unique.into_values().collect();

        // Sub-threshold asks are recorded, not discarded. Storing them is how the threshold gets
        // tuned against reality; the read path is where they are kept out of answers.
        let recorded = self.store.record_asks(message_id, &unique).await?;
        tracing::debug!(
            message_id,
            signal = candidate.signal.as_str(),
            found = unique.len(),
            recorded,
            "asks.extracted"
        );
        let count =
            |holds: &dyn Fn(&Ask) -> bool| unique.iter().filter(|a| holds(a)).count() as u64;
        let mut report = ExtractionReport {
            candidates: 1,
            extracted: unique.len() as u64,
            recorded,
            unattributed: count(&|ask| !ask.addressee.is_attributed()),
            below_threshold: count(&|ask| !self.policy.presentable(ask.confidence)),
            ..ExtractionReport::default()
        };
        report += self.record_decisions(candidate, &extracted.decisions).await;
        Ok(report)
    }

    /// Replaces the message's decisions, even with none: that write is what withdraws a decision an
    /// edit took back.
    async fn record_decisions(
        &self,
        candidate: &AskCandidate,
        extracted: &[ExtractedDecision],
    ) -> ExtractionReport {
        let mut report = ExtractionReport::default();
        let Some(store) = &self.decisions else {
            return report;
        };
        let found = extracted.iter().map(|item| decision(candidate, item));
        let unique: IndexMap<_, _> = found.map(|item| (item.key.clone(), item)).collect();
        let unique: Vec<_> = unique.into_values().collect();
        let message_id = candidate.message.platform_message_id;
        match store.record_decisions(message_id, &unique).await {
            Ok(recorded) => report.decisions = recorded,
            Err(error) => {
                // The asks from this message are already stored.
                tracing::error!(message_id, ?error, "decisions.record_failed");
                report.decisions_failed = 1;
            }
        }
        report
    }

    /// Drops decisions from messages this pass read but did not send to the model.
    async fn withdraw_decisions(&self, message_ids: &[i64]) -> ExtractionReport {
        let mut report = ExtractionReport::default();
        let Some(store) = self.decisions.as_ref().filter(|_| !message_ids.is_empty()) else {
            return report;
        };
        if let Err(error) = store.withdraw(message_ids).await {
            // A stale decision is retried on the next edit.
            tracing::error!(
                count = message_ids.len(),
                ?error,
                "decisions.withdraw_failed"
            );
            report.decisions_failed = 1;
        }
        report
    }

    fn ask(&self, candidate: &AskCandidate, extracted: &ExtractedAsk) -> Ask {
        let message = &candidate.message;
        let addressee = resolve_addressee(candidate, extracted, self.directory.as_ref());
        Ask {
            key: ask_key(message.platform_message_id, extracted.kind, &addressee),
            source_message_id: message.platform_message_id,
            channel: message.channel.clone(),
            requester: message.author.clone(),
            addressee,
            kind: extracted.kind,
            text: extracted.text.clone(),
            confidence: extracted.confidence,
            asked_at: message.created_at,
            status: AskStatus::Open,
            thread_id: message.thread_id,
            closed_at: None,
            closed_by: None,
            ask_id: None,
        }
    }
}

fn decision(candidate: &AskCandidate, extracted: &ExtractedDecision) -> Decision {
    let message = &candidate.message;
    Decision {
        key: decision_key(message.platform_message_id, &extracted.topic),
        source_message_id: message.platform_message_id,
        channel: message.channel.clone(),
        author: message.author.clone(),
        summary: extracted.summary.clone(),
        topic: extracted.topic.clone(),
        confidence: extracted.confidence,
        decided_at: message.created_at,
        evidence_message_ids: evidence(candidate),
        thread_id: message.thread_id,
    }
}

/// Every message the model was shown: the source first, then its context.
///
/// The summary may quote any of them, so each one's deletion or opt-out has to be able to reach the
/// decision.
fn evidence(candidate: &AskCandidate) -> Vec<i64> {
    let shown = [&candidate.message]
        .into_iter()
        .chain(&candidate.context)
        .chain(&candidate.reply_parent);
    let ids: IndexSet<_> = shown.map(|message| message.platform_message_id).collect();
    ids.into_iter().collect()
}
