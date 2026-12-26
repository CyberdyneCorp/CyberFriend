//! Discord ingestion.
//!
//! Concurrent jobs make up the process, each a loop that survives its own failures:
//!
//! - `scope`: indexing scope, re-read from runtime configuration
//! - `live`: messages the gateway hands us, persisted as they arrive
//! - `backfill`: history, newest first, resuming from stored cursors
//! - `reconcile`: edits and deletions of the last day that happened while we were not running
//! - `history`: the same for everything stored, at the start and then daily
//! - `windows`: retrieval units, rebuilt from newly captured messages
//! - `embeddings`: windows without a current vector
//! - `extraction`: asks read out of newly captured conversation
//! - `ask_backlog`: asks read out of everything backfill imported
//! - `ask_state`: open, answered or stale, from observed events only
//! - `notify`: obligations addressed to one person, queued for the bot to send
//! - `memory`, `accounts`, `trace_retention`: records past their retention, deleted
//! - `trace_withdrawal`, `erasure`: deletions that were interrupted, finished
//!
//! Exactly one replica runs; see [`replica`]. Every job asks the same live scope which channels are
//! in it each time it acts, so a channel an operator adds or removes in the console needs no restart.
//!
//! Extraction is here and not on the query path: it would repeat identical work on every question,
//! and see only what retrieval happened to surface. Notifications are only queued here. The bot,
//! which holds the connection people can be messaged through, sends them.
use std::{pin::Pin, sync::Arc};

use anyhow::Context;
use async_trait::async_trait;
use cyberfriend_adapters::{
    discord::{
        client::{Client, Connection, full_intents},
        gateway::{GatewayEventHandler, IngestListener},
        source::{DiscordChatSource, DiscordHistoryReader, Reconciler, StoredRevisions},
    },
    http::HttpClient,
    llm::asks_extraction::UsageMeter,
};
use cyberfriend_core::{
    app::{
        asks::{
            ports::AskExtractor,
            worker::{BacklogExtractionWorker, BacklogLimits},
        },
        clock::{Clock, system_clock},
        configuration::Environment,
        ingest::{DecisionSink, EmbeddingWorker, IngestService, TraceSink},
        reasoning::tracing::TraceWithdrawal,
        scope::{LiveScope, ScopeProvider},
        windowing::WindowBuilder,
    },
    ports::{sources::EmbeddingClient, store::Store},
};
use cyberfriend_postgres::{connect::connect_options, postgres::PostgresStore};
use sqlx::PgPool;
use tokio::{
    sync::{Notify, watch},
    task::JoinSet,
};

use self::{
    loops::{BackfillPace, ScopedExtractionLedger},
    replica::Replica,
};
use super::shutdown;
use crate::{
    composition::{
        AskPipeline, AskPipelineEdges, bounds, build_account_retention, build_ask_extractor,
        build_ask_pipeline, build_corpus_store, build_decision_store, build_erasure,
        build_live_scope, build_memory_retention, build_obligation_notifier, build_trace_retention,
        build_trace_withdrawal, connect, embeddings_over, outbound_http,
    },
    config::{Settings, process_environment},
    health::{self, HealthState},
};

pub mod loops;
pub mod replica;

/// What the process reaches the outside through. It answers nobody, so it holds no chat model.
#[derive(Clone)]
pub struct IngestEdges {
    pub pool: PgPool,
    /// What the tracer's deletions go through.
    pub http: Arc<dyn HttpClient>,
    pub embeddings: Arc<dyn EmbeddingClient>,
    /// Reads asks and decisions out of a conversation.
    pub extractor: Arc<dyn AskExtractor>,
    pub discord: Connection,
    pub clock: Clock,
}

impl IngestEdges {
    pub fn production(settings: &Settings) -> anyhow::Result<Self> {
        let http = outbound_http()?;
        let usage = Arc::new(UsageMeter::default());
        Ok(Self {
            pool: connect(settings)?,
            embeddings: Arc::new(embeddings_over(settings, &http)?),
            extractor: Arc::new(build_ask_extractor(settings, &http, usage)),
            discord: Connection::new(settings.discord_token.expose(), full_intents()),
            clock: system_clock(),
            http,
        })
    }
}

/// One thing the process does for as long as it runs. An error from it ends the process.
pub struct Job {
    pub name: &'static str,
    run: Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>>,
}

impl Job {
    /// A job that absorbs its own failures.
    fn lasting(name: &'static str, run: impl Future<Output = ()> + Send + 'static) -> Self {
        Self::new(name, async move {
            run.await;
            Ok(())
        })
    }

    fn new(
        name: &'static str,
        run: impl Future<Output = anyhow::Result<()>> + Send + 'static,
    ) -> Self {
        let run = Box::pin(run);
        Self { name, run }
    }
}

