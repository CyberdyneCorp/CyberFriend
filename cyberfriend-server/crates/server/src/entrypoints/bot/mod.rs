//! The bot: answers questions on Discord, and sends the messages other processes only queue.
//!
//! [`assemble`] builds the whole process over its edges and starts nothing; [`Process::run`] connects
//! and runs it. An end-to-end test hands over fakes for the edges and for Discord, so what it drives is
//! the graph a deployment runs.
//!
//! What can refuse the deployment does so in [`assemble`]: a model that cannot serve an enabled stage,
//! embeddings of another width than the schema's. That is before Discord hears of us, and so before
//! anybody can ask something that would fail.
//!
//! One client, one scope and one set of permission caches are shared by everything below. The caches are
//! cleared by that client's events: over another client they would go on granting what was revoked.
use std::{pin::Pin, sync::Arc, time::Duration};

use cyberfriend_adapters::discord::{
    accounts::LinkNotices,
    acl::{GuildSource, PermissionCaches},
    bot::{
        Bot, Features,
        indexing::{DiscordChannelAccess, DiscordIndexNotifier},
    },
    client::{Client, Connection, full_intents},
    delivery::{DiscordNotificationSender, DiscordTaskMessenger},
    events::Event,
    gateway::attach_permission_listeners,
};
use cyberfriend_core::app::{
    alert_requests::AlertRequests,
    alerts::AlertRunner,
    ask::AskService,
    asks::{corrections::CorrectionService, obligations::discord_message_url},
    channel_listing::ChannelListingService,
    configuration::{ConfigurationEditor, Environment},
    conversation::Conversations,
    facts::PersonalFactsService,
    feature_request_news::{self, StatusNewsRunner},
    indexing::IndexingService,
    notifications::NotificationDelivery,
    schedules::ScheduledTaskRunner,
    scope::{LiveScope, ScopeProvider},
};
use cyberfriend_postgres::{
    admin_postgres::PostgresChangeRecord, asks_postgres::PostgresAskStore,
    config_postgres::PostgresConfigurationStore, documents_store::PostgresDocumentStore,
    postgres::PostgresStore,
};
use tokio::{sync::watch, task::JoinSet};

pub use self::loops::Pace;
use super::{ingest::loops::scope_loop, shutdown};
use crate::{
    composition::{
        AnswerStack, AskParts, Edges, GuildReaders, ask_policy, bounds, build_account_provisioner,
        build_accounts, build_alert_requests, build_alert_runner, build_answer_stack,
        build_ask_service, build_catch_up, build_channel_listing, build_conversations,
        build_feature_request_news, build_feature_requests, build_link_announcements,
        build_live_scope, build_notification_delivery, build_notification_preferences,
        build_personal_facts, build_privacy, build_said_by, build_schedules, build_task_runner,
        build_tracing_notice, build_voice_questions, retention_facts,
    },
    config::{Settings, process_environment},
    health::{self, HealthState},
};

pub mod loops;

/// What the process sends without being asked. `None` is a feature that is off.
pub struct Sweeps {
    pub notifications: Option<NotificationDelivery>,
    pub tasks: Option<ScheduledTaskRunner>,
    pub alerts: Option<AlertRunner>,
    pub link_notices: Option<LinkNotices>,
    pub suggestion_news: StatusNewsRunner,
}

/// The assembled process, before anything in it runs.
pub struct Process {
    settings: Settings,
    pub edges: Edges,
    pub stack: AnswerStack,
    pub scope: Arc<LiveScope>,
    pub conversations: Arc<Conversations>,
    pub facts: Arc<PersonalFactsService>,
    pub readers: GuildReaders,
    pub asks: Arc<AskService>,
    pub features: Features,
    pub bot: Arc<Bot>,
    pub sweeps: Sweeps,
}

