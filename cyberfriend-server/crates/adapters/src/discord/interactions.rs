//! One use of a command, a button or a form, and the ways to answer it.
//!
//! Discord wants the first answer within three seconds, so whatever takes longer is deferred first
//! and follows up. The first follow-up to a deferred answer replaces "thinking…" and is as visible as
//! the deferral was, whatever it says itself.
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use cyberfriend_core::domain::identity::{ChannelRef, PersonRef};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    model::{Author, MemberData, PLATFORM, User, maybe_snowflake, snowflake},
    outbound::{Body, visibility},
    outbox::{AnswerTo, Outbox, Posted},
    rest::{Rest, RestError, SentMessage},
    ui::{FormView, View, dressed},
};

const MESSAGE: u8 = 4;
const THINKING: u8 = 5;
const NOTHING_YET: u8 = 6;
const UPDATE: u8 = 7;
const FORM: u8 = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractionKind {
    Command,
    Button,
    /// Somebody is typing an option of a command and wants suggestions.
    Autocomplete,
    Form,
}

#[derive(Clone)]
pub struct Interaction {
    pub id: i64,
    pub kind: InteractionKind,
    /// Who did it. Discord says so, nothing that was typed does.
    pub user: Author,
    /// `None` in a direct message.
    pub guild_id: Option<i64>,
    pub channel_id: Option<i64>,
    /// The language of the person's client, such as `pt-BR`.
    pub locale: String,
    /// The command with its options, the button, or what the form was filled in with.
    pub data: Value,
    /// The message the pressed button is on.
    pub message: Option<SentMessage>,
    to: AnswerTo,
    answered: Arc<AtomicBool>,
    outbox: Arc<Outbox>,
}

impl std::fmt::Debug for Interaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Interaction")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("user", &self.user.user.id)
            .field("channel_id", &self.channel_id)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
pub(super) struct InteractionData {
    #[serde(deserialize_with = "snowflake")]
    id: i64,
    #[serde(deserialize_with = "snowflake")]
    application_id: i64,
    #[serde(rename = "type")]
    kind: u8,
    token: String,
    #[serde(default, deserialize_with = "maybe_snowflake")]
    guild_id: Option<i64>,
    #[serde(default, deserialize_with = "maybe_snowflake")]
    channel_id: Option<i64>,
    #[serde(default)]
    user: Option<User>,
    #[serde(default)]
    member: Option<MemberData>,
    #[serde(default)]
    locale: String,
    #[serde(default)]
    data: Value,
    #[serde(default)]
    message: Option<MessageId>,
}

#[derive(Deserialize)]
struct MessageId {
    #[serde(deserialize_with = "snowflake")]
    id: i64,
    #[serde(deserialize_with = "snowflake")]
    channel_id: i64,
}

impl InteractionData {
    /// `None` for a kind we have nothing for, such as Discord's ping.
    pub fn interaction(self, outbox: Arc<Outbox>) -> Option<Interaction> {
        let kind = match self.kind {
            2 => InteractionKind::Command,
            3 => InteractionKind::Button,
            4 => InteractionKind::Autocomplete,
            5 => InteractionKind::Form,
            _ => return None,
        };
        let user = match self.member {
            Some(member) => {
                let member = member.member()?;
                Author {
                    user: member.user,
                    nick: member.nick,
                }
            }
            None => Author {
                user: self.user?,
                nick: None,
            },
        };
        Some(Interaction {
            id: self.id,
            kind,
            user,
            guild_id: self.guild_id,
            channel_id: self.channel_id,
            locale: self.locale,
            data: self.data,
            message: self
                .message
                .map(|MessageId { id, channel_id }| SentMessage { id, channel_id }),
            to: AnswerTo {
                application_id: self.application_id,
                token: self.token,
            },
            answered: Arc::default(),
            outbox,
        })
    }
}

/// A command of a guild that came without its channel. The text is what the person is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "I couldn't tell which channel this was asked in, so I didn't answer. Try again from the \
     channel, or send me a direct message."
)]
pub struct Unplaceable;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("this interaction has already been answered")]
pub struct AlreadyAnswered;

