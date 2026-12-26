//! Questions: a mention in a channel, a direct message, or `/ask`.
//!
//! Where the answer goes decides who may read it, and so what it may hold. That is the channel or the
//! direct messages the question came from, whatever the question says. What had to be left out is
//! mentioned to the asker alone, by direct message: in the channel, "there is more here you cannot
//! see" would disclose that it exists.
//!
//! A thread is given as itself. It is no channel of the guild to whoever works out the audience, which
//! is then empty, so an answer in a thread rests on nothing that is archived.
use std::{sync::Arc, time::Duration};

use cyberfriend_core::{
    app::{
        alert_requests::AlertProposal,
        ask::{AskOptions, AskOutcome, AskRequest},
        confirmation::ConfirmationSurface,
        disclosure::{ScopedAnswer, withheld_notice},
        language::{Language, detect},
        personal_keys::mentions_key,
    },
    domain::identity::ChannelRef,
    pytext,
};
use tokio::{pin, time::timeout};

use super::{
    super::{
        alerts::{self, Confirm, follow_up_with_confirmation, reply_with_confirmation},
        formatting::split_message,
        interactions::Interaction,
        model::{ChatMessage, PLATFORM},
        outbound::Body,
        outbox::Posted,
        rendering::{answer_messages, carries_audio, render_answer, with_heard},
        views::call,
        wording::say,
    },
    Bot,
    channel_names::link_channel_names,
    confirmation::{DirectMessageConfirmation, EphemeralConfirmation},
    person,
};

/// How long an answer may take before the asker is told it is still coming. "Typing" alone reads as a
/// bot that broke when a portfolio over three chains takes a minute.
pub const PROGRESS_AFTER: Duration = Duration::from_secs(8);

pub fn progress_note(language: Language) -> String {
    say!(
        language,
        "⏳ Still working on this — some answers, on-chain lookups especially, take up to a minute.",
        "⏳ Ainda estou trabalhando nisso — algumas respostas, principalmente consultas on-chain, \
         levam até um minuto.",
    )
}

/// Without the reason, which could hold anything. Silence would leave the asker waiting.
pub fn failure_note(language: Language) -> String {
    say!(
        language,
        "Something went wrong and I couldn't answer that. Please try again in a moment.",
        "Algo deu errado e não consegui responder. Tente de novo daqui a pouco.",
    )
}

pub fn question_limit_reply(retry_after: Duration) -> String {
    let minutes = retry_after.as_secs() / 60 + 1;
    format!("You've hit your question limit. Try again in {minutes} minute(s).")
}

impl Bot {
    pub(super) async fn on_message(self: &Arc<Self>, message: &ChatMessage) -> anyhow::Result<()> {
        // Ourselves among them.
        if message.author.user.bot {
            return Ok(());
        }
        // Whoever it was addressed to: a key posted in a channel earns its author a warning.
        if mentions_key(&message.content) {
            return self.take_key_message(message).await;
        }
        let direct = message.guild_id.is_none();
        let self_id = self.client.user_id();
        if !direct && !self_id.is_some_and(|id| message.mentions(id)) {
            return Ok(());
        }
        let text = without_mention(&message.content, self_id);
        let text = pytext::strip(&text);
        if !text.is_empty() {
            return self.answer(message, text, "").await;
        }
        if direct && carries_audio(message) {
            return self.answer_voice(message).await;
        }
        self.describe_ourselves(message, direct).await
    }

    /// What we can do, for a mention without words. In the saved language, for there are no words to
    /// tell one by.
    async fn describe_ourselves(&self, message: &ChatMessage, direct: bool) -> anyhow::Result<()> {
        let author = person(message.author.user.id);
        let language = self.asks.reply_language(&author).await;
        let described = self.features.capabilities.describe(language, direct);
        self.reply_parts(message, split_message(&described)).await
    }

