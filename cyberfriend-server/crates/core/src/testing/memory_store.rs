//! Conversation memory in memory, with the permission rule of the SQL.
use std::collections::BTreeSet;

use anyhow::ensure;
use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::Shared;
use crate::{
    domain::identity::{ChannelRef, Channels, PersonRef, Viewer},
    ports::memory::{
        ConversationLocation, MemoryPurge, MemoryStore, Recollection, RememberedSummary,
        RememberedTurn,
    },
};

/// One remembered row: a turn or a summary, with whose it is and where it belongs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept<T> {
    pub person: PersonRef,
    pub location: ConversationLocation,
    pub row: T,
}

impl<T> Kept<T> {
    fn is_in(&self, person: &PersonRef, location: Option<&ConversationLocation>) -> bool {
        self.person == *person && location.is_none_or(|here| *here == self.location)
    }
}

/// One call of `recall`: who, where and at most how many turns.
pub type Recall = (Viewer, ConversationLocation, usize);

/// Recalls a row only when every channel it recorded is one the viewer can read now, and only under
/// the person and location it was written for. Anything looser would let tests pass over an ask path
/// that reads with the wrong key.
#[derive(Debug, Default)]
pub struct FakeMemoryStore {
    pub turns: Shared<Vec<Kept<RememberedTurn>>>,
    pub summaries: Shared<Vec<Kept<RememberedSummary>>>,
    pub recalls: Shared<Vec<Recall>>,
    pub fail_recall: bool,
    /// When rows are written.
    pub now: Shared<DateTime<Utc>>,
    /// Never reused, as the table's sequence: a summary deletes the turns that held earlier ids.
    pub last_id: Shared<i64>,
}

impl FakeMemoryStore {
    pub fn questions(&self) -> Vec<String> {
        let turns = self.turns.lock();
        turns.iter().map(|kept| kept.row.question.clone()).collect()
    }
}

/// The rows that go, taken out of `rows`.
fn take<T>(rows: &Shared<Vec<T>>, goes: impl Fn(&T) -> bool) -> Vec<T> {
    let mut rows = rows.lock();
    let (gone, kept) = std::mem::take(&mut *rows).into_iter().partition(goes);
    *rows = kept;
    gone
}

/// The platform is dropped, as the table stores bare channel ids.
fn ids(channels: &Channels) -> BTreeSet<i64> {
    channels.iter().map(|c| c.platform_channel_id).collect()
}

fn refs(channels: &Channels) -> Channels {
    let discord = |id| ChannelRef::new("discord", id);
    ids(channels).into_iter().map(discord).collect()
}

#[async_trait]
impl MemoryStore for FakeMemoryStore {
    async fn record_turn(
        &self,
        person: &PersonRef,
        location: &ConversationLocation,
        question: &str,
        answer: &str,
        source_channels: &Channels,
    ) -> anyhow::Result<bool> {
        let mut last_id = self.last_id.lock();
        *last_id += 1;
        self.turns.lock().push(Kept {
            person: person.clone(),
            location: location.clone(),
            row: RememberedTurn {
                turn_id: *last_id,
                question: question.into(),
                answer: answer.into(),
                asked_at: self.now.get(),
                source_channels: refs(source_channels),
            },
        });
        Ok(true)
    }

    async fn recall(
        &self,
        viewer: &Viewer,
        location: &ConversationLocation,
        turn_limit: usize,
    ) -> anyhow::Result<Recollection> {
        let recall = (viewer.clone(), location.clone(), turn_limit);
        self.recalls.lock().push(recall);
        ensure!(!self.fail_recall, "database went away");
        let readable = ids(&viewer.visible_channels);
        let summaries = self.summaries.lock();
        let summaries = summaries.iter().filter(|kept| {
            kept.is_in(&viewer.person, Some(location))
                && ids(&kept.row.covered_channels).is_subset(&readable)
        });
        let turns = self.turns.lock();
        let turns = turns.iter().filter(|kept| {
            kept.is_in(&viewer.person, Some(location))
                && ids(&kept.row.source_channels).is_subset(&readable)
        });
        let mut turns: Vec<_> = turns.map(|kept| kept.row.clone()).collect();
        turns.drain(..turns.len().saturating_sub(turn_limit));
        Ok(Recollection {
            summaries: summaries.map(|kept| kept.row.clone()).collect(),
            turns,
        })
    }

    async fn record_summary(
        &self,
        person: &PersonRef,
        location: &ConversationLocation,
        text: &str,
        through_turn_id: i64,
    ) -> anyhow::Result<bool> {
        let replaced = take(&self.turns, |kept| {
            kept.is_in(person, Some(location)) && kept.row.turn_id <= through_turn_id
        });
        let old = take(&self.summaries, |kept| kept.is_in(person, Some(location)));
        if replaced.is_empty() && old.is_empty() {
            return Ok(false);
        }
        let turned = replaced.iter().flat_map(|kept| &kept.row.source_channels);
        let covered = old.iter().flat_map(|kept| &kept.row.covered_channels);
        self.summaries.lock().push(Kept {
            person: person.clone(),
            location: location.clone(),
            row: RememberedSummary {
                text: text.into(),
                through_turn_id,
                created_at: self.now.get(),
                covered_channels: turned.chain(covered).cloned().collect(),
            },
        });
        Ok(true)
    }

    async fn forget(
        &self,
        person: &PersonRef,
        location: Option<&ConversationLocation>,
    ) -> anyhow::Result<MemoryPurge> {
        let turns = take(&self.turns, |kept| kept.is_in(person, location));
        let summaries = take(&self.summaries, |kept| kept.is_in(person, location));
        Ok(purged(turns.len(), summaries.len()))
    }

    async fn purge_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<MemoryPurge> {
        let turns = take(&self.turns, |kept| kept.row.asked_at < cutoff);
        let summaries = take(&self.summaries, |kept| kept.row.created_at < cutoff);
        Ok(purged(turns.len(), summaries.len()))
    }
}

fn purged(turns: usize, summaries: usize) -> MemoryPurge {
    MemoryPurge {
        turns: turns as u64,
        summaries: summaries as u64,
    }
}
