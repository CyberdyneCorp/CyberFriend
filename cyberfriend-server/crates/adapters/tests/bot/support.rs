//! A bot with a server of three people, over answers a test decides.
use std::{collections::BTreeMap, pin::Pin, sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::Utc;
use cyberfriend_adapters::discord::{
    acl::{DiscordAclResolver, DiscordAudienceResolver, GuildSource},
    bot::{Bot, Features},
    client::Client,
};
use cyberfriend_core::{
    app::{
        ask::AskService, clock::system_clock, limits::RateLimiter, personal_keys::PersonalKeyStore,
    },
    domain::identity::PersonRef,
    ports::{
        answers::{Answer, AnswerService, Question},
        privacy::HeldKey,
    },
    testing::Shared,
};
use serde_json::{Value, json};

use crate::{
    discord::{connection_to, person, scope},
    wire::{self, BOT_ID, DiscordWire, Sent, guild, member, role, role_overwrite, text_channel},
};

pub const GUILD: i64 = crate::discord::GUILD;
/// Everybody reads it.
pub const GENERAL: i64 = 100;
/// Only Alice reads it.
pub const LEADERSHIP: i64 = 200;
pub const ALICE: i64 = 1;
pub const BOB: i64 = 2;
pub const CARA: i64 = 3;

const LEAD: i64 = 12;

// --- the server -----------------------------------------------------------------------

pub fn server() -> Value {
    server_with(&[])
}

/// The server, with more channels in it.
pub fn server_with(more: &[Value]) -> Value {
    let closed = role_overwrite(GUILD, 0, wire::READ);
    let for_leads = role_overwrite(LEAD, wire::READ, 0);
    let mut channels = vec![
        text_channel(GENERAL, "general", &[]),
        text_channel(LEADERSHIP, "leadership", &[closed, for_leads]),
    ];
    channels.extend_from_slice(more);
    guild(
        GUILD,
        wire::READ | wire::SEND_MESSAGES,
        &[role(LEAD, "lead", 0, 1)],
        &channels,
        &[
            member(BOT_ID, "cyberfriend", &[]),
            member(ALICE, "alice", &[LEAD]),
            member(BOB, "bob", &[]),
            member(CARA, "cara", &[]),
        ],
    )
}

// --- the answers -----------------------------------------------------------------------

type Answering = Pin<Box<dyn Future<Output = anyhow::Result<Answer>> + Send>>;

/// Stands in for retrieval and the model, and keeps every question.
pub struct Answers {
    pub seen: Shared<Vec<Question>>,
    reply: Box<dyn Fn(Question) -> Answering + Send + Sync>,
}

impl Answers {
    pub fn with<F>(reply: impl Fn(Question) -> F + Send + Sync + 'static) -> Arc<Self>
    where
        F: Future<Output = anyhow::Result<Answer>> + Send + 'static,
    {
        Arc::new(Self {
            seen: Shared::default(),
            reply: Box::new(move |question| Box::pin(reply(question))),
        })
    }

    pub fn saying(text: &str) -> Arc<Self> {
        let answer = Answer::new(text);
        Self::giving(answer)
    }

    pub fn giving(answer: Answer) -> Arc<Self> {
        Self::with(move |_| std::future::ready(Ok(answer.clone())))
    }

    /// The questions, as they were asked.
    pub fn asked(&self) -> Vec<String> {
        let seen = self.seen.lock();
        seen.iter().map(|question| question.text.clone()).collect()
    }
}

#[async_trait]
impl AnswerService for Answers {
    async fn answer(&self, question: &Question) -> anyhow::Result<Answer> {
        self.seen.lock().push(question.clone());
        (self.reply)(question.clone()).await
    }
}

// --- the bot ---------------------------------------------------------------------------

/// A running bot.
pub struct Desk {
    pub wire: DiscordWire,
    pub bot: Arc<Bot>,
}

/// Starts a bot over `answers` with nothing optional.
pub async fn desk(answers: &Arc<Answers>) -> Desk {
    Desk::start(answers, |asks| asks, |_| Features::default()).await
}

impl Desk {
    pub async fn start(
        answers: &Arc<Answers>,
        asks: impl FnOnce(AskService) -> AskService,
        features: impl FnOnce(&Arc<Client>) -> Features,
    ) -> Self {
        Self::on(server(), answers, asks, features).await
    }

    /// A bot that is connected, knows everybody in `server` and has registered its commands.
    pub async fn on(
        server: Value,
        answers: &Arc<Answers>,
        asks: impl FnOnce(AskService) -> AskService,
        features: impl FnOnce(&Arc<Client>) -> Features,
    ) -> Self {
        Self::open(server, answers, RateLimiter::default(), asks, features).await
    }

    /// A bot whose people have the allowance of `limiter`.
    pub async fn limited(answers: &Arc<Answers>, limiter: RateLimiter) -> Self {
        let nothing = |_: &_| Features::default();
        Self::open(server(), answers, limiter, |asks| asks, nothing).await
    }

    async fn open(
        server: Value,
        answers: &Arc<Answers>,
        limiter: RateLimiter,
        asks: impl FnOnce(AskService) -> AskService,
        features: impl FnOnce(&Arc<Client>) -> Features,
    ) -> Self {
        let wire = DiscordWire::start(&[server]).await;
        let client = Client::new(connection_to(&wire)).unwrap();
        let service = asks(front(&client, answers.clone(), limiter));
        let features = features(&client);
        let bot = Bot::new(
            client.clone(),
            Arc::new(service),
            GUILD,
            system_clock(),
            features,
        );
        let running = bot.clone();
        tokio::spawn(async move { running.run().await });
        let known = |_: &_| {
            let guild = client.guild(GUILD)?;
            guild.members_complete.then_some(())
        };
        wire.until("the guild and its members", known).await;
        Self { wire, bot }
    }

    // --- what people do ------------------------------------------------------------------

    /// Somebody mentions the bot in #general.
    pub fn mention(&self, by: i64, text: &str) -> i64 {
        self.write(by, &format!("<@{BOT_ID}> {text}"))
    }

    /// Somebody writes in #general.
    pub fn write(&self, by: i64, text: &str) -> i64 {
        self.wire.channel_message(GUILD, GENERAL, by, text)
    }

    pub fn dm(&self, by: i64, text: &str) -> i64 {
        self.wire.direct_message(by, text)
    }

    /// Somebody uses a command in #general.
    pub fn command(&self, by: i64, name: &str, options: &[(&str, &str)]) {
        let data = command_data(name, options);
        self.wire.command(by, Some(GUILD), GENERAL, data);
    }

    pub fn command_in_dm(&self, by: i64, name: &str, options: &[(&str, &str)]) {
        let channel_id = self.wire.direct_channel(by);
        self.wire
            .command(by, None, channel_id, command_data(name, options));
    }

    // --- what they read --------------------------------------------------------------------

    /// The only message sent so far, once there is one.
    pub async fn only(&self) -> Sent {
        let sent = self.wire.nth(1).await;
        self.settle().await;
        assert_eq!(self.wire.sent().len(), 1, "{:?}", self.wire.sent());
        sent
    }

    /// Long enough for whatever was going to be sent to have been sent.
    pub async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(60)).await;
    }

    /// The visibility of each "thinking…" so far: whether only the caller sees it.
    pub fn deferrals(&self) -> Vec<bool> {
        let requests = self.wire.requests();
        let deferred = requests
            .iter()
            .filter(|request| request.path.contains("/callback") && request.body["type"] == 5);
        deferred
            .map(|request| request.body["data"]["flags"].as_u64().unwrap_or_default() & 64 != 0)
            .collect()
    }
}

