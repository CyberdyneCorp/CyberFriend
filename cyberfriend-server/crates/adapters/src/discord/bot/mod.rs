//! The bot: messages and slash commands in, answers and everything else a person is told out.
//!
//! Who asks is what Discord says, never something that was typed: every account here comes from the
//! event or the interaction. A press of a button carries the account that made it too, which is why
//! whatever needs somebody's word is asked with buttons. A typed "yes" could not be told from a
//! quotation of one.
//!
//! What concerns one person is said to that person: in an ephemeral reply to a command, otherwise in a
//! direct message. Where a private reply cannot be delivered it is not made at all.
//!
//! Each event is dealt with in a task of its own, so one that fails is logged and ends nothing else.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        accounts::{AccountService, LinkAnnouncements},
        alert_requests::AlertRequests,
        ask::AskService,
        channel_listing::ChannelListingService,
        clock::Clock,
        feature_requests::FeatureRequestService,
        indexing::{IndexAction, IndexingService},
        language::{Language, detect},
        notifications::NotificationPreferences,
        personal_keys::PersonalKeys,
        privacy::PrivacyService,
        schedules::ScheduleService,
        self_description::Capabilities,
        voice::VoiceQuestions,
    },
    domain::identity::PersonRef,
    ports::alerts::AlertLanguage,
};

use self::{commands::Invocation, keys::became_a_key};
use super::{
    accounts::{LinkNotices, PersonLanguage, UnlinkView, create_account, send_link},
    alerts::locale_language,
    client::Client,
    events::Event,
    formatting::split_message,
    interactions::{Interaction, InteractionKind},
    model::PLATFORM,
    outbound::Body,
    outbox::Outbox,
    rest::Rest,
    views::call,
};

pub mod answering;
pub mod channel_names;
pub mod commands;
pub mod confirmation;
pub mod indexing;
mod keys;
pub mod memory;
mod privacy;
mod schedules;
mod suggestions;
mod voice;

/// What this deployment runs.
///
/// The command of a feature that is missing says so, because a person looking for a way out of
/// something must find the command everywhere. `/account` is the exception: it is not registered
/// without its service.
#[derive(Clone, Default)]
pub struct Features {
    /// What a bare mention says we can do. The answers describe themselves from the same value.
    pub capabilities: Capabilities,
    pub indexing: Option<Arc<IndexingService>>,
    pub channels: Option<Arc<ChannelListingService>>,
    pub notifications: Option<Arc<NotificationPreferences>>,
    pub schedules: Option<Arc<ScheduleService>>,
    pub alerts: Option<Arc<AlertRequests>>,
    pub suggestions: Option<Arc<FeatureRequestService>>,
    pub privacy: Option<Arc<PrivacyService>>,
    pub keys: Option<Arc<PersonalKeys>>,
    pub accounts: Option<Arc<AccountService>>,
    /// Without it nothing of a voice message is downloaded.
    pub voice: Option<Arc<VoiceQuestions>>,
}

pub struct Bot {
    client: Arc<Client>,
    asks: Arc<AskService>,
    guild_id: i64,
    clock: Clock,
    features: Features,
}

impl Bot {
    /// Listens to `client` for as long as the bot is held.
    pub fn new(
        client: Arc<Client>,
        asks: Arc<AskService>,
        guild_id: i64,
        clock: Clock,
        features: Features,
    ) -> Arc<Self> {
        let bot = Arc::new(Self {
            client,
            asks,
            guild_id,
            clock,
            features,
        });
        if let Some(accounts) = &bot.features.accounts {
            // A notice sent before a restart still unlinks.
            let view = UnlinkView::new(accounts.clone(), bot.person_language(), Language::English);
            bot.client.views().register(view);
        }
        let listening = Arc::downgrade(&bot);
        bot.client.listen(Arc::new(move |event: &Event| {
            if let Some(bot) = listening.upgrade() {
                bot.on_event(event);
            }
        }));
        bot
    }

    pub fn client(&self) -> &Arc<Client> {
        &self.client
    }

    fn outbox(&self) -> &Arc<Outbox> {
        self.client.outbox()
    }

    /// Logs in, registers the commands, and stays connected until the client is closed.
    pub async fn run(self: &Arc<Self>) -> anyhow::Result<()> {
        self.client.login().await?;
        self.register_commands().await?;
        Ok(self.client.run().await?)
    }

    /// Registering the guild's commands also removes the copies there of what is now global, which
    /// would show twice in the server.
    async fn register_commands(&self) -> Rest<()> {
        let global = commands::global(self.features.accounts.is_some());
        self.client.sync_commands(None, &global).await?;
        let of_the_guild = commands::of_the_guild();
        self.client
            .sync_commands(Some(self.guild_id), &of_the_guild)
            .await
    }

    // --- events ---------------------------------------------------------------------

    fn on_event(self: &Arc<Self>, event: &Event) {
        match event {
            Event::Ready { user, guilds } => tracing::info!(user, guilds, "bot.ready"),
            Event::Message(message) => {
                let (bot, message) = (self.clone(), message.clone());
                tokio::spawn(async move {
                    if let Err(error) = bot.on_message(&message).await {
                        let message_id = message.id;
                        tracing::error!(message_id, ?error, "discord.message_failed");
                    }
                });
            }
            Event::AnyMessageEdited { after, before } if became_a_key(after, before.as_deref()) => {
                let (bot, message) = (self.clone(), after.clone());
                tokio::spawn(async move {
                    if let Err(error) = bot.warn_key_in_channel(&message).await {
                        let message_id = message.id;
                        tracing::error!(message_id, ?error, "discord.message_failed");
                    }
                });
            }
            Event::Command(interaction) => {
                let (bot, interaction) = (self.clone(), interaction.clone());
                tokio::spawn(async move { bot.on_command(&interaction).await });
            }
            _ => {}
        }
    }

