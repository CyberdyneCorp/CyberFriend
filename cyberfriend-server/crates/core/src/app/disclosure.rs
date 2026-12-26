//! Bounding an answer by the audience that will receive it.
//!
//! Retrieval is scoped by audience at source, but every citation is checked again immediately before
//! delivery. The redundancy is deliberate: a defect in the answer service leaks to a whole channel
//! rather than to one person. Nothing reaches Discord without passing through here.
use async_trait::async_trait;

use crate::{
    domain::{
        audience::Audience,
        identity::{Channels, Viewer},
    },
    ports::answers::{Answer, Citation},
};

/// Shown when audience scoping had to discard evidence. Identical whether the cause was restricted
/// evidence or an upstream bug, and says nothing about what was found.
pub const SUPPRESSED_ANSWER: &str = "I can't answer that here. Ask me in a direct message and I'll \
     give you what you're allowed to see.";

/// Reports what scoping an answer to its audience cost this asker.
///
/// It returns channel identities and nothing else: what it inspects is by definition what the
/// audience may not receive, and the answer it informs is delivered to that audience.
#[async_trait]
pub trait WithheldEvidenceProbe: Send + Sync {
    /// Channels the asker may read, the audience may not, that hold content relevant to `text`.
    async fn withheld_channels(
        &self,
        asker: &Viewer,
        audience: &Audience,
        text: &str,
    ) -> anyhow::Result<Channels>;
}

/// An answer cleared for delivery, plus what the asker alone may be told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopedAnswer {
    pub answer: Answer,
    pub withheld_from_audience: Channels,
    /// A fixed notice shown after the answer and its sources, such as the one-time tracing notice.
    /// Kept apart so it is never remembered, truncated or cited as part of the answer.
    pub notice: String,
}

impl ScopedAnswer {
    /// Whether the asker gets a private note that a fuller answer exists. Only when they could
    /// themselves have seen the withheld evidence.
    pub fn should_notify_asker(&self) -> bool {
        !self.withheld_from_audience.is_empty()
    }
}

/// Drops any citation the audience may not read, and reports what was dropped.
///
/// The returned answer is safe to deliver to `audience`. `withheld_by_scoping` is what never reached
/// the answer because retrieval was scoped to the audience before it ran.
pub fn enforce_audience(
    answer: Answer,
    audience: &Audience,
    asker: &Viewer,
    withheld_by_scoping: &Channels,
) -> ScopedAnswer {
    // Channel permissions apply to corpus evidence only: a web result belongs to no channel.
    let refused = |c: &Citation| c.is_corpus() && !audience.permits(&c.channel);
    let dropped: Channels = answer
        .citations
        .iter()
        .filter(|c| refused(c))
        .map(|c| c.channel.clone())
        .collect();

    // Restricted to what the asker may read, because a notice about content they cannot see is
    // itself a disclosure, and to what the audience may not, because a channel the room can read was
    // not withheld from it.
    let withheld = [&dropped, &answer.withheld_channels, withheld_by_scoping]
        .into_iter()
        .flatten()
        .filter(|c| asker.may_read(c) && !audience.permits(c))
        .cloned()
        .collect();

    // The public answer must give no sign that anything was withheld. `withheld_by_scoping` leaves
    // it byte-identical to the one a restricted asker would get; only `dropped` changes it.
    let mut cleared = Answer {
        withheld_channels: Channels::new(),
        ..answer
    };
    if !dropped.is_empty() {
        // Scoping at source failed. Dropping the citations is not enough: `text` was synthesized
        // from evidence that included them, and prose cannot be filtered after the fact.
        tracing::error!(
            dropped_channels = ?dropped.iter().map(ToString::to_string).collect::<Vec<_>>(),
            audience_mode = audience.mode.as_str(),
            "disclosure.upstream_scoping_failure"
        );
        cleared.text = SUPPRESSED_ANSWER.into();
        cleared.citations = Vec::new();
        cleared.partial = true;
    }
    ScopedAnswer {
        answer: cleared,
        withheld_from_audience: withheld,
        notice: String::new(),
    }
}

pub fn withheld_notice(destination_name: &str) -> String {
    format!(
        "I left some things out of that answer because not everyone in {destination_name} can see \
         them. Ask me here and I'll give you the full version."
    )
}