    /// Answers `text` as a question. `heard` quotes a voice message above the answer.
    pub(super) async fn answer(
        self: &Arc<Self>,
        message: &ChatMessage,
        text: &str,
        heard: &str,
    ) -> anyhow::Result<()> {
        let channel_id = message.place.id;
        let request = AskRequest {
            asker: person(message.author.user.id),
            text: self.link_channel_names(text),
            destination: message
                .guild_id
                .map(|_| ChannelRef::new(PLATFORM, channel_id)),
            location_id: channel_id,
        };
        let options = AskOptions {
            confirm: Some(self.confirm_privately(message)),
            // Not proposed where it could not be stored.
            suggest: self.features.suggestions.is_some(),
            ..AskOptions::default()
        };
        let asking = self.asks.ask(&request, options);
        let outcome = match self.with_progress(message, text, asking).await {
            Ok(outcome) => outcome,
            Err(error) => {
                let apology = failure_note(detect(text));
                self.reply_parts(message, vec![apology]).await?;
                return Err(error);
            }
        };
        if outcome.suggestion.is_some() {
            self.quote_heard(message, heard).await?;
            return self.propose_suggestion(message, request, outcome).await;
        }
        self.show_outcome(message, outcome, heard).await
    }

    /// The person who asked, by direct message: a prompt in the channel would ask everybody there.
    pub(super) fn confirm_privately(&self, message: &ChatMessage) -> Arc<dyn ConfirmationSurface> {
        let user_id = message.author.user.id;
        Arc::new(DirectMessageConfirmation::new(
            self.outbox().clone(),
            user_id,
        ))
    }

    /// Replies with whatever came of a question, other than a proposal to record a suggestion.
    pub(super) async fn show_outcome(
        &self,
        message: &ChatMessage,
        outcome: AskOutcome,
        heard: &str,
    ) -> anyhow::Result<()> {
        if let Some(wait) = outcome.retry_after {
            let reply = with_heard(heard, &question_limit_reply(wait));
            return self.reply_parts(message, vec![reply]).await;
        }
        if let Some(proposal) = outcome.alert {
            self.quote_heard(message, heard).await?;
            let confirm = self.confirm_alerts();
            reply_with_confirmation(self.outbox(), message, proposal, confirm).await?;
            return Ok(());
        }
        let scoped = scoped(outcome)?;
        let parts = split_message(&with_heard(heard, &render_answer(&scoped)));
        self.reply_parts(message, parts).await?;
        let (user_id, channel_id) = (message.author.user.id, message.place.id);
        self.notify_if_withheld(&scoped, user_id, Some(channel_id))
            .await
    }

    async fn quote_heard(&self, message: &ChatMessage, heard: &str) -> anyhow::Result<()> {
        if heard.is_empty() {
            return Ok(());
        }
        self.reply_parts(message, vec![heard.to_owned()]).await
    }

    /// Only the first part replies: more replies would repeat the preview of the question.
    async fn reply_parts(&self, message: &ChatMessage, parts: Vec<String>) -> anyhow::Result<()> {
        for (index, part) in parts.into_iter().enumerate() {
            let body = Body::text(part);
            if index == 0 {
                self.outbox().reply(message, body, None).await?;
            } else {
                self.outbox().send(message.place.id, body, None).await?;
            }
        }
        Ok(())
    }

    /// Waits for an answer, "typing", and says so in words when it is slow in coming.
    ///
    /// The note goes before the answer comes, so that what remains reads as question and answer.
    async fn with_progress(
        &self,
        message: &ChatMessage,
        text: &str,
        asking: impl Future<Output = anyhow::Result<AskOutcome>>,
    ) -> anyhow::Result<AskOutcome> {
        pin!(asking);
        let typing = self.client.typing(message.place.id);
        if let Ok(outcome) = timeout(PROGRESS_AFTER, &mut asking).await {
            return outcome;
        }
        // The answer goes on being worked out while the note is sent.
        let (note, outcome) = tokio::join!(self.say_still_working(message, text), asking);
        drop(typing);
        if let Some(note) = note
            && note.delete().await.is_err()
        {
            // Left standing, it does no harm: the answer follows.
            tracing::info!(message_id = message.id, "answer.progress_note_not_deleted");
        }
        outcome
    }

