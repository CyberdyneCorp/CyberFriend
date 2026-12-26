//! Ingestion: live capture, resumable backfill, and window maintenance.
//!
//! Platform-agnostic. The Discord specifics live behind [`ChatSource`].
use std::{sync::Arc, time::Duration};

use anyhow::ensure;
use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::{scope::ScopeProvider, windowing::WindowBuilder};
use crate::{
    domain::{identity::ChannelRef, messages::Message},
    ports::{
        sources::{ChatSource, EmbeddingClient, SourceUnavailable},
        store::Store,
    },
};

/// The document corpus's view of a deletion.
///
/// Documents live in their own tables, so tombstoning a message does not withdraw the attachment it
/// carried. Without this the message disappears while its uploaded PDF stays searchable.
#[async_trait]
pub trait DocumentSink: Send + Sync {
    /// Returns how many documents were withdrawn.
    async fn handle_message_deleted(
        &self,
        message_id: i64,
        at: DateTime<Utc>,
    ) -> anyhow::Result<u64>;
}

/// The trace store's view of a deletion.
///
/// Tracing copies retrieved text into a second store that has no tombstones of its own. Without this
/// a message deleted from the corpus stays legible in every trace that quoted it.
#[async_trait]
pub trait TraceSink: Send + Sync {
    async fn withdraw_message(&self, message_id: i64) -> anyhow::Result<()>;
}

/// The decision log's view of a deletion.
///
/// A decision is a summary of the messages it rests on, kept in its own table. Deleting a message
/// tombstones the row, which no cascade sees, so without this the retracted words stay restated in
/// the decision.
#[async_trait]
pub trait DecisionSink: Send + Sync {
    /// Returns how many decisions were withdrawn.
    async fn withdraw_message(&self, message_id: i64) -> anyhow::Result<u64>;
}

/// Re-forms a channel's windows, reading and writing in one transaction, so that a deletion arriving
/// in between cannot end up published inside a freshly built live window.
#[async_trait]
pub trait Rewinder: Send + Sync {
    /// Returns how many windows the channel has from `since` on.
    async fn rewindow_channel(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
        windows: &WindowBuilder,
    ) -> anyhow::Result<u64>;
}

/// The most pages one sweep of a channel imports.
pub const MAX_BACKFILL_PAGES: usize = 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackfillReport {
    pub channel: ChannelRef,
    pub imported: u64,
    pub complete: bool,
    pub unavailable: bool,
}

/// What is known of a deletion besides the message's id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Deletion {
    /// When it was deleted; now, when `None`.
    pub at: Option<DateTime<Utc>>,
    pub channel: Option<ChannelRef>,
    pub created_at: Option<DateTime<Utc>>,
}

pub struct IngestService {
    source: Arc<dyn ChatSource>,
    store: Arc<dyn Store>,
    windows: WindowBuilder,
    /// A provider, read on every decision, never a copy: a set captured here is a channel an
    /// operator removed still being captured until somebody restarts ingest.
    scope: Arc<dyn ScopeProvider>,
    page_size: usize,
    documents: Option<Arc<dyn DocumentSink>>,
    traces: Option<Arc<dyn TraceSink>>,
    decisions: Option<Arc<dyn DecisionSink>>,
    rewinder: Option<Arc<dyn Rewinder>>,
}

impl IngestService {
    pub fn new(
        source: Arc<dyn ChatSource>,
        store: Arc<dyn Store>,
        windows: WindowBuilder,
        scope: Arc<dyn ScopeProvider>,
    ) -> Self {
        Self {
            source,
            store,
            windows,
            scope,
            page_size: 100,
            documents: None,
            traces: None,
            decisions: None,
            rewinder: None,
        }
    }

    pub fn with_page_size(mut self, page_size: usize) -> Self {
        self.page_size = page_size;
        self
    }

    pub fn with_documents(mut self, documents: Arc<dyn DocumentSink>) -> Self {
        self.documents = Some(documents);
        self
    }