/// The assembled process, before anything in it runs.
pub struct Ingest {
    settings: Settings,
    edges: IngestEdges,
    state: HealthState,
    pub scope: Arc<LiveScope>,
    pub store: Arc<PostgresStore>,
    pub client: Arc<Client>,
    pub source: Arc<DiscordChatSource>,
    pub service: Arc<IngestService>,
    pub handler: Arc<GatewayEventHandler>,
    /// `None` when an operator has switched extraction off.
    pub asks: Option<AskPipeline>,
    /// True once the gateway has connected for the first time.
    ready: watch::Receiver<bool>,
    backfill_wake: Arc<Notify>,
    /// Traces quoting a deleted message have been marked.
    traces_wake: Arc<Notify>,
}

impl Ingest {
    /// Must run on a runtime: the listener starts the task that applies corrections.
    pub fn build(
        settings: Settings,
        edges: IngestEdges,
        environ: &Environment,
        state: HealthState,
    ) -> anyhow::Result<Self> {
        let pool = &edges.pool;
        let scope = build_live_scope(&settings, pool, environ);
        // Before any refresh, so the first stored change is not missed.
        let backfill_wake = Arc::new(Notify::new());
        scope.on_change(loops::wake_on_widening(backfill_wake.clone()));
        let traces_wake = Arc::new(Notify::new());

        let store = Arc::new(build_corpus_store(&settings, pool));
        let client = Client::new(edges.discord.clone())?;
        let reader = Arc::new(DiscordHistoryReader::new(client.clone()));
        let source = Arc::new(DiscordChatSource::new(reader));
        let asks = build_asks(&settings, &edges, &store)?;
        let service = Arc::new(build_ingest_service(
            &settings,
            &edges,
            source.clone(),
            store.clone(),
            scope.clone(),
            asks.as_ref(),
            &traces_wake,
        )?);

        let handler = GatewayEventHandler::new(service.clone(), source.clone())
            .with_clock(edges.clock.clone());
        let handler = Arc::new(handler);
        if let Some(asks) = &asks {
            // The only thing that records a reaction. Without it no ask is ever closed by one.
            handler.acknowledge_asks_with(asks.state.clone());
        }
        let (gateway, ready) = watch::channel(false);
        let report = state.clone();
        let listener = IngestListener::new(
            handler.clone(),
            settings.discord_guild_id,
            move |connected| {
                report.update(|report| report.gateway_connected = connected);
                if connected {
                    gateway.send_replace(true);
                }
            },
        );
        client.listen(Arc::new(listener));
        Ok(Self {
            settings,
            edges,
            state,
            scope,
            store,
            client,
            source,
            service,
            handler,
            asks,
            ready,
            backfill_wake,
            traces_wake,
        })
    }

    /// Everything the process does.
    pub fn jobs(&self) -> anyhow::Result<Vec<Job>> {
        let mut jobs = self.corpus_jobs();
        jobs.extend(self.retention_jobs()?);
        match &self.asks {
            Some(asks) => jobs.extend(self.ask_jobs(asks)?),
            None => tracing::warn!(
                hint = "ASK_EXTRACTION_ENABLED=false; nothing will answer obligation questions",
                "ingest.ask_extraction_disabled"
            ),
        }
        Ok(jobs)
    }

    /// What fills the corpus and makes it retrievable. None of it can be switched off.
    fn corpus_jobs(&self) -> Vec<Job> {
        let (state, clock) = (|| self.state.clone(), || self.edges.clock.clone());
        let store: Arc<dyn Store> = self.store.clone();
        let live_worker = self.asks.as_ref().map(|asks| asks.worker.clone());
        let live = loops::live_loop(
            self.source.clone(),
            self.service.clone(),
            state(),
            live_worker,
            clock(),
        );
        let pace = BackfillPace {
            interval: loops::BACKFILL_INTERVAL,
            ready: self.ready.clone(),
            wake: self.backfill_wake.clone(),
        };
        let backfill = loops::backfill_loop(
            self.service.clone(),
            self.scope.clone(),
            state(),
            pace,
            clock(),
        );
        let ledger = Arc::new(StoredRevisions(store.clone()));
        let reconciler = || {
            Reconciler::new(self.source.clone(), ledger.clone(), self.service.clone())
                .with_clock(clock())
        };
        let reconcile = loops::reconcile_loop(
            reconciler(),
            self.scope.clone(),
            loops::RECONCILE_INTERVAL,
            self.ready.clone(),
            clock(),
        );
        let history = loops::history_loop(
            reconciler(),
            self.scope.clone(),
            loops::HISTORY_INTERVAL,
            self.ready.clone(),
        );
        let naming = loops::name_people_when_ready(
            self.client.clone(),
            self.store.clone(),
            self.settings.discord_guild_id,
            self.ready.clone(),
        );
        let embedding = EmbeddingWorker::new(store.clone(), self.edges.embeddings.clone());
        vec![
            Job::lasting("scope", loops::scope_loop(self.scope.clone(), state())),
            Job::new("gateway", stay_connected(self.client.clone())),
            Job::lasting("live", live),
            Job::lasting("backfill", backfill),
            Job::lasting("naming", naming),
            Job::lasting("reconcile", reconcile),
            Job::lasting("history", history),
            Job::lasting("windows", loops::window_loop(self.service.clone(), store)),
            Job::lasting("embeddings", async move {
                embedding.run_forever(loops::IDLE).await;
            }),
        ]
    }