/// Builds the process over `edges`, and over a Discord it does not connect to yet.
pub async fn assemble(
    settings: Settings,
    edges: Edges,
    discord: Connection,
    environ: &Environment,
) -> anyhow::Result<Process> {
    let stack = build_answer_stack(&settings, true, &edges).await?;
    let scope = build_live_scope(&settings, &edges.pool, environ);
    // Before the first question: the environment may still name a channel an operator removed. A read
    // that fails keeps the environment's scope.
    scope.refresh().await;

    let client = Client::new(discord)?;
    let caches = PermissionCaches::new();
    attach_permission_listeners(&client, caches.clone(), "bot");
    let (guild_id, at) = (settings.discord_guild_id, client.clone());
    let guild = GuildSource::live(Arc::new(move || at.guild(guild_id)), caches);
    let readers = GuildReaders::over(guild, scope.clone());

    let conversations = build_conversations(&settings, &edges.pool, edges.summary_chat.clone())?;
    let conversations = Arc::new(conversations);
    let facts = Arc::new(build_personal_facts(&edges.pool));
    let alerts = build_alert_requests(&settings, &edges.pool, &edges.http, &edges.clock)?;
    let alerts = alerts.map(Arc::new);
    let parts = AskParts {
        search: Some(stack.search.clone()),
        // The ledger the federation reads before a call: over another one people would be asked for
        // approvals that nothing checks.
        confirmations: stack.federation.as_ref().map(|f| f.confirmations.clone()),
        conversations: Some(conversations.clone()),
        facts: Some(facts.clone()),
        personal_keys: stack.personal_keys.clone(),
        catchup: Some(Arc::new(build_catch_up(
            &settings,
            &stack.search,
            stack.chat.clone(),
            edges.clock.clone(),
        ))),
        said_by: Some(Arc::new(build_said_by(
            &settings,
            &stack.search,
            stack.chat.clone(),
            edges.clock.clone(),
        ))),
        alerts: alerts.clone(),
        tracer: Some(stack.tracer.clone()),
        tracing_notice: build_tracing_notice(&settings, &edges.pool, edges.clock.clone())
            .map(Arc::new),
    };
    let corrections = CorrectionService::new(
        Arc::new(PostgresAskStore::new(edges.pool.clone())),
        ask_policy(&settings)?,
    );
    let answers = stack.answers.clone();
    let asks = build_ask_service(readers.clone(), answers, parts, edges.clock.clone())
        .with_corrections(Arc::new(corrections));
    let asks = Arc::new(asks);

    let listing = build_channel_listing(scope.clone(), readers.acl.clone());
    let features = build_features(
        &settings,
        &edges,
        &stack,
        &client,
        &scope,
        Arc::new(listing),
        alerts,
    )?;
    let bot = Bot::new(
        client,
        asks.clone(),
        guild_id,
        edges.clock.clone(),
        features.clone(),
    );
    let sweeps = build_sweeps(&settings, &edges, &readers, &asks, &bot)?;
    Ok(Process {
        settings,
        edges,
        stack,
        scope,
        conversations,
        facts,
        readers,
        asks,
        features,
        bot,
        sweeps,
    })
}

/// What the commands act through.
fn build_features(
    settings: &Settings,
    edges: &Edges,
    stack: &AnswerStack,
    client: &Arc<Client>,
    scope: &Arc<LiveScope>,
    listing: Arc<ChannelListingService>,
    alerts: Option<Arc<AlertRequests>>,
) -> anyhow::Result<Features> {
    let (pool, clock) = (&edges.pool, || edges.clock.clone());
    let provisioner = edges
        .account_provisioner
        .clone()
        .or_else(|| build_account_provisioner(settings, &edges.issuer));
    let voice = build_voice_questions(
        settings,
        pool,
        &edges.http,
        edges.voice_fetcher.clone(),
        clock(),
    )?;
    let privacy =
        build_privacy(pool, retention_facts(settings), clock()).with_channels(listing.clone());
    Ok(Features {
        capabilities: stack.capabilities.clone(),
        indexing: Some(Arc::new(build_indexing(settings, edges, client, scope))),
        channels: Some(listing),
        // Also where nothing is sent any more: somebody who was ever sent something must be able to
        // stop it.
        notifications: Some(Arc::new(build_notification_preferences(pool))),
        schedules: build_schedules(settings, pool).map(Arc::new),
        alerts,
        suggestions: Some(Arc::new(build_feature_requests(pool, clock()))),
        privacy: Some(Arc::new(privacy)),
        keys: stack.personal_keys.clone(),
        accounts: build_accounts(settings, pool, provisioner, clock()).map(Arc::new),
        voice: voice.map(Arc::new),
    })
}

