//! Per-person opt-out: withdrawing from the corpus, and staying withdrawn.
//!
//! What has to hold for this to be an opt-out rather than a gesture:
//!
//! - **It covers everything the person put in.** Messages, the windows built over them, the asks
//!   extracted from them, the reactions they left, and the documents they uploaded.
//! - **It survives re-ingestion.** Backfill re-reads history from the platform, which still has the
//!   messages. So the enforcement is a database trigger: a row whose author has opted out is dropped
//!   before it is stored, whatever issued the INSERT. `excludes` and `filter_messages` below save a
//!   round trip; they are not the guarantee.
//! - **It covers what they asked and told the assistant.** Conversation memory, personal facts,
//!   scheduled tasks and MCP tokens are purged by a trigger on `person_opt_out` itself, which calls
//!   the SQL function `purge_person_derived(person_id)`, in the same transaction as the flag. No
//!   call here, so no path that records an exclusion can forget that half. A new table holding
//!   person data adds its DELETE there.
//! - **It covers the traces of what they asked and wrote.** Every such trace is marked as pending
//!   deletion, and a search by their platform id is queued for traces exported before the asker was
//!   recorded. Marking, not deleting: a destination that is down must delay the deletion rather than
//!   lose it. The ingest process performs both.
//! - **The flag lands before the purge.** In the other order there is a window in which a backfill
//!   page re-imports exactly what was just removed, and the opt-out reports success.
//!
//! Opting back in clears the exclusion and restores nothing.
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;

use crate::domain::{identity::PersonRef, messages::Message};

/// What was removed from the conversation corpus for one person.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PersonPurge {
    pub windows: u64,
    pub messages: u64,
    pub asks: u64,
    pub reactions: u64,
    pub mentions: u64,
    pub decisions: u64,
    pub fetch_records: u64,
}