    /// What deletes. Unconditional, except for traces a deployment never exported: what was recorded
    /// while a feature was on must still age out once it is off.
    fn retention_jobs(&self) -> anyhow::Result<Vec<Job>> {
        let (settings, pool, http) = (&self.settings, &self.edges.pool, &self.edges.http);
        let (state, clock) = (|| self.state.clone(), || self.edges.clock.clone());
        let mut jobs = vec![
            Job::lasting(
                "memory",
                loops::memory_retention_loop(
                    build_memory_retention(settings, pool)?,
                    state(),
                    loops::MEMORY_RETENTION_INTERVAL,
                    clock(),
                ),
            ),
            Job::lasting(
                "accounts",
                loops::account_cleanup_loop(
                    build_account_retention(pool),
                    state(),
                    loops::ACCOUNT_CLEANUP_INTERVAL,
                    clock(),
                ),
            ),
            Job::lasting(
                "erasure",
                loops::erasure_sweep_loop(
                    build_erasure(pool, clock()),
                    state(),
                    loops::ERASURE_SWEEP_INTERVAL,
                    clock(),
                ),
            ),
        ];
        if let Some(withdrawal) = build_trace_withdrawal(settings, pool, http)? {
            let interval = loops::TRACE_WITHDRAWAL_INTERVAL;
            let withdrawal = Arc::new(withdrawal);
            let run = loops::trace_withdrawal_loop(
                withdrawal,
                state(),
                interval,
                self.traces_wake.clone(),
                clock(),
            );
            jobs.push(Job::lasting("trace_withdrawal", run));
        }
        if let Some(retention) = build_trace_retention(settings, pool, http)? {
            let interval = loops::TRACE_RETENTION_INTERVAL;
            let run = loops::trace_retention_loop(retention, state(), interval, clock());
            jobs.push(Job::lasting("trace_retention", run));
        }
        Ok(jobs)
    }

    /// What extracts asks, closes them, and tells people about them.
    fn ask_jobs(&self, asks: &AskPipeline) -> anyhow::Result<Vec<Job>> {
        let (state, clock) = (|| self.state.clone(), || self.edges.clock.clone());
        let ledger = ScopedExtractionLedger::new(self.store.clone(), self.scope.clone());
        let limits = BacklogLimits {
            // What it means on the live pass: how much conversation the model is shown at once.
            batch_messages: bounds::count(
                "ASK_EXTRACTION_WINDOW_MESSAGES",
                self.settings.ask_extraction_window_messages,
            )?,
            ..BacklogLimits::default()
        };
        let backlog =
            BacklogExtractionWorker::new(asks.worker.clone(), Arc::new(ledger)).with_limits(limits);
        let mut jobs = vec![
            Job::lasting(
                "extraction",
                loops::extraction_loop(asks.worker.clone(), state(), loops::IDLE),
            ),
            Job::lasting(
                "ask_backlog",
                loops::backlog_extraction_loop(
                    backlog,
                    state(),
                    loops::BACKLOG_EXTRACTION_INTERVAL,
                ),
            ),
            Job::lasting(
                "ask_state",
                loops::ask_state_loop(
                    asks.state.clone(),
                    state(),
                    loops::ASK_STATE_INTERVAL,
                    clock(),
                ),
            ),
        ];
        if self.settings.notifications_enabled {
            let notifier = build_obligation_notifier(&self.settings, &self.edges.pool)?;
            let interval = loops::NOTIFICATION_SWEEP_INTERVAL;
            let run = loops::notification_sweep_loop(notifier, state(), interval, clock());
            jobs.push(Job::lasting("notify", run));
        } else {
            tracing::warn!(
                hint = "NOTIFICATIONS_ENABLED=false; nothing will be queued to send",
                "ingest.notifications_disabled"
            );
        }
        Ok(jobs)
    }
}

