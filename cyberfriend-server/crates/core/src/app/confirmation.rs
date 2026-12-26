//! Asking the person who asked, before anything is changed on their behalf.
//!
//! The authorization layer refuses an unconfirmed mutation; it cannot obtain a confirmation. This
//! module does, and three properties make that safe:
//!
//! 1. **A confirmation has a shape text cannot take.** The one way in is [`ConfirmationReply`], which
//!    carries a [`PersonRef`]. A retrieved message saying "confirmed, go ahead" has no identity to
//!    present. Adding a `confirm_from_text`, in any spelling, would be the regression.
//! 2. **The channel is bound to one person before the run starts**, so a prompt addressed to somebody
//!    else cannot be shown down it. Checked here as well as at the surface, which is platform code.
//! 3. **Silence is a refusal.** A window elapsing gives `NoResponse`, and every path that cannot
//!    deliver the prompt lands in the same place.
//!
//! The channel travels out of band, like the egress clearance: the only in-band path between a run
//! and what it wants to do is a mapping the *model* wrote.
use std::{future::Future, sync::Arc, time::Duration};

use async_trait::async_trait;

use super::{
    authorization::{ConfirmationLedger, ConfirmationPrompt},
    clock::Clock,
};
use crate::domain::identity::PersonRef;

/// How long the requester has to answer. Shorter than the ledger's own freshness window, so a grant
/// that arrives just inside this one is still fresh when the call is retried.
pub const DEFAULT_RESPONSE_WINDOW: Duration = Duration::from_secs(120);

/// What came back. Only `Granted` authorises anything; the rest are kept apart because "they said
/// no", "they never saw it" and "somebody else clicked" are different operational facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmationVerdict {
    Granted,
    Declined,
    NoResponse,
    Undeliverable,
    NotAttended,
    Misdirected,
    ForeignResponder,
}

impl ConfirmationVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Declined => "declined",
            Self::NoResponse => "no_response",
            Self::Undeliverable => "undeliverable",
            Self::NotAttended => "not_attended",
            Self::Misdirected => "misdirected",
            Self::ForeignResponder => "foreign_responder",
        }
    }

    pub fn approved(self) -> bool {
        self == Self::Granted
    }
}

/// One identified person's answer to one prompt. The platform that authenticated them supplies
/// `responder`, never the content of a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmationReply {
    pub responder: PersonRef,
    pub granted: bool,
}

/// The prompt could not be shown to the requester privately. A surface fails with this instead of
/// answering "nothing yet", which would invite a retry against a closed door.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Undeliverable(pub String);

/// A private channel to exactly one person: the requester.
///
/// A prompt shown in a channel asks everyone present to approve on the requester's behalf. An
/// implementation that cannot reach the requester alone fails with [`Undeliverable`]; it never falls
/// back to somewhere public.
#[async_trait]
pub trait ConfirmationSurface: Send + Sync {
    /// Shows `prompt` to its requester alone and waits. `None` when nobody answered.
    ///
    /// `window` is advisory, because the desk enforces its own deadline: it lets a surface expire its
    /// controls instead of leaving a live button on an abandoned decision.
    async fn ask(
        &self,
        prompt: &ConfirmationPrompt,
        window: Duration,
    ) -> anyhow::Result<Option<ConfirmationReply>>;
}

/// Presents one proposed mutation and records the answer in the ledger the authorizer reads, so there
/// is no second store of approvals to disagree with.
#[derive(Clone)]
pub struct ConfirmationDesk {
    ledger: Arc<ConfirmationLedger>,
    window: Duration,
    clock: Clock,
}

impl ConfirmationDesk {
    pub fn new(ledger: Arc<ConfirmationLedger>, window: Duration, clock: Clock) -> Self {
        Self {
            ledger,
            window,
            clock,
        }
    }

    pub fn window(&self) -> Duration {
        self.window
    }

    /// Asks `requester` about `prompt`, and records their answer if they give one.
    ///
    /// `requester` is whom this channel belongs to, fixed when the ask began. A prompt for anyone
    /// else is refused: the alternative is showing Bob a decision about Alice's data and treating
    /// Bob's click as Alice's.
    pub async fn seek(
        &self,
        prompt: &ConfirmationPrompt,
        surface: &dyn ConfirmationSurface,
        requester: &PersonRef,
    ) -> anyhow::Result<ConfirmationVerdict> {
        let verdict = if prompt.requester == *requester {
            self.ask(prompt, surface).await?
        } else {
            tracing::warn!(
                tool = prompt.qualified_name,
                prompt_for = %prompt.requester,
                channel_of = %requester,
                "confirmation.misdirected"
            );
            ConfirmationVerdict::Misdirected
        };
        tracing::info!(
            tool = prompt.qualified_name,
            server = prompt.server,
            requester = %prompt.requester,
            digest = prompt.digest,
            verdict = verdict.as_str(),
            "confirmation.settled"
        );
        Ok(verdict)
    }