    pub fn with_traces(mut self, traces: Arc<dyn TraceSink>) -> Self {
        self.traces = Some(traces);
        self
    }

    pub fn with_decisions(mut self, decisions: Arc<dyn DecisionSink>) -> Self {
        self.decisions = Some(decisions);
        self
    }

    /// Without a rewinder, `rewindow` does nothing.
    pub fn with_rewinder(mut self, rewinder: Arc<dyn Rewinder>) -> Self {
        self.rewinder = Some(rewinder);
        self
    }

    pub fn scope(&self) -> &Arc<dyn ScopeProvider> {
        &self.scope
    }

    pub fn is_indexed(&self, channel: &ChannelRef) -> bool {
        let scope = self.scope.current();
        scope.contains(&channel.platform_channel_id)
    }

    /// Persists one live message. Returns whether it was in scope.
    pub async fn capture(&self, message: &Message) -> anyhow::Result<bool> {
        if !self.is_indexed(&message.channel) {
            return Ok(false);
        }
        self.write(message).await?;
        Ok(true)
    }

    /// The same upsert as a new message: the revision key makes it idempotent, and content changing
    /// is exactly what the conflict clause updates.
    pub async fn handle_edit(&self, message: &Message) -> anyhow::Result<()> {
        self.capture(message).await?;
        Ok(())
    }

    /// Stores a message and schedules the channel's windows to be re-formed from it.
    ///
    /// Anything that changes a channel's content marks it, including edits and deletions. A trigger
    /// keyed on "this message has no window" can only fire once per message, so an edited message
    /// would keep its pre-edit window forever.
    async fn write(&self, message: &Message) -> anyhow::Result<()> {
        let store = &self.store;
        store.upsert_messages(std::slice::from_ref(message)).await?;
        let channel = &message.channel;
        store.mark_windows_dirty(channel, message.created_at).await
    }

    /// Withdraws a deleted message and everything built on it.
    ///
    /// Valid for an id we have never stored: the delete-before-insert case is the store's to make
    /// durable, not this layer's to detect.
    pub async fn handle_delete(
        &self,
        platform_message_id: i64,
        deletion: &Deletion,
    ) -> anyhow::Result<()> {
        let message_id = platform_message_id;
        let when = deletion.at.unwrap_or_else(Utc::now);
        self.store.tombstone_message(message_id, when).await?;
        if let Some(channel) = &deletion.channel {
            // The surviving neighbours must be re-formed without the retracted text; tombstoning the
            // window alone would take the whole conversation out of retrieval. The store marks this
            // too, from the message row, which covers callers that have no channel to give. The
            // watermark keeps the earliest of the two.
            let from = deletion.created_at.unwrap_or(when);
            self.store.mark_windows_dirty(channel, from).await?;
        }
        if let Some(documents) = &self.documents {
            let count = documents.handle_message_deleted(message_id, when).await?;
            if count > 0 {
                tracing::info!(message_id, count, "ingest.documents_withdrawn");
            }
        }
        if let Some(decisions) = &self.decisions {
            let count = decisions.withdraw_message(message_id).await?;
            if count > 0 {
                tracing::info!(message_id, count, "ingest.decisions_withdrawn");
            }
        }
        if let Some(traces) = &self.traces {
            // Last, so a trace store that is down delays the copy being withdrawn without delaying
            // the deletion itself.
            traces.withdraw_message(message_id).await?;
        }
        Ok(())
    }