/// `/index` and `/unindex`, writing the setting the console writes, over the scope answers are
/// bounded by. Its purges are the ones retention and opting out use.
pub fn build_indexing(
    settings: &Settings,
    edges: &Edges,
    client: &Arc<Client>,
    scope: &Arc<LiveScope>,
) -> IndexingService {
    let pool = &edges.pool;
    let access = DiscordChannelAccess::new(
        client.clone(),
        settings.discord_guild_id,
        edges.clock.clone(),
    );
    IndexingService::new(
        scope.clone(),
        ConfigurationEditor::new(Arc::new(PostgresConfigurationStore::new(pool.clone()))),
        Arc::new(access),
        Arc::new(PostgresChangeRecord::new(pool.clone())),
        vec![
            Arc::new(PostgresStore::new(pool.clone(), None)),
            Arc::new(PostgresDocumentStore::new(pool.clone())),
        ],
        Arc::new(DiscordIndexNotifier::new(client.clone())),
    )
}

fn build_sweeps(
    settings: &Settings,
    edges: &Edges,
    readers: &GuildReaders,
    asks: &Arc<AskService>,
    bot: &Arc<Bot>,
) -> anyhow::Result<Sweeps> {
    let (pool, clock) = (&edges.pool, || edges.clock.clone());
    let outbox = bot.client().outbox();
    // Without the heading of a scheduled question: these texts carry their own.
    let unheaded = || Arc::new(DiscordTaskMessenger::alerts(outbox.clone()));
    let scheduled = Arc::new(DiscordTaskMessenger::scheduled(outbox.clone()));
    Ok(Sweeps {
        notifications: build_drain(settings, edges, readers, bot)?,
        tasks: build_task_runner(settings, pool, asks.clone(), scheduled),
        alerts: build_alert_runner(settings, pool, unheaded(), &edges.http, &edges.clock)?,
        link_notices: bot.link_notices(build_link_announcements(pool, clock())),
        suggestion_news: build_feature_request_news(pool, unheaded(), clock()),
    })
}

/// What sends the obligations ingest queued, to people who can still read where they were asked.
fn build_drain(
    settings: &Settings,
    edges: &Edges,
    readers: &GuildReaders,
    bot: &Arc<Bot>,
) -> anyhow::Result<Option<NotificationDelivery>> {
    if !settings.notifications_enabled {
        tracing::warn!(
            hint = "NOTIFICATIONS_ENABLED=false; nothing queued will be delivered",
            "bot.notifications_disabled"
        );
        return Ok(None);
    }
    let message_url = discord_message_url(settings.discord_guild_id);
    let sender = DiscordNotificationSender::new(bot.client().outbox().clone(), message_url);
    let acl = readers.acl.clone();
    let delivery = build_notification_delivery(settings, &edges.pool, acl, Arc::new(sender))?;
    Ok(Some(delivery))
}

pub type Work = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>>;

fn lasting(work: impl Future<Output = ()> + Send + 'static) -> Work {
    Box::pin(async move {
        work.await;
        Ok(())
    })
}

impl Process {
    /// Connects, and runs until the connection ends or something fails.
    pub async fn run(self, state: HealthState) -> anyhow::Result<()> {
        state.detail("indexing_scope", self.scope.status());
        let ready = report_ready(self.bot.client(), &state);
        self.say_what_starts();
        let (bot, scope) = (self.bot.clone(), self.scope.clone());
        let sweeps = self.sweeps(&state, &ready)?;
        run_beside_scope(async move { bot.run().await }, scope, state, sweeps).await
    }