    async fn on_command(self: &Arc<Self>, interaction: &Interaction) {
        let run = async {
            let invocation = Invocation::read(&interaction.data)?;
            if interaction.kind == InteractionKind::Autocomplete {
                self.complete(interaction, &invocation).await
            } else {
                // Boxed, for an answer is a large future and only one of the commands gives one.
                Box::pin(self.run_command(interaction, &invocation)).await
            }
        };
        if let Err(error) = run.await {
            let user_id = interaction.user_id();
            tracing::error!(user_id, ?error, "discord.command_failed");
        }
    }

    async fn run_command(
        self: &Arc<Self>,
        interaction: &Interaction,
        invocation: &Invocation<'_>,
    ) -> anyhow::Result<()> {
        match invocation.path.as_slice() {
            ["ask"] => self.ask(interaction, invocation.text("question")?).await,
            ["resolve"] => self.resolve(interaction, invocation).await,
            ["forget"] => self.forget(interaction, invocation.text("scope")?).await,
            ["notifications"] => {
                let setting = invocation.text("setting")?;
                self.set_notifications(interaction, setting).await
            }
            ["channels"] => self.list_channels(interaction).await,
            ["schedule", "create"] => self.create_schedule(interaction, invocation).await,
            ["schedule", "list"] => self.list_schedules(interaction).await,
            ["schedule", "delete"] => {
                let task = invocation.integer("task")?;
                self.delete_schedule(interaction, task).await
            }
            ["alert", "list"] => self.list_alerts(interaction).await,
            ["alert", "delete"] => {
                let alert = invocation.integer("alert")?;
                self.delete_alert(interaction, alert).await
            }
            ["suggest"] => self.suggest(interaction, invocation.text("text")?).await,
            ["suggestions"] => self.list_suggestions(interaction).await,
            ["privacy"] => self.show_privacy(interaction).await,
            ["connect"] => self.take_key(interaction, invocation.text("key")?).await,
            ["account", action @ ("create" | "link")] => self.account(interaction, action).await,
            ["index"] => {
                let channel = invocation.id("channel")?;
                self.index(interaction, channel, IndexAction::Index).await
            }
            ["unindex"] => {
                let channel = invocation.id("channel")?;
                self.index(interaction, channel, IndexAction::Unindex).await
            }
            path => anyhow::bail!("no command is called {path:?}"),
        }
    }

    // --- /account ---------------------------------------------------------------------

    async fn account(&self, interaction: &Interaction, action: &str) -> anyhow::Result<()> {
        let accounts = self.features.accounts.as_ref();
        let accounts = accounts.ok_or_else(|| anyhow::anyhow!("/account is not offered here"))?;
        interaction.defer(!interaction.is_direct(), true).await?;
        let language = self.caller_language(interaction, "").await;
        if action == "create" {
            create_account(interaction, accounts, language).await
        } else {
            send_link(interaction, accounts, language).await
        }
    }

    /// The sweep that tells people about accounts linked on the web, or `None` without `/account`.
    pub fn link_notices(&self, announcements: LinkAnnouncements) -> Option<LinkNotices> {
        let accounts = self.features.accounts.clone()?;
        let (outbox, language_of) = (self.outbox().clone(), self.person_language());
        Some(LinkNotices::new(
            announcements,
            accounts,
            outbox,
            language_of,
        ))
    }

    // --- languages ----------------------------------------------------------------------

    /// The saved language of somebody who has not just written something.
    fn person_language(&self) -> PersonLanguage {
        let asks = self.asks.clone();
        call(move |person: PersonRef| {
            let asks = asks.clone();
            async move {
                Ok(match asks.reply_language(&person).await {
                    Language::Portuguese => Language::Portuguese,
                    Language::English | Language::Unknown => Language::English,
                })
            }
        })
    }

    /// The language of what was typed into a command, else the saved one, else the client's.
    async fn caller_language(&self, interaction: &Interaction, text: &str) -> Language {
        let detected = detect(text);
        if detected.known() {
            return detected;
        }
        let saved = self.asks.reply_language(&interaction.person()).await;
        if saved.known() {
            return saved;
        }
        match locale_language(&interaction.locale) {
            AlertLanguage::Portuguese => Language::Portuguese,
            AlertLanguage::English => Language::English,
        }
    }

    /// The language of a message, else the saved one, else English.
    async fn message_language(&self, person: &PersonRef, text: &str) -> Language {
        let detected = detect(text);
        if detected.known() {
            return detected;
        }
        let saved = self.asks.reply_language(person).await;
        if saved.known() {
            saved
        } else {
            Language::English
        }
    }
}

fn person(user_id: i64) -> PersonRef {
    PersonRef::new(PLATFORM, user_id)
}

/// Says something to the caller of a command that was deferred for them alone, in as many messages as
/// it takes: a list Discord refuses would leave them no number to stop anything by.
async fn tell(interaction: &Interaction, text: impl Into<String>) -> anyhow::Result<()> {
    for part in split_message(&text.into()) {
        interaction.follow_up(Body::text(part), true, None).await?;
    }
    Ok(())
}