/// Why an answer did not go out.
#[derive(Debug, thiserror::Error)]
pub enum AnswerError {
    #[error(transparent)]
    Twice(#[from] AlreadyAnswered),
    #[error(transparent)]
    Rest(#[from] RestError),
}

impl AnswerError {
    pub fn is_refusal(&self) -> bool {
        matches!(self, Self::Rest(error) if error.is_refusal())
    }
}

impl Interaction {
    pub fn person(&self) -> PersonRef {
        PersonRef::new(PLATFORM, self.user.user.id)
    }

    pub fn user_id(&self) -> i64 {
        self.user.user.id
    }

    pub fn is_direct(&self) -> bool {
        self.guild_id.is_none()
    }

    /// The channel an answer is seen in, or `None` in a direct message.
    ///
    /// A direct message is the one place where a person's email may be shown. So an interaction that
    /// has a guild and no channel is an error, and never taken for one.
    pub fn destination(&self) -> Result<Option<ChannelRef>, Unplaceable> {
        match (self.guild_id, self.channel_id) {
            (None, _) => Ok(None),
            (Some(_), Some(channel_id)) => Ok(Some(ChannelRef::new(PLATFORM, channel_id))),
            (Some(_), None) => Err(Unplaceable),
        }
    }

    pub fn is_answered(&self) -> bool {
        self.answered.load(Ordering::SeqCst)
    }

    /// Says that an answer is coming. With `thinking`, or for a command, a message shows it.
    pub async fn defer(&self, ephemeral: bool, thinking: bool) -> Result<(), AnswerError> {
        let waits = thinking || self.kind == InteractionKind::Command;
        let (kind, data) = if waits {
            (THINKING, visibility(ephemeral))
        } else {
            (NOTHING_YET, None)
        };
        self.answer(kind, data).await?;
        Ok(())
    }

    /// Answers at once with a message.
    pub async fn reply(&self, body: Body, ephemeral: bool) -> Result<(), AnswerError> {
        self.answer(MESSAGE, Some(body.json_for(ephemeral))).await?;
        Ok(())
    }

    /// Rewrites the message the button is on. The buttons of `view` replace the ones it had.
    pub async fn update_message(
        &self,
        body: Body,
        view: Option<Arc<dyn View>>,
    ) -> Result<(), AnswerError> {
        let body = dressed(body, view.as_ref());
        let answered = self.answer(UPDATE, Some(body.json())).await?;
        let message = self.message.as_ref().map(|message| message.id).or(answered);
        if let (Some(view), Some(id)) = (view, message) {
            self.outbox.views.watch(id, view);
        }
        Ok(())
    }

    pub async fn show_form(&self, form: Arc<dyn FormView>) -> Result<(), AnswerError> {
        self.answer(FORM, Some(form.form().json())).await?;
        self.outbox.views.open_form(form);
        Ok(())
    }

    /// Suggestions for the option being typed: what is shown, and what it stands for.
    pub async fn suggest(&self, choices: &[(String, Value)]) -> Result<(), AnswerError> {
        const CHOICES: u8 = 8;
        let choices: Value = choices
            .iter()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect();
        self.answer(CHOICES, Some(json!({"choices": choices})))
            .await?;
        Ok(())
    }

    async fn answer(&self, kind: u8, data: Option<Value>) -> Result<Option<i64>, AnswerError> {
        if self.is_answered() {
            return Err(AlreadyAnswered.into());
        }
        let mut answer = json!({"type": kind});
        if let Some(data) = data {
            answer["data"] = data;
        }
        let made = self
            .outbox
            .rest
            .answer_interaction(self.id, &self.to.token, answer)
            .await?;
        self.answered.store(true, Ordering::SeqCst);
        Ok(made)
    }

    pub async fn follow_up(
        &self,
        body: Body,
        ephemeral: bool,
        view: Option<Arc<dyn View>>,
    ) -> Rest<Posted> {
        let payload = dressed(body, view.as_ref()).json_for(ephemeral);
        let rest = &self.outbox.rest;
        let message = rest
            .follow_up(self.to.application_id, &self.to.token, payload)
            .await?;
        if let Some(view) = view {
            self.outbox.views.watch(message.id, view);
        }
        Ok(Posted::new(rest.clone(), message, Some(self.to.clone())))
    }

    /// Shows something to the caller of a command alone, after it was deferred for everybody.
    ///
    /// The first follow-up replaces "thinking…" and is as visible as that was, whatever it says
    /// itself. So the public message goes first, and if it does not go nothing is shown.
    pub async fn follow_up_privately(
        &self,
        body: Body,
        view: Option<Arc<dyn View>>,
    ) -> Rest<Posted> {
        match self.delete_original().await {
            Err(error) if !error.is_not_found() => return Err(error),
            _ => {}
        }
        self.follow_up(body, true, view).await
    }

    /// Changes the first answer: the deferred one, or for a button the message it is on.
    pub async fn edit_original(&self, body: Body, view: Option<Arc<dyn View>>) -> Rest<()> {
        let body = dressed(body, view.as_ref());
        let rest = &self.outbox.rest;
        rest.edit_answer(self.to.application_id, &self.to.token, "@original", &body)
            .await?;
        if let (Some(view), Some(message)) = (view, &self.message) {
            self.outbox.views.watch(message.id, view);
        }
        Ok(())
    }

    pub async fn delete_original(&self) -> Rest<()> {
        let rest = &self.outbox.rest;
        rest.delete_answer(self.to.application_id, &self.to.token, "@original")
            .await
    }

    /// The message the pressed button is on, to change it later.
    pub fn message_posted(&self) -> Option<Posted> {
        let message = self.message.clone()?;
        Some(Posted::new(self.outbox.rest.clone(), message, None))
    }

    /// Sends in the person's direct messages, wherever this was done.
    pub async fn send_direct(&self, body: Body, view: Option<Arc<dyn View>>) -> Rest<Posted> {
        self.outbox.send_direct(self.user_id(), body, view).await
    }

    /// The id of the button or form, where there is one.
    pub(super) fn custom_id(&self) -> &str {
        self.data
            .get("custom_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    /// What was typed into the one field of a form.
    pub(super) fn typed(&self) -> &str {
        fn first_value(component: &Value) -> Option<&str> {
            if let Some(value) = component.get("value").and_then(Value::as_str) {
                return Some(value);
            }
            let children = component.get("components").and_then(Value::as_array);
            children?.iter().find_map(first_value)
        }
        first_value(&self.data).unwrap_or_default()
    }
}
