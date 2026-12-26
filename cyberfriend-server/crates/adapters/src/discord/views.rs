//! Buttons only the person they were shown to can press.
//!
//! A press arrives as an interaction carrying the account that made it, so whose decision it was is
//! something Discord says, not something anybody typed. A prompt in a direct message can still be
//! forwarded, and one in a channel is in front of everyone there, so every press is checked against
//! the one account the prompt belongs to. Anybody else is told so privately and changes nothing.
use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use async_trait::async_trait;
use futures_util::future::BoxFuture;

use super::{
    interactions::{AnswerError, Interaction},
    outbound::{Body, Button},
    outbox::Posted,
    rest::Rest,
    ui::{View, ViewState},
};

/// Something a view asks of the rest of the bot.
pub type Call<A, T> = Arc<dyn Fn(A) -> BoxFuture<'static, anyhow::Result<T>> + Send + Sync>;

/// Wraps an async closure as a [`Call`].
pub fn call<A, T, F>(function: impl Fn(A) -> F + Send + Sync + 'static) -> Call<A, T>
where
    F: Future<Output = anyhow::Result<T>> + Send + 'static,
{
    Arc::new(move |argument| Box::pin(function(argument)))
}

/// The part every prompt shares: whose it is, its buttons, and the message it was posted as.
pub struct RequesterOnly {
    requester_id: i64,
    refusal: String,
    state: ViewState,
    buttons: Mutex<Vec<Button>>,
    posted: Mutex<Option<Posted>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RequesterOnly {
    pub fn new(
        requester_id: i64,
        refusal: String,
        timeout: Duration,
        buttons: Vec<Button>,
    ) -> Self {
        Self {
            requester_id,
            refusal,
            state: ViewState::new(Some(timeout)),
            buttons: Mutex::new(buttons),
            posted: Mutex::default(),
        }
    }

    pub fn requester_id(&self) -> i64 {
        self.requester_id
    }

    /// Presses reach the prompt no more.
    pub fn stop(&self) {
        self.state.stop();
    }

    pub fn buttons(&self) -> Vec<Button> {
        lock(&self.buttons).clone()
    }

    /// Which button, in the order they were given.
    pub fn index_of(&self, custom_id: &str) -> Option<usize> {
        lock(&self.buttons)
            .iter()
            .position(|button| button.custom_id == custom_id)
    }

    /// Refuses a press from anyone but the requester, and tells them privately. It then never
    /// reaches what the button does.
    pub async fn admits(&self, press: &Interaction) -> bool {
        if press.user_id() == self.requester_id {
            return true;
        }
        tracing::warn!(
            requester_id = self.requester_id,
            clicked_by = press.user_id(),
            "confirmation.button.not_requester"
        );
        // Saying so is a courtesy; refusing is the requirement.
        if press.reply(Body::text(&self.refusal), true).await.is_err() {
            tracing::info!("confirmation.button.refusal_not_shown");
        }
        false
    }

    pub fn disable(&self, index: usize) {
        if let Some(button) = lock(&self.buttons).get_mut(index) {
            button.disabled = true;
        }
    }

    pub fn disable_all(&self) {
        for button in lock(&self.buttons).iter_mut() {
            button.disabled = true;
        }
    }

    pub fn all_disabled(&self) -> bool {
        lock(&self.buttons).iter().all(|button| button.disabled)
    }

    /// Takes the buttons away; false if they had already been answered or had run out.
    pub fn settle(&self) -> bool {
        let first = self.state.stop();
        if first {
            self.disable_all();
        }
        first
    }

    /// Remembers what the prompt was posted as, so that it can be retired.
    pub fn sent_as(&self, message: Posted) {
        *lock(&self.posted) = Some(message);
    }

    /// Replaces a prompt nobody answered with `note`: live buttons would promise something.
    pub async fn retire(&self, note: String) -> Rest<()> {
        self.disable_all();
        let posted = lock(&self.posted).clone();
        match posted {
            Some(message) => {
                message
                    .edit(&Body::text(note).with_buttons(self.buttons()))
                    .await
            }
            None => Ok(()),
        }
    }
}

/// Replaces the message a button is on. One Discord refuses is logged as `event` and is no failure:
/// what the press decided has been done.
pub(super) async fn redraw(
    press: &Interaction,
    note: String,
    view: Arc<dyn View>,
    event: &'static str,
) -> Result<(), AnswerError> {
    match press.update_message(Body::text(note), Some(view)).await {
        Err(error) if error.is_refusal() => {
            tracing::info!("{event}");
            Ok(())
        }
        answered => answered,
    }
}

/// A view for one person. It is a [`View`] that turns everybody else away.
#[async_trait]
pub trait Prompt: Send + Sync {
    fn base(&self) -> &RequesterOnly;

    /// Its requester pressed the button at `index`.
    async fn pressed(self: Arc<Self>, index: usize, press: &Interaction) -> anyhow::Result<()>;

    /// The time ran out without an answer.
    async fn expired(&self) {}
}

#[async_trait]
impl<P: Prompt + 'static> View for P {
    fn state(&self) -> &ViewState {
        &self.base().state
    }

    fn buttons(&self) -> Vec<Button> {
        self.base().buttons()
    }

    async fn admits(&self, press: &Interaction) -> bool {
        self.base().admits(press).await
    }

    async fn pressed(self: Arc<Self>, custom_id: &str, press: &Interaction) -> anyhow::Result<()> {
        match self.base().index_of(custom_id) {
            Some(index) => Prompt::pressed(self, index, press).await,
            None => Ok(()),
        }
    }

    async fn expired(&self) {
        Prompt::expired(self).await;
    }
}
