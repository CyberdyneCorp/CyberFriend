//! Sending messages of our own, with the views under them.
use std::sync::Arc;

use serde_json::{Value, json};

use super::{
    cache::Cache,
    model::{ChatMessage, User},
    outbound::Body,
    rest::{Rest, RestClient, SentMessage},
    ui::{View, Views, dressed},
};

/// A message of ours, whichever way it was sent, and so whichever way it can be changed.
#[derive(Clone, Debug)]
pub struct Posted {
    rest: Arc<RestClient>,
    pub message: SentMessage,
    /// The interaction it answers, where it is an answer.
    answer: Option<AnswerTo>,
}

/// The application and the token that change an answer to an interaction.
#[derive(Clone)]
pub(super) struct AnswerTo {
    pub application_id: i64,
    pub token: String,
}

impl std::fmt::Debug for AnswerTo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The token lets anybody answer in our name for fifteen minutes.
        f.debug_struct("AnswerTo").finish_non_exhaustive()
    }
}

impl Posted {
    pub(super) fn new(
        rest: Arc<RestClient>,
        message: SentMessage,
        answer: Option<AnswerTo>,
    ) -> Self {
        Self {
            rest,
            message,
            answer,
        }
    }

    pub async fn edit(&self, body: &Body) -> Rest<()> {
        match &self.answer {
            None => self.rest.edit_message(&self.message, body).await,
            Some(to) => {
                let id = self.message.id.to_string();
                self.rest
                    .edit_answer(to.application_id, &to.token, &id, body)
                    .await
            }
        }
    }

    pub async fn delete(&self) -> Rest<()> {
        match &self.answer {
            None => {
                let SentMessage { id, channel_id } = self.message;
                self.rest.delete_message(channel_id, id).await
            }
            Some(to) => {
                let id = self.message.id.to_string();
                self.rest
                    .delete_answer(to.application_id, &to.token, &id)
                    .await
            }
        }
    }
}

pub struct Outbox {
    pub(super) rest: Arc<RestClient>,
    pub(super) cache: Cache,
    pub(super) views: Arc<Views>,
}

impl Outbox {
    pub fn new(rest: RestClient) -> Self {
        Self {
            rest: Arc::new(rest),
            cache: Cache::default(),
            views: Arc::default(),
        }
    }

    /// Asks Discord who somebody is, members or not. Refused with a 404 for a deleted account.
    pub async fn fetch_user(&self, id: i64) -> Rest<User> {
        self.rest.user(id).await
    }

    pub async fn send(
        &self,
        channel_id: i64,
        body: Body,
        view: Option<Arc<dyn View>>,
    ) -> Rest<Posted> {
        self.post(channel_id, body, None, view).await
    }

    /// Answers a message with a reference to it. Its author is not notified any more than by a plain
    /// message.
    pub async fn reply(
        &self,
        to: &ChatMessage,
        body: Body,
        view: Option<Arc<dyn View>>,
    ) -> Rest<Posted> {
        let mut reference = json!({
            "message_id": to.id.to_string(),
            "channel_id": to.place.id.to_string(),
        });
        if let Some(guild_id) = to.guild_id {
            reference["guild_id"] = json!(guild_id.to_string());
        }
        self.post(to.place.id, body, Some(&reference), view).await
    }

    /// Sends in the direct messages with someone. Refused with a 403 when they closed them.
    pub async fn send_direct(
        &self,
        user_id: i64,
        body: Body,
        view: Option<Arc<dyn View>>,
    ) -> Rest<Posted> {
        let channel_id = match self.cache.direct_channel(user_id) {
            Some(channel_id) => channel_id,
            None => {
                let channel_id = self.rest.open_direct_channel(user_id).await?;
                self.cache.remember_direct_channel(user_id, channel_id);
                channel_id
            }
        };
        self.post(channel_id, body, None, view).await
    }

    async fn post(
        &self,
        channel_id: i64,
        body: Body,
        reply_to: Option<&Value>,
        view: Option<Arc<dyn View>>,
    ) -> Rest<Posted> {
        let body = dressed(body, view.as_ref());
        let message = self.rest.send_message(channel_id, &body, reply_to).await?;
        if let Some(view) = view {
            self.views.watch(message.id, view);
        }
        Ok(Posted::new(self.rest.clone(), message, None))
    }
}
