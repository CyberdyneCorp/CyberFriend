use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use indexmap::IndexMap;

use super::Shared;
use crate::{
    app::asks::{
        model::{
            Ask, AskKind, AskPolicy, AskStatus, ClosedBy, Correction, CorrectionOutcome,
            ObligationRequest, ReportedAsk, StateRefresh,
        },
        ports::AskStore,
        state::{Reaction, next_state},
    },
    domain::{
        identity::{PersonRef, Viewer},
        messages::Message,
    },
};

/// In-memory `AskStore` that keeps the rules the SQL keeps.
#[derive(Debug, Default)]
pub struct FakeAskStore {
    pub asks: Shared<IndexMap<String, Ask>>,
    pub corrections: Shared<BTreeMap<String, Correction>>,
    /// Each with the message it is on.
    pub reactions: Shared<Vec<(i64, Reaction)>>,
    pub messages: Shared<BTreeMap<i64, Message>>,
    /// Source messages that were deleted.
    pub deleted: Shared<BTreeSet<i64>>,
    pub writes: Shared<usize>,
    /// Source messages whose asks cannot be recorded.
    pub refused: Shared<BTreeSet<i64>>,
}

impl FakeAskStore {
    pub fn holding(asks: impl IntoIterator<Item = Ask>) -> Self {
        let asks = asks.into_iter().map(|ask| (ask.key.clone(), ask));
        Self {
            asks: Shared::new(asks.collect()),
            ..Self::default()
        }
    }

    /// The asks held, in the order they were first recorded.
    pub fn all(&self) -> Vec<Ask> {
        self.asks.lock().values().cloned().collect()
    }

    fn matching(&self, viewer: &Viewer, request: &ObligationRequest) -> Vec<Ask> {
        let corrections = self.corrections.lock();
        let deleted = self.deleted.lock();
        let outstanding = |ask: &Ask| {
            viewer.may_read(&ask.channel)
                && !deleted.contains(&ask.source_message_id)
                && !corrections.contains_key(&ask.key)
                && is_owed_by(ask, &viewer.person, request)
                && is_requested(ask, request)
        };
        self.all().into_iter().filter(outstanding).collect()
    }
}

fn is_owed_by(ask: &Ask, person: &PersonRef, request: &ObligationRequest) -> bool {
    let promised = ask.kind == AskKind::Commitment && ask.requester == *person;
    ask.addressee.person() == Some(person) || (request.include_commitments && promised)
}

fn is_requested(ask: &Ask, request: &ObligationRequest) -> bool {
    request.statuses.contains(&ask.status)
        && request.kinds.contains(&ask.kind)
        && ask.confidence >= request.min_confidence
        && request.since.is_none_or(|since| ask.asked_at >= since)
        && request.until.is_none_or(|until| ask.asked_at <= until)
}

#[async_trait]
impl AskStore for FakeAskStore {
    async fn record_asks(&self, source_message_id: i64, asks: &[Ask]) -> anyhow::Result<u64> {
        let is_refused = self.refused.lock().contains(&source_message_id);
        anyhow::ensure!(!is_refused, "store unavailable");
        *self.writes.lock() += 1;
        let corrections = self.corrections.lock();
        let mut held = self.asks.lock();
        held.retain(|key, old| {
            old.source_message_id != source_message_id
                || corrections.contains_key(key)
                || asks.iter().any(|new| new.key == *key)
        });
        for new in asks {
            // As the upsert: re-extraction updates content and leaves observed state alone.
            let previous = held.get(&new.key).unwrap_or(new);
            let merged = Ask {
                status: previous.status,
                closed_at: previous.closed_at,
                closed_by: previous.closed_by,
                ..new.clone()
            };
            held.insert(new.key.clone(), merged);
        }
        Ok(asks.len() as u64)
    }

    async fn obligations(
        &self,
        viewer: &Viewer,
        request: &ObligationRequest,
    ) -> anyhow::Result<Vec<ReportedAsk>> {
        let messages = self.messages.lock();
        let mut found = self.matching(viewer, request);
        found.sort_by_key(|ask| std::cmp::Reverse(ask.asked_at));
        found.truncate(request.limit);
        let report = |ask: Ask| ReportedAsk {
            requester_display: ask.requester.platform_user_id.to_string(),
            source_excerpt: messages
                .get(&ask.source_message_id)
                .map_or("hello".to_owned(), |message| message.content.clone()),
            ask,
        };
        Ok(found.into_iter().map(report).collect())
    }

    async fn count_outstanding(
        &self,
        viewer: &Viewer,
        request: &ObligationRequest,
    ) -> anyhow::Result<i64> {
        Ok(self.matching(viewer, request).len() as i64)
    }

    async fn apply_correction(
        &self,
        viewer: &Viewer,
        correction: &Correction,
    ) -> anyhow::Result<CorrectionOutcome> {
        let ask = self.asks.lock().get(&correction.ask_key).cloned();
        let is_readable = |ask: &Ask| {
            viewer.may_read(&ask.channel) && !self.deleted.lock().contains(&ask.source_message_id)
        };
        let Some(ask) = ask.filter(is_readable) else {
            return Ok(CorrectionOutcome::UnknownAsk);
        };
        if ask.addressee.person() != Some(&viewer.person) || correction.by != viewer.person {
            return Ok(CorrectionOutcome::NotAddressee);
        }
        let mut corrections = self.corrections.lock();
        corrections.insert(correction.ask_key.clone(), correction.clone());
        Ok(CorrectionOutcome::Applied)
    }

    async fn record_reaction(
        &self,
        source_message_id: i64,
        person: &PersonRef,
        emoji: &str,
        at: DateTime<Utc>,
        _acknowledging: &BTreeSet<String>,
    ) -> anyhow::Result<u64> {
        let reaction = Reaction {
            person: person.clone(),
            emoji: emoji.to_owned(),
            at,
        };
        self.reactions.lock().push((source_message_id, reaction));
        Ok(0)
    }

    async fn remove_reaction(
        &self,
        source_message_id: i64,
        person: &PersonRef,
        emoji: &str,
        _acknowledging: &BTreeSet<String>,
    ) -> anyhow::Result<u64> {
        let mut reactions = self.reactions.lock();
        let before = reactions.len();
        reactions.retain(|(on, reaction)| {
            *on != source_message_id || reaction.person != *person || reaction.emoji != emoji
        });
        Ok((before - reactions.len()) as u64)
    }

    async fn refresh_state(
        &self,
        now: DateTime<Utc>,
        stale_after: TimeDelta,
        _acknowledging: &BTreeSet<String>,
    ) -> anyhow::Result<StateRefresh> {
        let policy = AskPolicy {
            stale_after,
            ..AskPolicy::default()
        };
        let messages: Vec<_> = self.messages.lock().values().cloned().collect();
        let mut refreshed = StateRefresh::default();
        for ask in self.asks.lock().values_mut() {
            let all = self.reactions.get().into_iter();
            let on_it: Vec<_> = all
                .filter(|(on, _)| *on == ask.source_message_id)
                .map(|(_, reaction)| reaction)
                .collect();
            let transition = next_state(ask, &messages, &on_it, now, &policy);
            if transition.status == ask.status {
                continue;
            }
            ask.status = transition.status;
            ask.closed_at = transition.at;
            ask.closed_by = transition.by;
            match (transition.status, transition.by) {
                (AskStatus::Stale, _) => refreshed.marked_stale += 1,
                (_, Some(ClosedBy::Reply)) => refreshed.answered_by_reply += 1,
                _ => refreshed.answered_by_reaction += 1,
            }
        }
        Ok(refreshed)
    }
}
