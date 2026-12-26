//! `/suggest`, `/suggestions`, and the proposal to record what reads like a suggestion.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        ask::{AskOutcome, AskRequest},
        feature_requests::{FeatureRequestService, SubmitResult},
        language::Language,
        personal_keys::mentions_key,
    },
    domain::identity::PersonRef,
    ports::feature_requests::{DEFAULT_DAILY_LIMIT, SourceKind, SuggestionSource},
};

use super::{
    super::{
        interactions::Interaction,
        model::{ChatMessage, PLATFORM},
        outbound::Body,
        suggestions::{
            NotifyChoiceView, ProposalActions, SetNotify, SuggestionProposalView,
            submitted_message, suggestion_listing, unavailable,
        },
        views::{Call, call},
    },
    Bot, person, tell,
};

/// Where a suggestion was made: ids only, and none for a direct message.
fn source(kind: SourceKind, guild_id: Option<i64>, channel_id: Option<i64>) -> SuggestionSource {
    SuggestionSource {
        kind,
        platform: PLATFORM.to_owned(),
        guild_id,
        channel_id: guild_id.and(channel_id),
    }
}

fn message_source(message: &ChatMessage) -> SuggestionSource {
    let kind = if message.guild_id.is_some() {
        SourceKind::Channel
    } else {
        SourceKind::Dm
    };
    source(kind, message.guild_id, Some(message.place.id))
}

fn set_notify(suggestions: &Arc<FeatureRequestService>, person: PersonRef) -> SetNotify {
    let suggestions = suggestions.clone();
    call(move |(request_id, notify)| {
        let (suggestions, person) = (suggestions.clone(), person.clone());
        async move { suggestions.set_notify(&person, request_id, notify).await }
    })
}

impl Bot {
    /// Asked for in so many words, so there is nothing to confirm.
    pub(super) async fn suggest(
        &self,
        interaction: &Interaction,
        text: &str,
    ) -> anyhow::Result<()> {
        if mentions_key(text) {
            // A suggestion is stored and shown to the team.
            return self.take_key(interaction, text).await;
        }
        interaction.defer(true, true).await?;
        let language = self.caller_language(interaction, text).await;
        let Some(suggestions) = &self.features.suggestions else {
            return tell(interaction, unavailable(language)).await;
        };
        let person = interaction.person();
        let from = source(
            SourceKind::Command,
            interaction.guild_id,
            interaction.channel_id,
        );
        let name = interaction.user.display_name();
        let result = suggestions
            .submit(&person, text, from, name, language)
            .await?;
        let reply = submitted_message(&result, language, DEFAULT_DAILY_LIMIT);
        let SubmitResult::Recorded {
            request_id: Some(request_id),
        } = result
        else {
            return tell(interaction, reply).await;
        };
        let notify = set_notify(suggestions, person);
        let view = NotifyChoiceView::new(interaction.user_id(), request_id, language, notify);
        let sent = interaction
            .follow_up(Body::text(reply), true, Some(view.clone()))
            .await?;
        view.sent_as(sent);
        Ok(())
    }

    pub(super) async fn list_suggestions(&self, interaction: &Interaction) -> anyhow::Result<()> {
        interaction.defer(true, true).await?;
        let language = self.caller_language(interaction, "").await;
        let Some(suggestions) = &self.features.suggestions else {
            return tell(interaction, unavailable(language)).await;
        };
        let own = suggestions.list_own(&interaction.person()).await?;
        tell(interaction, suggestion_listing(&own, language)).await
    }

    /// Shows the proposal with [Record suggestion] and [No, answer it]. Declining it, or not answering
    /// it, answers the message as if nothing had been proposed.
    pub(super) async fn propose_suggestion(
        self: &Arc<Self>,
        message: &ChatMessage,
        request: AskRequest,
        outcome: AskOutcome,
    ) -> anyhow::Result<()> {
        let (Some(proposal), Some(scoped), Some(suggestions)) = (
            outcome.suggestion,
            outcome.scoped,
            &self.features.suggestions,
        ) else {
            anyhow::bail!("a suggestion was proposed that cannot be recorded");
        };
        let user_id = message.author.user.id;
        let language = proposal.language;
        let actions = ProposalActions {
            record: self.recording(suggestions, message, proposal.text, language),
            answer: self.answering_instead(message, request),
            set_notify: set_notify(suggestions, person(user_id)),
            daily_limit: DEFAULT_DAILY_LIMIT,
        };
        let view = SuggestionProposalView::new(user_id, language, actions);
        let body = Body::text(scoped.answer.text);
        let sent = self
            .outbox()
            .reply(message, body, Some(view.clone()))
            .await?;
        view.sent_as(sent);
        Ok(())
    }

    /// Stores what `/suggest` would, from where the message was written.
    fn recording(
        &self,
        suggestions: &Arc<FeatureRequestService>,
        message: &ChatMessage,
        text: String,
        language: Language,
    ) -> Call<(), SubmitResult> {
        let (suggestions, message) = (suggestions.clone(), message.clone());
        call(move |()| {
            let (suggestions, message, text) = (suggestions.clone(), message.clone(), text.clone());
            async move {
                let (author, from) = (&message.author, message_source(&message));
                suggestions
                    .submit(
                        &person(author.user.id),
                        &text,
                        from,
                        author.display_name(),
                        language,
                    )
                    .await
            }
        })
    }

    fn answering_instead(
        self: &Arc<Self>,
        message: &ChatMessage,
        request: AskRequest,
    ) -> Call<(), ()> {
        let (bot, message) = (self.clone(), message.clone());
        call(move |()| {
            let (bot, message, request) = (bot.clone(), message.clone(), request.clone());
            async move {
                let confirm = bot.confirm_privately(&message);
                let outcome = bot
                    .asks
                    .answer_without_suggestion(&request, Some(confirm))
                    .await?;
                bot.show_outcome(&message, outcome, "").await
            }
        })
    }
}