impl PersonPurge {
    pub fn total(&self) -> u64 {
        self.windows
            + self.messages
            + self.asks
            + self.reactions
            + self.mentions
            + self.decisions
            + self.fetch_records
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptOutReport {
    pub person: PersonRef,
    pub corpus: PersonPurge,
    pub documents: u64,
    /// Scheduled for deletion, not removed: the ingest process deletes them.
    pub traces: i64,
}

impl OptOutReport {
    pub fn total(&self) -> u64 {
        self.corpus.total() + self.documents
    }
}

/// Storage for the exclusion list and the purge that goes with it.
#[async_trait]
pub trait OptOutRegistry: Send + Sync {
    /// Records the exclusion. Idempotent; re-recording updates the reason.
    async fn record_opt_out(&self, person: &PersonRef, reason: &str) -> anyhow::Result<()>;

    /// Stops excluding this person. Restores nothing that was purged.
    async fn clear_opt_out(&self, person: &PersonRef) -> anyhow::Result<()>;

    async fn is_opted_out(&self, person: &PersonRef) -> anyhow::Result<bool>;

    /// Removes everything this person contributed to the conversation corpus.
    ///
    /// Includes the windows their messages appear in, in full: a window is one block of text, so the
    /// only way to remove their words from it is to remove it and let the surviving neighbours be
    /// re-formed without them.
    async fn purge_person(&self, person: &PersonRef) -> anyhow::Result<PersonPurge>;
}

/// The document corpus's half of an opt-out.
#[async_trait]
pub trait PersonDocumentPurge: Send + Sync {
    async fn purge_person_documents(&self, person: &PersonRef) -> anyhow::Result<u64>;
}

/// The trace store's half of an opt-out.
#[async_trait]
pub trait PersonTraces: Send + Sync {
    /// Marks the traces they asked or that quote them, and queues the search.
    ///
    /// Returns how many traces were marked. Must run before their messages are purged: the message
    /// rows are what say who wrote what a trace quotes.
    async fn request_deletion_for_person(&self, person: &PersonRef) -> anyhow::Result<i64>;
}

/// A missing document store or trace index leaves that half uncovered, which is logged as an error
/// at every opt-out: an operator reading a success line has no other way to find out.
pub struct OptOutService {
    registry: Arc<dyn OptOutRegistry>,
    documents: Option<Arc<dyn PersonDocumentPurge>>,
    traces: Option<Arc<dyn PersonTraces>>,
}

impl OptOutService {
    pub fn new(
        registry: Arc<dyn OptOutRegistry>,
        documents: Option<Arc<dyn PersonDocumentPurge>>,
        traces: Option<Arc<dyn PersonTraces>>,
    ) -> Self {
        Self {
            registry,
            documents,
            traces,
        }
    }

    pub async fn opt_out(&self, person: &PersonRef, reason: &str) -> anyhow::Result<OptOutReport> {
        self.exclude(person, reason).await?;
        let traces = self.withdraw_traces(person).await?;
        let (corpus, documents) = self.purge_contributions(person).await?;
        tracing::info!(
            %person,
            windows = corpus.windows,
            messages = corpus.messages,
            asks = corpus.asks,
            reactions = corpus.reactions,
            mentions = corpus.mentions,
            decisions = corpus.decisions,
            fetch_records = corpus.fetch_records,
            documents,
            traces,
            "optout.recorded"
        );
        Ok(OptOutReport {
            person: person.clone(),
            corpus,
            documents,
            traces,
        })
    }

    // The three steps of an opt-out, public because self-service erasure runs the same ones, each as
    // its own resumable step.

    /// Records the exclusion; the database purges everything derived from them.
    pub async fn exclude(&self, person: &PersonRef, reason: &str) -> anyhow::Result<()> {
        self.registry.record_opt_out(person, reason).await
    }

    /// Marks their asked and quoting traces for deletion. Before the purge: their message rows are
    /// what say who wrote what a trace quotes.
    pub async fn withdraw_traces(&self, person: &PersonRef) -> anyhow::Result<i64> {
        let Some(traces) = &self.traces else {
            tracing::error!(
                %person,
                hint = "no trace index wired; exported runs of this person remain",
                "optout.traces_not_covered"
            );
            return Ok(0);
        };
        traces.request_deletion_for_person(person).await
    }

    /// Their messages and everything built on them, then their documents.
    pub async fn purge_contributions(
        &self,
        person: &PersonRef,
    ) -> anyhow::Result<(PersonPurge, u64)> {
        let corpus = self.registry.purge_person(person).await?;
        Ok((corpus, self.purge_documents(person).await?))
    }

    async fn purge_documents(&self, person: &PersonRef) -> anyhow::Result<u64> {
        let Some(documents) = &self.documents else {
            tracing::error!(
                %person,
                hint = "no document store wired; uploads by this person remain indexed",
                "optout.documents_not_covered"
            );
            return Ok(0);
        };
        documents.purge_person_documents(person).await
    }

    /// Clears the exclusion. Nothing purged comes back.
    pub async fn opt_in(&self, person: &PersonRef) -> anyhow::Result<()> {
        self.registry.clear_opt_out(person).await?;
        tracing::info!(%person, "optout.cleared");
        Ok(())
    }

    pub async fn excludes(&self, person: &PersonRef) -> anyhow::Result<bool> {
        self.registry.is_opted_out(person).await
    }

    /// Drops messages by people who have opted out, before they are stored.
    ///
    /// An optimisation, not the enforcement point: a backfill of a channel an opted-out person talks
    /// in does not spend a round trip per message discovering that.
    pub async fn filter_messages(&self, messages: Vec<Message>) -> anyhow::Result<Vec<Message>> {
        let authors: BTreeSet<_> = messages.iter().map(|m| m.author.clone()).collect();
        let mut excluded = BTreeSet::new();
        for author in authors {
            if self.registry.is_opted_out(&author).await? {
                excluded.insert(author);
            }
        }
        if excluded.is_empty() {
            return Ok(messages);
        }
        let offered = messages.len();
        let kept: Vec<_> = messages
            .into_iter()
            .filter(|message| !excluded.contains(&message.author))
            .collect();
        let dropped = offered - kept.len();
        tracing::info!(dropped, people = excluded.len(), "optout.filtered");
        Ok(kept)
    }
}