pub fn command_data(name: &str, options: &[(&str, &str)]) -> Value {
    let options: Vec<_> = options
        .iter()
        .map(|(name, value)| json!({"type": 3, "name": name, "value": value}))
        .collect();
    json!({"id": "1", "name": name, "type": 1, "options": options})
}

/// The front door over the permissions of the connected server.
pub fn front(client: &Arc<Client>, answers: Arc<Answers>, limiter: RateLimiter) -> AskService {
    let held = client.clone();
    let source = GuildSource::plain(Arc::new(move || held.guild(GUILD)));
    let indexed = scope(&[GENERAL, LEADERSHIP]);
    AskService::new(
        Arc::new(DiscordAclResolver::new(source.clone(), indexed.clone())),
        DiscordAudienceResolver::new(source, indexed),
        answers,
        Arc::new(limiter),
    )
}

// --- keys --------------------------------------------------------------------------------

/// Each person's keys by service, unsealed.
#[derive(Default)]
pub struct Keys(pub Shared<BTreeMap<(PersonRef, String), String>>);

impl Keys {
    pub fn of(&self, who: i64) -> Vec<String> {
        let keys = self.0.lock();
        let theirs = keys.iter().filter(|((owner, _), _)| *owner == person(who));
        theirs.map(|(_, key)| key.clone()).collect()
    }
}

fn shown(service: &str, key: &str) -> HeldKey {
    HeldKey {
        service: service.to_owned(),
        last4: key[key.len() - 4..].to_owned(),
        connected_at: Utc::now(),
    }
}

#[async_trait]
impl PersonalKeyStore for Keys {
    async fn save(
        &self,
        person: &PersonRef,
        service: &str,
        key: &str,
    ) -> anyhow::Result<Option<HeldKey>> {
        let row = (person.clone(), service.to_owned());
        self.0.lock().insert(row, key.to_owned());
        Ok(Some(shown(service, key)))
    }

    async fn key_for(&self, person: &PersonRef, service: &str) -> anyhow::Result<Option<String>> {
        let row = (person.clone(), service.to_owned());
        Ok(self.0.lock().get(&row).cloned())
    }

    async fn held(&self, person: &PersonRef, service: &str) -> anyhow::Result<Option<HeldKey>> {
        let key = self.key_for(person, service).await?;
        Ok(key.map(|key| shown(service, &key)))
    }

    async fn forget(&self, person: &PersonRef, service: Option<&str>) -> anyhow::Result<u64> {
        let mut keys = self.0.lock();
        let before = keys.len();
        keys.retain(|(who, kind), _| who != person || service.is_some_and(|s| s != kind));
        Ok((before - keys.len()) as u64)
    }
}