    /// Imports one page of history, oldest-ward from the cursor.
    ///
    /// The cursor walks backwards, so recent history, which is what people ask about, is queryable
    /// while older history is still importing.
    pub async fn backfill_page(&self, channel: &ChannelRef) -> anyhow::Result<BackfillReport> {
        let report = |imported, complete| BackfillReport {
            channel: channel.clone(),
            imported,
            complete,
            unavailable: false,
        };
        if !self.is_indexed(channel) {
            return Ok(report(0, true));
        }

        let cursor = self.store.get_cursor(channel).await?;
        let page = match self.source.backfill(channel, cursor, self.page_size).await {
            Ok(page) => page,
            Err(error) if error.is::<SourceUnavailable>() => {
                // Could not be asked, so nothing is known about what remains. Reporting completion
                // here would retire the channel from backfill on the strength of a question never
                // answered.
                return Ok(BackfillReport {
                    unavailable: true,
                    ..report(0, false)
                });
            }
            Err(error) => return Err(error),
        };
        let Some(oldest) = page.oldest.map(|oldest| oldest.message_id) else {
            return Ok(report(0, true));
        };

        let written = match page.messages.as_slice() {
            [] => 0,
            messages => self.store.upsert_messages(messages).await?,
        };
        self.store.set_cursor(channel, oldest).await?;
        let fetched = page.messages.len();
        tracing::info!(%channel, fetched, written, oldest, "backfill.page");
        Ok(report(written, page.is_last))
    }

    /// Imports history until there is no more, at most `max_pages` pages.
    ///
    /// A source that cannot be asked stops this sweep without recording progress, so the next one
    /// starts from the same cursor and tries again.
    pub async fn backfill_channel(
        &self,
        channel: &ChannelRef,
        max_pages: usize,
    ) -> anyhow::Result<u64> {
        let mut total = 0;
        for _ in 0..max_pages {
            let report = self.backfill_page(channel).await?;
            total += report.imported;
            if report.complete || report.unavailable {
                break;
            }
        }
        Ok(total)
    }

    pub async fn rebuild_windows(
        &self,
        channel: &ChannelRef,
        messages: &[Message],
    ) -> anyhow::Result<u64> {
        let windows = self.windows.build(channel, messages);
        self.store.replace_windows(channel, &windows).await
    }

    /// Re-forms a channel's windows from `since`.
    pub async fn rewindow(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<u64> {
        match &self.rewinder {
            Some(store) => store.rewindow_channel(channel, since, &self.windows).await,
            None => Ok(0),
        }
    }

    /// Removes content for channels that have left indexing scope.
    pub async fn purge_unindexed(&self, channels: &[ChannelRef]) -> anyhow::Result<u64> {
        let mut removed = 0;
        for channel in channels {
            if !self.is_indexed(channel) {
                removed += self.store.purge_channel(channel).await?;
                tracing::info!(%channel, "ingest.purged_channel");
            }
        }
        Ok(removed)
    }
}

/// Drains the backlog of windows without a current embedding.
pub struct EmbeddingWorker {
    store: Arc<dyn Store>,
    embeddings: Arc<dyn EmbeddingClient>,
    batch_size: usize,
}

impl EmbeddingWorker {
    pub fn new(store: Arc<dyn Store>, embeddings: Arc<dyn EmbeddingClient>) -> Self {
        Self {
            store,
            embeddings,
            batch_size: 32,
        }
    }

    pub fn with_batch_size(mut self, batch_size: usize) -> Self {
        self.batch_size = batch_size;
        self
    }

    pub async fn run_once(&self) -> anyhow::Result<usize> {
        let pending = self
            .store
            .windows_missing_embeddings(self.batch_size)
            .await?;
        if pending.is_empty() {
            return Ok(0);
        }
        let texts: Vec<_> = pending.iter().map(|window| window.text.clone()).collect();
        let vectors = self.embeddings.embed(&texts).await?;
        for (window, vector) in pending.iter().zip(&vectors) {
            if let Some(id) = window.window_id {
                self.store.store_embedding(id, vector).await?;
            }
        }
        let (asked, given) = (pending.len(), vectors.len());
        ensure!(
            asked == given,
            "asked for {asked} embeddings, given {given}"
        );
        Ok(asked)
    }

    /// Runs until dropped. One failed batch does not end it; it waits only when nothing was done.
    pub async fn run_forever(&self, idle: Duration) {
        loop {
            let done = self.run_once().await.unwrap_or_else(|error| {
                tracing::error!(?error, "embedding.batch_failed");
                0
            });
            if done == 0 {
                tokio::time::sleep(idle).await;
            }
        }
    }
}