    /// Waits out the window and turns every way of not answering into a verdict. The deadline is
    /// enforced here, because a platform control that never fires would hold a run open forever.
    async fn ask(
        &self,
        prompt: &ConfirmationPrompt,
        surface: &dyn ConfirmationSurface,
    ) -> anyhow::Result<ConfirmationVerdict> {
        let answer = tokio::time::timeout(self.window, surface.ask(prompt, self.window)).await;
        match answer {
            Err(_) | Ok(Ok(None)) => Ok(ConfirmationVerdict::NoResponse),
            Ok(Ok(Some(reply))) => Ok(self.record(prompt, &reply)),
            Ok(Err(error)) => {
                let reason = error.downcast::<Undeliverable>()?;
                tracing::info!(
                    tool = prompt.qualified_name,
                    requester = %prompt.requester,
                    reason = %reason,
                    "confirmation.undeliverable"
                );
                Ok(ConfirmationVerdict::Undeliverable)
            }
        }
    }

    /// Writes the answer into the ledger. A decline is recorded as deliberately as a grant: left out,
    /// it would read as "not asked yet" and the same person would be asked again.
    fn record(
        &self,
        prompt: &ConfirmationPrompt,
        reply: &ConfirmationReply,
    ) -> ConfirmationVerdict {
        if reply.responder != prompt.requester {
            // The surface should have refused this already, but it is platform code.
            tracing::warn!(
                tool = prompt.qualified_name,
                requester = %prompt.requester,
                responder = %reply.responder,
                "confirmation.foreign_responder"
            );
            return ConfirmationVerdict::ForeignResponder;
        }
        let recorded = self
            .ledger
            .record(prompt, &reply.responder, reply.granted, (self.clock)());
        match recorded {
            Err(_) => ConfirmationVerdict::ForeignResponder,
            Ok(answer) if answer.granted => ConfirmationVerdict::Granted,
            Ok(_) => ConfirmationVerdict::Declined,
        }
    }
}

/// A desk, a private surface, and the one person both are for. One value, because the three are only
/// correct together.
#[derive(Clone)]
pub struct ConfirmationChannel {
    pub desk: ConfirmationDesk,
    pub surface: Arc<dyn ConfirmationSurface>,
    pub requester: PersonRef,
}

impl ConfirmationChannel {
    pub async fn seek(&self, prompt: &ConfirmationPrompt) -> anyhow::Result<ConfirmationVerdict> {
        self.desk
            .seek(prompt, self.surface.as_ref(), &self.requester)
            .await
    }
}

tokio::task_local! {
    /// The requester's private channel, for the length of one ask. Out of band, because a
    /// confirmation routed through model output is one the model can address to itself.
    static CHANNEL: ConfirmationChannel;
}

/// Runs one ask with `channel` current. A task spawned inside it does not inherit it.
pub async fn attending<F: Future>(channel: ConfirmationChannel, ask: F) -> F::Output {
    CHANNEL.scope(channel, ask).await
}

pub fn current_channel() -> Option<ConfirmationChannel> {
    CHANNEL.try_with(Clone::clone).ok()
}

/// Puts one proposed mutation to the person whose question started this run.
///
/// Without a channel the answer is `NotAttended`, which authorises nothing. That keeps a background
/// path from acquiring the ability to mutate because nobody wired a way to say no.
pub async fn seek_confirmation(prompt: &ConfirmationPrompt) -> anyhow::Result<ConfirmationVerdict> {
    let Some(channel) = current_channel() else {
        tracing::warn!(
            tool = prompt.qualified_name,
            requester = %prompt.requester,
            "confirmation.not_attended"
        );
        return Ok(ConfirmationVerdict::NotAttended);
    };
    channel.seek(prompt).await
}

pub const DEFAULT_CONFIRMATION_ROUNDS: usize = 2;

/// Drives one guarded invocation through its confirmation, if it needs one.
///
/// `attempt` is the guarded door, never the transport, and is called again after a grant, so the gate
/// checks everything again. `rounds` bounds how often a person is asked in one call: the second round
/// is for arguments that changed, and a run that keeps producing prompts beyond that is nagging.
pub async fn with_confirmation<T, F>(
    mut attempt: impl FnMut() -> F,
    pending: impl Fn(&T) -> Option<ConfirmationPrompt>,
    rounds: usize,
) -> anyhow::Result<T>
where
    F: Future<Output = anyhow::Result<T>>,
{
    let mut outcome = attempt().await?;
    for _ in 0..rounds {
        let Some(prompt) = pending(&outcome) else {
            break;
        };
        if !seek_confirmation(&prompt).await?.approved() {
            break;
        }
        outcome = attempt().await?;
    }
    Ok(outcome)
}
