//! Answering "what did people ask me" and "what do I need to do".
//!
//! These are questions about *state* (who asked, of whom, is it still open), not about topical
//! resemblance, so they are answered by filtering records rather than by embedding the question and
//! hoping the right windows surface. That is the whole reason extraction exists.
//!
//! Every reported ask carries a citation back to the message it came from. An ask is the system's
//! inference about a person, so a reader has to be able to check it in one click; an uncheckable
//! claim about what somebody owes is worse than no claim at all.
use std::{collections::BTreeSet, sync::Arc};

use chrono::{DateTime, Utc};

use super::{
    model::{AskKind, AskPolicy, AskStatus, ObligationRequest, ReportedAsk},
    ports::AskStore,
};
use crate::{
    domain::identity::{ChannelRef, Channels, Viewer},
    ports::answers::{Answer, Citation},
    pytext,
};

/// Where a message can be opened.
pub type MessageUrl = Arc<dyn Fn(&ChannelRef, i64) -> String + Send + Sync>;

pub const NOTHING_OUTSTANDING: &str = "Nothing outstanding.";

/// How many asks one answer lists.
pub const OBLIGATIONS_LIMIT: usize = 50;

/// Deep link to a message, so a citation resolves in one click.
pub fn discord_message_url(guild_id: i64) -> MessageUrl {
    Arc::new(move |channel, message_id| {
        let channel_id = channel.platform_channel_id;
        format!("https://discord.com/channels/{guild_id}/{channel_id}/{message_id}")
    })
}

/// Reads obligations from state. Runs no similarity search.
pub struct ObligationService {
    store: Arc<dyn AskStore>,
    policy: AskPolicy,
    message_url: MessageUrl,
}

impl ObligationService {
    pub fn new(store: Arc<dyn AskStore>, policy: AskPolicy) -> Self {
        Self {
            store,
            policy,
            message_url: Arc::new(|channel, message_id| format!("{channel}/{message_id}")),
        }
    }

    pub fn with_message_url(mut self, message_url: MessageUrl) -> Self {
        self.message_url = message_url;
        self
    }

    /// What other people asked of the viewer in a period.
    ///
    /// Commitments are excluded: the viewer's own promises are things they said, not things that
    /// were asked of them, and mixing them makes the answer unverifiable.
    pub async fn asked_of_me(
        &self,
        viewer: &Viewer,
        since: Option<DateTime<Utc>>,
        until: Option<DateTime<Utc>>,
        limit: usize,
    ) -> anyhow::Result<Answer> {
        let request = ObligationRequest {
            since,
            until,
            kinds: BTreeSet::from([AskKind::Request, AskKind::Question]),
            include_commitments: false,
            ..self.request(limit)
        };
        self.answer(viewer, &request).await
    }

    /// Open asks addressed to the viewer, plus their own open commitments.
    pub async fn what_i_need_to_do(&self, viewer: &Viewer, limit: usize) -> anyhow::Result<Answer> {
        self.answer(viewer, &self.request(limit)).await
    }

    /// How many things are outstanding, counted under the same filter.
    ///
    /// Asks in channels the viewer may not read are not counted: a number that includes them reports
    /// the existence of a private conversation just as surely as quoting it would.
    pub async fn outstanding_count(&self, viewer: &Viewer) -> anyhow::Result<i64> {
        let request = self.request(OBLIGATIONS_LIMIT);
        self.store.count_outstanding(viewer, &request).await
    }

    /// Everything outstanding. The threshold is taken from policy, never from a caller: a
    /// sub-threshold extraction must not become an obligation because something downstream asked for
    /// more results.
    fn request(&self, limit: usize) -> ObligationRequest {
        ObligationRequest {
            min_confidence: self.policy.min_confidence,
            limit,
            ..ObligationRequest::default()
        }
    }

    async fn answer(&self, viewer: &Viewer, request: &ObligationRequest) -> anyhow::Result<Answer> {
        let found = self.store.obligations(viewer, request).await?;
        if found.is_empty() {
            // A successful answer, not an abstention: "nothing" is the true answer to the question.
            // It is a statement about every channel searched, so the turn is recalled only while the
            // viewer can still read all of them. Left undeclared, memory refuses to store it.
            return Ok(Answer {
                consulted_channels: Some(viewer.visible_channels.clone()),
                ..Answer::new(NOTHING_OUTSTANDING)
            });
        }

        let mut lines = vec![format!("{} outstanding:", found.len())];
        lines.extend(
            (1..)
                .zip(&found)
                .map(|(n, item)| format!("{n}. {} [{n}]", line(item))),
        );
        let channels: Channels = found.iter().map(|item| item.ask.channel.clone()).collect();
        tracing::info!(
            viewer = %viewer.person,
            reported = found.len(),
            channels = channels.len(),
            "asks.reported"
        );
        Ok(Answer {
            citations: found.iter().map(|item| self.cite(item)).collect(),
            partial: found.len() >= request.limit,
            // Declared, or memory drops the turn and "and the second one?" has nothing to refer to.
            consulted_channels: Some(channels),
            ..Answer::new(lines.join("\n"))
        })
    }

    /// Quotes the original words, not the extraction: the point of a citation is to let a reader
    /// check what the model claimed against what was actually written.
    fn cite(&self, item: &ReportedAsk) -> Citation {
        let ask = &item.ask;
        Citation::corpus(
            ask.channel.clone(),
            ask.source_message_id,
            &item.requester_display,
            pytext::head(&item.source_excerpt, self.policy.excerpt_chars),
            (self.message_url)(&ask.channel, ask.source_message_id),
        )
    }
}

fn line(item: &ReportedAsk) -> String {
    let ask = &item.ask;
    let when = ask.asked_at.date_naive();
    let who = &item.requester_display;
    let said = match ask.kind {
        AskKind::Request => format!("{who} asked you to"),
        AskKind::Question => format!("{who} asked you"),
        AskKind::Commitment => "you said you would".to_owned(),
    };
    let stale = match ask.status {
        AskStatus::Stale => " (stale)",
        AskStatus::Open | AskStatus::Answered => "",
    };
    format!("{when}: {said} {}{stale}", ask.text)
}
