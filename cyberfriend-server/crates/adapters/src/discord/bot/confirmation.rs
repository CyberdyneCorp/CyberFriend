//! Asking the person who asked before a tool changes something, with [Approve] and [Decline].
//!
//! The prompt is always private: ephemeral for a slash command, otherwise a direct message. One shown
//! in the channel would ask everybody there to decide, and the fastest would. Where it cannot be
//! delivered privately the call does not happen.
//!
//! One press answers one prompt, and one prompt is about one call with exactly the arguments shown.
//! Whatever is not an approval by the requester, while the run still waits for it, approves nothing.
use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use cyberfriend_core::app::{
    authorization::ConfirmationPrompt,
    confirmation::{ConfirmationReply, ConfirmationSurface, Undeliverable},
};
use tokio::sync::oneshot;

use super::super::{
    interactions::Interaction,
    outbound::{Body, Button, ButtonStyle},
    outbox::{Outbox, Posted},
    rest::Rest,
    ui::View,
    views::{Prompt, RequesterOnly, redraw},
};

/// Leaves room for the rest of the prompt in one message. A call with longer arguments does not
/// happen: cut short, somebody would approve text they were never shown.
const MAX_ARGUMENT_CHARS: usize = 1200;

fn can_be_shown(prompt: &ConfirmationPrompt) -> anyhow::Result<()> {
    let length = prompt.arguments_rendered.chars().count();
    if length > MAX_ARGUMENT_CHARS {
        let reason = format!("the arguments are too long to show ({length} characters)");
        return Err(Undeliverable(reason).into());
    }
    Ok(())
}

pub const NOT_YOUR_CONFIRMATION: &str =
    "That's not yours to approve — only the person who asked can confirm it.";
pub const APPROVED_NOTE: &str = "Approved. Running it now.";
pub const DECLINED_NOTE: &str = "Declined. Nothing was changed.";
pub const EXPIRED_NOTE: &str =
    "This request timed out and nothing was changed. Ask again if you still want it.";

/// What the requester reads: the tool, the system and the exact arguments, which decide what is
/// written where.
///
/// A model wrote the arguments after reading other people's messages. They are shown as fenced data,
/// and a fence in them is broken up, or the rest would read as our own words to whoever decides.
pub fn prompt_text(prompt: &ConfirmationPrompt) -> String {
    let arguments = prompt.arguments_rendered.replace("```", "` ` `");
    format!(
        "**{}** on `{}` changes something outside this server. It would be called with:\n\
         ```json\n{arguments}\n```\n\
         Approve only if you asked for this. The approval covers these exact arguments and this \
         call alone.",
        prompt.qualified_name, prompt.server
    )
}

const APPROVE: usize = 0;

type Reply = oneshot::Sender<ConfirmationReply>;

struct ApprovalView {
    base: RequesterOnly,
    /// Who waits for the answer. Gone once it was given or the time ran out.
    waiting: Mutex<Option<Reply>>,
}

impl ApprovalView {
    fn new(requester_id: i64, window: Duration, reply: Reply) -> Arc<Self> {
        // Approving is styled as the destructive action, because it is the one: a green button turns
        // a confirmation into a reflex.
        let buttons = vec![
            Button::new("Approve", ButtonStyle::Danger),
            Button::new("Decline", ButtonStyle::Secondary),
        ];
        let refusal = NOT_YOUR_CONFIRMATION.to_owned();
        Arc::new(Self {
            base: RequesterOnly::new(requester_id, refusal, window, buttons),
            waiting: Mutex::new(Some(reply)),
        })
    }

    fn take_waiting(&self) -> Option<Reply> {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.take()
    }
}

#[async_trait]
impl Prompt for ApprovalView {
    fn base(&self) -> &RequesterOnly {
        &self.base
    }