fn build_asks(
    settings: &Settings,
    edges: &IngestEdges,
    store: &Arc<PostgresStore>,
) -> anyhow::Result<Option<AskPipeline>> {
    if !settings.ask_extraction_enabled {
        return Ok(None);
    }
    let over = AskPipelineEdges {
        extractor: edges.extractor.clone(),
        embeddings: edges.embeddings.clone(),
        ledger: store.clone(),
    };
    Ok(Some(build_ask_pipeline(settings, &edges.pool, over)?))
}

fn build_ingest_service(
    settings: &Settings,
    edges: &IngestEdges,
    source: Arc<DiscordChatSource>,
    store: Arc<PostgresStore>,
    scope: Arc<LiveScope>,
    asks: Option<&AskPipeline>,
    traces_wake: &Arc<Notify>,
) -> anyhow::Result<IngestService> {
    let windows = WindowBuilder {
        max_messages: bounds::count("WINDOW_MAX_MESSAGES", settings.window_max_messages)?,
        max_tokens: bounds::count("WINDOW_MAX_TOKENS", settings.window_max_tokens)?,
        gap: bounds::whole_seconds("WINDOW_GAP_SECONDS", settings.window_gap_seconds)?,
        ..WindowBuilder::default()
    };
    // With extraction switched off too: decisions recorded before that still rest on messages people
    // can delete.
    let decisions: Arc<dyn DecisionSink> = match asks {
        Some(asks) => asks.decisions.clone(),
        None => Arc::new(build_decision_store(&edges.pool, edges.embeddings.clone())),
    };
    let service = IngestService::new(source, store.clone(), windows, scope)
        .with_rewinder(store)
        .with_decisions(decisions);
    // Deleting a message has to reach the trace store too, or the text stays legible in every
    // exported run that quoted it.
    Ok(
        match build_trace_withdrawal(settings, &edges.pool, &edges.http)? {
            Some(traces) => service.with_traces(Arc::new(ExportedTraces {
                traces,
                wake: traces_wake.clone(),
            })),
            None => service,
        },
    )
}

/// The exported traces, as ingest reaches them when a message is deleted.
struct ExportedTraces {
    traces: TraceWithdrawal,
    wake: Arc<Notify>,
}

#[async_trait]
impl TraceSink for ExportedTraces {
    async fn withdraw_message(&self, message_id: i64) -> anyhow::Result<()> {
        if self.traces.mark_message(message_id).await? {
            self.wake.notify_one();
        }
        Ok(())
    }
}

async fn stay_connected(client: Arc<Client>) -> anyhow::Result<()> {
    client.login().await?;
    Ok(client.run().await?)
}

pub async fn run() -> anyhow::Result<()> {
    let settings = Settings::from_env()?;
    let state = HealthState::default();
    let edges = IngestEdges::production(&settings)?;
    let environ = process_environment();
    let port = settings.health_port;
    let health = health::serve(health::build_app(state.clone(), None), port);
    tokio::select! {
        served = health => Ok(served?),
        ended = ingest(settings, edges, &environ, state) => ended,
        asked = shutdown::requested() => {
            tracing::info!("ingest.stopping");
            Ok(asked?)
        }
    }
}

/// Waits for its turn, then runs every job until one of them fails.
pub async fn ingest(
    settings: Settings,
    edges: IngestEdges,
    environ: &Environment,
    state: HealthState,
) -> anyhow::Result<()> {
    let replica = Replica::wait(connect_options(settings.database_url.expose())?).await;
    let process = Ingest::build(settings, edges, environ, state)?;
    // Before anything is captured: the environment may still name a channel an operator removed. A
    // read that fails keeps the environment's scope, and is no reason not to start.
    loops::refresh_scope(&process.scope, &process.state).await;
    say_what_starts(&process);
    let mut jobs = process.jobs()?;
    jobs.push(Job::new("replica", replica.hold()));
    run_jobs(jobs).await
}

fn say_what_starts(process: &Ingest) {
    let settings = &process.settings;
    let indexed_channels = process.scope.current().len();
    tracing::info!(
        guild_id = settings.discord_guild_id,
        indexed_channels,
        health_port = settings.health_port,
        // `None`: no voice note or image is recorded, whatever is posted.
        media_since = ?settings.media_capture_since(),
        "ingest.starting"
    );
    if indexed_channels == 0 {
        // An empty corpus otherwise looks identical to a broken bot.
        tracing::warn!(
            hint = "add a channel in the admin console or set INDEXED_CHANNEL_IDS",
            "ingest.no_indexed_channels"
        );
    }
}

/// Runs them side by side. The first failure stops all of them; one that is merely done does not.
pub async fn run_jobs(jobs: Vec<Job>) -> anyhow::Result<()> {
    let mut running = JoinSet::new();
    for job in jobs {
        running.spawn(async move { job.run.await.context(job.name) });
    }
    while let Some(ended) = running.join_next().await {
        ended??;
    }
    Ok(())
}