    fn say_what_starts(&self) {
        let guild_id = self.settings.discord_guild_id;
        let indexed = self.scope.current().len();
        tracing::info!(guild_id, indexed, "bot.starting");
        if indexed == 0 {
            tracing::warn!(
                hint = "add a channel in the admin console or set INDEXED_CHANNEL_IDS",
                "bot.no_indexed_channels"
            );
        }
    }

    fn sweeps(
        self,
        state: &HealthState,
        ready: &watch::Receiver<bool>,
    ) -> anyhow::Result<Vec<Work>> {
        let clock = self.edges.clock.clone();
        let every = |interval: Duration| Pace {
            interval,
            ready: ready.clone(),
            state: state.clone(),
            clock: clock.clone(),
        };
        let (settings, sweeps) = (&self.settings, self.sweeps);
        let mut running = Vec::new();
        if let Some(delivery) = sweeps.notifications {
            let pace = every(loops::NOTIFICATION_DRAIN_INTERVAL);
            running.push(lasting(loops::notification_loop(delivery, pace)));
        }
        if let Some(runner) = sweeps.tasks {
            let interval = settings.scheduled_sweep_seconds;
            let pace = every(bounds::seconds("SCHEDULED_SWEEP_SECONDS", interval)?);
            running.push(lasting(loops::scheduled_task_loop(runner, pace)));
        }
        if let Some(runner) = sweeps.alerts {
            let interval = settings.alert_sweep_seconds;
            let pace = every(bounds::seconds("ALERT_SWEEP_SECONDS", interval)?);
            running.push(lasting(loops::alert_loop(runner, pace)));
        }
        if let Some(notices) = sweeps.link_notices {
            let pace = every(loops::LINK_NOTICE_INTERVAL);
            running.push(lasting(loops::link_notice_loop(notices, pace)));
        }
        let interval = feature_request_news::SWEEP_INTERVAL_SECONDS;
        let pace = every(Duration::from_secs_f64(interval));
        let news = loops::suggestion_news_loop(sweeps.suggestion_news, pace);
        running.push(lasting(news));
        Ok(running)
    }
}

/// Reports the gateway on the health endpoint once it is up, and tells whoever waits for it.
fn report_ready(client: &Client, state: &HealthState) -> watch::Receiver<bool> {
    let (gateway, ready) = watch::channel(false);
    let state = state.clone();
    client.listen(Arc::new(move |event: &Event| {
        if let Event::Ready { .. } = event {
            state.update(|report| report.gateway_connected = true);
            gateway.send_replace(true);
        }
    }));
    ready
}

/// Runs `work` with the loop that keeps the scope current, and ends with whichever ends first.
///
/// When the gateway is gone, a process that goes on refreshing serves nobody. When a loop is gone, one
/// that goes on answering does so from a scope that is frozen, or with a feature that is silently dead.
pub async fn run_beside_scope(
    work: impl Future<Output = anyhow::Result<()>> + Send + 'static,
    scope: Arc<LiveScope>,
    state: HealthState,
    extra: Vec<Work>,
) -> anyhow::Result<()> {
    let mut running = JoinSet::new();
    running.spawn(work);
    running.spawn(lasting(scope_loop(scope, state)));
    for work in extra {
        running.spawn(work);
    }
    let first = running.join_next().await;
    running.shutdown().await;
    first.unwrap_or(Ok(Ok(())))?
}

pub async fn run() -> anyhow::Result<()> {
    let settings = Settings::from_env()?;
    let state = HealthState::default();
    let port = settings.health_port;
    let health = health::serve(health::build_app(state.clone(), None), port);
    let discord = Connection::new(settings.discord_token.expose(), full_intents());
    let serving = async {
        let edges = Edges::production(&settings)?;
        let environ = process_environment();
        let process = assemble(settings, edges, discord, &environ).await?;
        process.run(state).await
    };
    tokio::select! {
        served = health => Ok(served?),
        ended = serving => ended,
        asked = shutdown::requested() => {
            tracing::info!("bot.stopping");
            Ok(asked?)
        }
    }
}