    async fn pressed(self: Arc<Self>, index: usize, press: &Interaction) -> anyhow::Result<()> {
        if !self.base.settle() {
            return Ok(());
        }
        let reply = ConfirmationReply {
            responder: press.person(),
            granted: index == APPROVE,
        };
        let granted = reply.granted;
        let sent = self.take_waiting().map(|waiting| waiting.send(reply));
        // Handed over before anything is said, so nobody reads "Approved" about a call that the run
        // has stopped waiting to make.
        let note = match sent {
            Some(Ok(())) if granted => APPROVED_NOTE,
            Some(Ok(())) => DECLINED_NOTE,
            _ => EXPIRED_NOTE,
        };
        redraw(
            press,
            note.to_owned(),
            self,
            "confirmation.button.edit_failed",
        )
        .await?;
        Ok(())
    }

    /// Without an answer the buttons go: a live one would promise what can no longer happen.
    async fn expired(&self) {
        let requester_id = self.base.requester_id();
        tracing::info!(requester_id, "confirmation.button.window_closed");
        drop(self.take_waiting());
        if self.base.retire(EXPIRED_NOTE.to_owned()).await.is_err() {
            tracing::info!("confirmation.button.expiry_not_shown");
        }
    }
}

/// Shows the prompt with `send` and waits. `None` when nobody answered in time.
///
/// The view answers to the requester the prompt names, not to whoever the message reached.
async fn ask_with<F>(
    prompt: &ConfirmationPrompt,
    window: Duration,
    send: impl FnOnce(Body, Arc<dyn View>) -> F,
) -> Rest<Option<ConfirmationReply>>
where
    F: Future<Output = Rest<Posted>>,
{
    let (reply, answer) = oneshot::channel();
    let view = ApprovalView::new(prompt.requester.platform_user_id, window, reply);
    let posted = send(Body::text(prompt_text(prompt)), view.clone()).await?;
    view.base.sent_as(posted);
    // The view lets go of its end when the time runs out.
    drop(view);
    Ok(answer.await.ok())
}

/// The prompt for `/ask`: a follow-up only the requester sees. The answer still goes to the channel.
pub struct EphemeralConfirmation {
    interaction: Interaction,
    /// Whether the public "thinking…" has made way already.
    private: AtomicBool,
}

impl EphemeralConfirmation {
    pub fn new(interaction: Interaction) -> Self {
        Self {
            interaction,
            private: AtomicBool::new(false),
        }
    }

    async fn show(&self, body: Body, view: Arc<dyn View>) -> Rest<Posted> {
        if self.private.load(Ordering::SeqCst) {
            return self.interaction.follow_up(body, true, Some(view)).await;
        }
        let posted = self
            .interaction
            .follow_up_privately(body, Some(view))
            .await?;
        self.private.store(true, Ordering::SeqCst);
        Ok(posted)
    }
}

#[async_trait]
impl ConfirmationSurface for EphemeralConfirmation {
    async fn ask(
        &self,
        prompt: &ConfirmationPrompt,
        window: Duration,
    ) -> anyhow::Result<Option<ConfirmationReply>> {
        can_be_shown(prompt)?;
        let answer = ask_with(prompt, window, |body, view| self.show(body, view)).await;
        let undelivered = |error| Undeliverable(format!("ephemeral prompt not delivered: {error}"));
        Ok(answer.map_err(undelivered)?)
    }
}

/// The prompt for a mention or a direct message: sent to the person, never to the channel.
pub struct DirectMessageConfirmation {
    outbox: Arc<Outbox>,
    user_id: i64,
}

impl DirectMessageConfirmation {
    pub fn new(outbox: Arc<Outbox>, user_id: i64) -> Self {
        Self { outbox, user_id }
    }
}

#[async_trait]
impl ConfirmationSurface for DirectMessageConfirmation {
    async fn ask(
        &self,
        prompt: &ConfirmationPrompt,
        window: Duration,
    ) -> anyhow::Result<Option<ConfirmationReply>> {
        can_be_shown(prompt)?;
        let send = |body, view| self.outbox.send_direct(self.user_id, body, Some(view));
        let answer = ask_with(prompt, window, send).await;
        let undelivered = |error: super::super::rest::RestError| {
            if error.is_forbidden() {
                tracing::info!(user_id = self.user_id, "confirmation.dm_blocked");
                return Undeliverable("the requester's direct messages are closed".to_owned());
            }
            Undeliverable(format!("direct message not delivered: {error}"))
        };
        Ok(answer.map_err(undelivered)?)
    }
}
