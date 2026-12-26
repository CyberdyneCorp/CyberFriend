//! A person's conversation with the assistant, as the ask path uses it.
//!
//! - **Recall**, for one viewer in one location: the viewer decides whose conversation is read and
//!   which remembered turns survive the permission check.
//! - **Remember**, with the channels the answer drew on. An answer whose provenance nobody
//!   established is not remembered.
//! - **Summarise**, once a conversation outgrows its bound, on the cheap model and in the
//!   background. A question never waits on it.
//! - **Forget**, here or everywhere, and **retention**, as a sweep.
//!
//! Every failure on the answering side degrades to "no memory".
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use chrono::{DateTime, TimeDelta, Utc};
use tokio::task::JoinHandle;

pub use super::reasoning::prompts::SUMMARY_SYSTEM;
use super::{
    memory::{ConversationMemory, InvalidMemoryBound, NO_RECENT_TURNS, Provenance},
    reasoning::{ports::ChatModel, stages::render_memory},
};
use crate::{
    domain::identity::{PersonRef, Viewer},
    ports::{
        answers::Answer,
        facts::PersonFactEraser,
        memory::{ConversationLocation, MemoryPurge, MemoryStore, Recollection},
    },
    pytext,
};

pub use super::memory::DEFAULT_RECENT_TURNS;
pub const DEFAULT_SUMMARISE_AFTER_TURNS: usize = 12;
pub const DEFAULT_RETENTION_DAYS: i64 = 30;
pub const MAX_SUMMARY_CHARS: usize = 2000;

/// How much of a conversation is kept verbatim, and when it is condensed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryPolicy {
    recent_turns: usize,
    summarise_after_turns: usize,
}

impl Default for MemoryPolicy {
    fn default() -> Self {
        Self {
            recent_turns: DEFAULT_RECENT_TURNS,
            summarise_after_turns: DEFAULT_SUMMARISE_AFTER_TURNS,
        }
    }
}

impl MemoryPolicy {
    pub fn new(
        recent_turns: usize,
        summarise_after_turns: usize,
    ) -> Result<Self, InvalidMemoryBound> {
        if recent_turns == 0 {
            return Err(NO_RECENT_TURNS);
        }
        // At or below the verbatim window it would condense nothing: every turn it could replace is
        // one the recall still wants verbatim.
        if summarise_after_turns <= recent_turns {
            return Err(InvalidMemoryBound(
                "summarise_after_turns must exceed recent_turns",
            ));
        }
        Ok(Self {
            recent_turns,
            summarise_after_turns,
        })
    }

    pub fn recent_turns(&self) -> usize {
        self.recent_turns
    }

    pub fn summarise_after_turns(&self) -> usize {
        self.summarise_after_turns
    }
}

/// Replaces a conversation's older turns with one model-written summary.
pub struct ConversationSummariser {
    store: Arc<dyn MemoryStore>,
    model: Arc<dyn ChatModel>,
    policy: MemoryPolicy,
}

impl ConversationSummariser {
    pub fn new(
        store: Arc<dyn MemoryStore>,
        model: Arc<dyn ChatModel>,
        policy: MemoryPolicy,
    ) -> Self {
        Self {
            store,
            model,
            policy,
        }
    }

    /// The handle summaries are written with.
    pub fn model(&self) -> &Arc<dyn ChatModel> {
        &self.model
    }

    /// Condenses what is past the bound. Returns whether a summary was written.
    ///
    /// Only turns this viewer may read now reach the model. The store then replaces *every* turn up
    /// to the newest one summarised, readable or not, and records the union of their channels, so
    /// the summary is withheld until the person can read everything it replaced.
    pub async fn summarise(
        &self,
        viewer: &Viewer,
        location: &ConversationLocation,
    ) -> anyhow::Result<bool> {
        let policy = self.policy;
        // Twice the bound, so a summary that failed last time is caught up now rather than silently
        // dropping the turns past the limit.
        let limit = policy.summarise_after_turns * 2;
        let mut recalled = self.store.recall(viewer, location, limit).await?;
        if recalled.turns.len() <= policy.summarise_after_turns {
            return Ok(false);
        }
        recalled
            .turns
            .truncate(recalled.turns.len() - policy.recent_turns);
        let Some(newest) = recalled.turns.last().map(|turn| turn.turn_id) else {
            return Ok(false);
        };
        let shown = render_memory(&recalled);
        let condensed = self.model.complete_text(&SUMMARY_SYSTEM, &shown).await?;
        let text = pytext::head(pytext::strip(&condensed.text), MAX_SUMMARY_CHARS);
        if text.is_empty() {
            // It would replace real turns with nothing.
            tracing::warn!(%location, "memory.summary_empty");
            return Ok(false);
        }
        let written = self
            .store
            .record_summary(&viewer.person, location, text, newest)
            .await?;
        tracing::info!(
            person = %viewer.person,
            %location,
            turns = recalled.turns.len(),
            written,
            "memory.summarised"
        );
        Ok(written)
    }
}

