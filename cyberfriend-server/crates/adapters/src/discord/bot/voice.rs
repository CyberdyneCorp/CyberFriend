//! A voice message in a direct message: heard, then answered as if it had been typed.
//!
//! Only there. Audio posted where others can hear it is not the asker's alone, so in a channel a voice
//! message that mentions the bot is a mention without words.
use std::sync::Arc;

use cyberfriend_core::app::{
    limits::LimitDecision,
    voice::{Heard, VoiceClip, VoiceRefusal, voice_reply},
};

use super::{
    super::{
        model::ChatMessage,
        outbound::Body,
        rendering::{heard_line, voice_clip},
    },
    Bot,
    answering::question_limit_reply,
    person,
};

impl Bot {
    pub(super) async fn answer_voice(
        self: &Arc<Self>,
        message: &ChatMessage,
    ) -> anyhow::Result<()> {
        let asker = person(message.author.user.id);
        // Before the download: minutes are not spent on a question that would be refused once heard.
        if self.features.voice.is_some()
            && let LimitDecision::RetryAfter(wait) = self.asks.allowance(&asker)
        {
            return self.say(message, question_limit_reply(wait)).await;
        }
        match self.hear(message).await? {
            Ok(transcript) => {
                let heard = heard_line(&transcript);
                self.answer(message, &transcript, &heard).await
            }
            Err(refusal) => {
                let language = self.asks.reply_language(&asker).await;
                let voice = self.features.voice.as_ref();
                let max_seconds = voice.map_or(0, |voice| voice.limits().max_seconds);
                self.say(message, voice_reply(refusal, language, max_seconds))
                    .await
            }
        }
    }

    async fn hear(&self, message: &ChatMessage) -> anyhow::Result<Heard> {
        let Some(voice) = &self.features.voice else {
            return Ok(Err(VoiceRefusal::Disabled));
        };
        let clips: Vec<VoiceClip> = message.attachments.iter().map(voice_clip).collect();
        let _typing = self.client.typing(message.place.id);
        voice.hear(&person(message.author.user.id), &clips).await
    }

    /// One reply to a message.
    async fn say(&self, message: &ChatMessage, text: String) -> anyhow::Result<()> {
        self.outbox().reply(message, Body::text(text), None).await?;
        Ok(())
    }
}
