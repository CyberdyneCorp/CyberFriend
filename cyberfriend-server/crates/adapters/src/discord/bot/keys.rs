//! CyberWealth keys, wherever one is typed.
//!
//! A key is taken in a direct message and refused everywhere else, before anything stores, answers or
//! passes on the text that holds it.
use cyberfriend_core::app::{language::Language, personal_keys::mentions_key};

use super::{
    super::{
        interactions::Interaction,
        model::ChatMessage,
        outbound::Body,
        personal_keys::{channel_warning, connect_reply, forgotten},
    },
    Bot, person, tell,
};

/// Whether an edit put a key into a channel message whose author has not been warned about it.
///
/// Without the earlier text, for a message older than what we remember, the author is warned: twice
/// is better than never. An edited direct message is left alone, as edits are never answered.
pub(super) fn became_a_key(after: &ChatMessage, before: Option<&str>) -> bool {
    !after.author.user.bot
        && after.guild_id.is_some()
        && mentions_key(&after.content)
        && !before.is_some_and(mentions_key)
}

impl Bot {
    /// Takes a key typed into a command, or refuses it. The reply, and with it the line that holds
    /// the key, is seen by the person alone.
    pub(super) async fn take_key(
        &self,
        interaction: &Interaction,
        text: &str,
    ) -> anyhow::Result<()> {
        interaction.defer(true, true).await?;
        let language = self.caller_language(interaction, text).await;
        let reply = self
            .connect(
                interaction.user_id(),
                text,
                interaction.is_direct(),
                language,
            )
            .await?;
        tell(interaction, reply).await
    }

    async fn connect(
        &self,
        user_id: i64,
        text: &str,
        direct: bool,
        language: Language,
    ) -> anyhow::Result<String> {
        let outcome = match &self.features.keys {
            Some(keys) => Some(keys.connect(&person(user_id), text, direct).await?),
            None => None,
        };
        Ok(connect_reply(outcome.as_ref(), language))
    }

    pub(super) async fn take_key_message(&self, message: &ChatMessage) -> anyhow::Result<()> {
        if message.guild_id.is_some() {
            return self.warn_key_in_channel(message).await;
        }
        let author = message.author.user.id;
        let language = self
            .message_language(&person(author), &message.content)
            .await;
        let reply = self
            .connect(author, &message.content, true, language)
            .await?;
        self.outbox()
            .reply(message, Body::text(reply), None)
            .await?;
        Ok(())
    }

    /// Tells the author of a key posted in a channel to revoke it. In a direct message, because a
    /// warning in the channel would point everybody at the key.
    pub(super) async fn warn_key_in_channel(&self, message: &ChatMessage) -> anyhow::Result<()> {
        let user_id = message.author.user.id;
        let language = self
            .message_language(&person(user_id), &message.content)
            .await;
        let name = self.client.cache().channel_name(message.place.id);
        let name = name.map_or_else(|| "a channel".to_owned(), |name| format!("#{name}"));
        let warning = Body::text(channel_warning(&name, language));
        match self.outbox().send_direct(user_id, warning, None).await {
            Err(error) if error.is_refusal() => {
                tracing::info!(user_id, "personal_keys.warning_undelivered");
            }
            sent => drop(sent?),
        }
        Ok(())
    }

    /// Deletes the person's keys, and says so after `note` if there was one.
    pub(super) async fn forget_keys(&self, user_id: i64, note: String) -> anyhow::Result<String> {
        let Some(keys) = &self.features.keys else {
            return Ok(note);
        };
        let person = person(user_id);
        if keys.forget(&person, None).await? == 0 {
            return Ok(note);
        }
        let language = self.asks.reply_language(&person).await;
        Ok(format!("{note} {}", forgotten(language)))
    }
}