type ConversationKey = (PersonRef, ConversationLocation);

/// Recall, remember, summarise and forget: the ask path's one collaborator.
pub struct Conversations {
    memory: ConversationMemory,
    summariser: Arc<ConversationSummariser>,
    /// The latest background summary of each conversation, so the same one is never summarised twice
    /// at once.
    pending: Mutex<HashMap<ConversationKey, JoinHandle<()>>>,
}

impl Conversations {
    /// `facts` is passed through so "forget everywhere" is one operation over one person.
    pub fn new(
        store: Arc<dyn MemoryStore>,
        summariser: ConversationSummariser,
        facts: Option<Arc<dyn PersonFactEraser>>,
    ) -> Result<Self, InvalidMemoryBound> {
        let recent_turns = summariser.policy.recent_turns;
        Ok(Self {
            memory: ConversationMemory::new(store, recent_turns, facts)?,
            summariser: Arc::new(summariser),
            pending: Mutex::default(),
        })
    }

    /// What condenses a conversation once it passes the bound.
    pub fn summariser(&self) -> &ConversationSummariser {
        &self.summariser
    }

    /// The viewer's own permitted conversation here, or nothing on any failure.
    pub async fn recall(&self, viewer: &Viewer, location: &ConversationLocation) -> Recollection {
        match self.memory.recall(viewer, location).await {
            Ok(recalled) => recalled,
            Err(error) => {
                tracing::error!(%location, ?error, "memory.recall_failed");
                Recollection::default()
            }
        }
    }

    /// Stores the turn, then condenses the conversation in the background.
    ///
    /// `answer.text` is what was delivered; its citations and consulted channels are what the run
    /// drew on, so passing the delivered answer's citations would under-report provenance whenever
    /// the audience guard dropped one. `informed_by` is the memory the run was shown.
    pub async fn remember(
        &self,
        viewer: &Viewer,
        location: &ConversationLocation,
        question: &str,
        answer: &Answer,
        informed_by: &Recollection,
    ) -> bool {
        let Some(consulted) = &answer.consulted_channels else {
            tracing::info!(
                %location,
                reason = "provenance_not_established",
                "memory.turn_not_stored"
            );
            return false;
        };
        let read = Provenance {
            consulted,
            informed_by,
        };
        let stored = self
            .memory
            .remember(viewer, location, question, answer, read)
            .await;
        match stored {
            Ok(stored) => {
                if stored {
                    self.schedule_summary(viewer, location);
                }
                stored
            }
            Err(error) => {
                tracing::error!(%location, ?error, "memory.remember_failed");
                false
            }
        }
    }

    /// Deletes this person's history here, or everywhere when `location` is `None`.
    pub async fn forget(
        &self,
        person: &PersonRef,
        location: Option<&ConversationLocation>,
    ) -> anyhow::Result<MemoryPurge> {
        self.memory.forget(person, location).await
    }

    /// Waits for background summaries. For shutdown and for tests.
    pub async fn drain(&self) {
        let pending: Vec<_> = self.pending().drain().map(|(_, task)| task).collect();
        for task in pending {
            if let Err(error) = task.await {
                tracing::error!(%error, "memory.summarise_failed");
            }
        }
    }

    fn pending(&self) -> MutexGuard<'_, HashMap<ConversationKey, JoinHandle<()>>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn schedule_summary(&self, viewer: &Viewer, location: &ConversationLocation) {
        let mut pending = self.pending();
        pending.retain(|_, task| !task.is_finished());
        let key = (viewer.person.clone(), location.clone());
        // One already running reads the store afresh, and the next turn will look again.
        pending.entry(key).or_insert_with(|| {
            let summariser = self.summariser.clone();
            let (viewer, location) = (viewer.clone(), location.clone());
            tokio::spawn(async move {
                // Off the answering path: the verbatim turns are still there, and the next turn
                // tries again.
                if let Err(error) = summariser.summarise(&viewer, &location).await {
                    tracing::error!(%location, ?error, "memory.summarise_failed");
                }
            })
        });
    }
}

/// Deletes remembered conversation older than the retention window.
pub struct MemoryRetention {
    store: Arc<dyn MemoryStore>,
    window: TimeDelta,
}

impl MemoryRetention {
    pub fn new(store: Arc<dyn MemoryStore>, window: TimeDelta) -> Result<Self, InvalidMemoryBound> {
        if window <= TimeDelta::zero() {
            return Err(InvalidMemoryBound("retention window must be positive"));
        }
        Ok(Self { store, window })
    }

    pub async fn sweep(&self, now: DateTime<Utc>) -> anyhow::Result<MemoryPurge> {
        let purge = self.store.purge_before(now - self.window).await?;
        if purge.total() > 0 {
            tracing::info!(
                turns = purge.turns,
                summaries = purge.summaries,
                "memory.retention_purged"
            );
        }
        Ok(purge)
    }
}