    /// A note that cannot be sent costs nobody the answer.
    async fn say_still_working(&self, message: &ChatMessage, text: &str) -> Option<Posted> {
        let note = Body::text(progress_note(detect(text)));
        let sent = self.outbox().reply(message, note, None).await;
        sent.inspect_err(|_| {
            tracing::info!(message_id = message.id, "answer.progress_note_not_sent");
        })
        .ok()
    }

    pub(super) fn link_channel_names(&self, text: &str) -> String {
        match self.client.guild(self.guild_id) {
            Some(guild) => link_channel_names(text, &guild),
            None => text.to_owned(),
        }
    }

    // --- /ask -----------------------------------------------------------------------------

    pub(super) async fn ask(
        &self,
        interaction: &Interaction,
        question: &str,
    ) -> anyhow::Result<()> {
        if mentions_key(question) {
            // Before the public "thinking…", and before any model.
            return self.take_key(interaction, question).await;
        }
        interaction.defer(false, true).await?;
        let destination = match interaction.destination() {
            Ok(destination) => destination,
            Err(unplaceable) => {
                let refusal = Body::text(unplaceable.to_string());
                interaction.follow_up_privately(refusal, None).await?;
                return Ok(());
            }
        };
        let user_id = interaction.user_id();
        let request = AskRequest {
            asker: interaction.person(),
            text: self.link_channel_names(question),
            destination,
            location_id: interaction.channel_id.unwrap_or(user_id),
        };
        let options = AskOptions {
            // For every question. Which tools a run reaches is decided inside the run, so leaving it
            // out where none seems likely would be a guess.
            confirm: Some(Arc::new(EphemeralConfirmation::new(interaction.clone()))),
            ..AskOptions::default()
        };
        let outcome = match self.asks.ask(&request, options).await {
            Ok(outcome) => outcome,
            Err(error) => {
                let apology = Body::text(failure_note(detect(question)));
                interaction.follow_up_privately(apology, None).await?;
                return Err(error);
            }
        };
        if let Some(wait) = outcome.retry_after {
            let reply = Body::text(question_limit_reply(wait));
            interaction.follow_up_privately(reply, None).await?;
            return Ok(());
        }
        if let Some(proposal) = outcome.alert {
            follow_up_with_confirmation(interaction, proposal, self.confirm_alerts()).await?;
            return Ok(());
        }
        let scoped = scoped(outcome)?;
        for part in answer_messages(&scoped) {
            interaction.follow_up(Body::text(part), false, None).await?;
        }
        self.notify_if_withheld(&scoped, user_id, interaction.channel_id)
            .await
    }

    // --- both -----------------------------------------------------------------------------

    /// Creates what the prompt listed.
    fn confirm_alerts(&self) -> Confirm {
        let requests = self.features.alerts.clone();
        call(move |proposal: AlertProposal| {
            let requests = requests.clone();
            async move {
                match requests {
                    Some(requests) => requests.confirm(&proposal).await,
                    None => Ok(alerts::unavailable(proposal.language)),
                }
            }
        })
    }

    async fn notify_if_withheld(
        &self,
        scoped: &ScopedAnswer,
        user_id: i64,
        channel_id: Option<i64>,
    ) -> anyhow::Result<()> {
        if !scoped.should_notify_asker() {
            return Ok(());
        }
        let name = channel_id.and_then(|id| self.client.cache().channel_name(id));
        let name = name.unwrap_or_else(|| "this channel".to_owned());
        let notice = Body::text(withheld_notice(&format!("#{name}")));
        match self.outbox().send_direct(user_id, notice, None).await {
            // Nothing is said instead: the only other place is the channel.
            Err(error) if error.is_forbidden() => tracing::info!(user_id, "notice.dm_blocked"),
            sent => drop(sent?),
        }
        Ok(())
    }
}

fn scoped(outcome: AskOutcome) -> anyhow::Result<ScopedAnswer> {
    let scoped = outcome.scoped;
    scoped.ok_or_else(|| anyhow::anyhow!("a question that was not refused has no answer"))
}

fn without_mention(content: &str, self_id: Option<i64>) -> String {
    match self_id {
        Some(id) => content
            .replace(&format!("<@{id}>"), "")
            .replace(&format!("<@!{id}>"), ""),
        None => content.to_owned(),
    }
}
