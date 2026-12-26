//! The other half: what the ingest process captures and extracts, over the bot's database.
//!
//! The bot never sees talk it is not addressed in; ingest does. A message goes in as the gateway sends
//! it and through the process's own listener, so what is dropped (bots, direct messages, private
//! threads, channels out of scope) is dropped by production code, and stored and extracted by its live
//! loop. Only the model is scripted, behind the real prompt and the real parser.
use std::{sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        asks::worker::{BacklogExtractionWorker, BacklogLimits},
        clock::fixed_clock,
        configuration::Environment,
        decisions::backfill::BackfillReport,
    },
    domain::identity::ChannelRef,
    ports::store::Store,
};
use cyberfriend_server::{
    composition::{Edges, build_live_scope, build_trace_retention, build_trace_withdrawal},
    config::Settings,
    entrypoints::{
        decisions_backfill::{self, Arguments},
        ingest::{
            Ingest, IngestEdges,
            loops::{
                ScopedExtractionLedger, live_loop, trace_retention_pass, trace_withdrawal_pass,
            },
            run_jobs,
        },
    },
    health::HealthState,
};
use serde_json::{Value, json};

use super::{
    discord::{Discord, layout},
    model::{Chat, ScriptedChat},
};

pub struct Capture {
    pub process: Ingest,
    settings: Settings,
    edges: IngestEdges,
}

impl Capture {
    pub fn build(
        settings: Settings,
        edges: &Edges,
        discord: &Discord,
        chat: &Arc<ScriptedChat>,
    ) -> Self {
        let edges = IngestEdges {
            pool: edges.pool.clone(),
            http: edges.http.clone(),
            embeddings: edges.embeddings.clone(),
            extractor: Arc::new(Chat(chat.clone())),
            discord: discord.connection(),
            clock: edges.clock.clone(),
        };
        let (environ, state) = (Environment::new(), HealthState::default());
        let process = Ingest::build(settings.clone(), edges.clone(), &environ, state).unwrap();
        process.client.dispatch("GUILD_CREATE", layout());
        Self {
            process,
            settings,
            edges,
        }
    }

    /// Tells ingest of something else that happened in the guild.
    pub fn sees(&self, kind: &str, data: Value) {
        self.process.client.dispatch(kind, data);
    }

    /// Takes in one event of the gateway and stores what comes of it. False when it was dropped.
    pub async fn deliver(&self, said: Value) -> bool {
        let process = &self.process;
        process.client.dispatch("MESSAGE_CREATE", said);
        if process.source.pending() == 0 {
            return false;
        }
        let state = HealthState::default();
        let worker = process.asks.as_ref().map(|asks| asks.worker.clone());
        let (source, service) = (process.source.clone(), process.service.clone());
        let live = live_loop(
            source,
            service,
            state.clone(),
            worker,
            self.edges.clock.clone(),
        );
        let handled = async {
            // The loop reports its queue after each message it is done with.
            while state.report().details.get("live_queue") != Some(&json!(0)) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        tokio::select! {
            () = live => panic!("the live loop ended"),
            handled = tokio::time::timeout(Duration::from_secs(5), handled) => {
                handled.expect("ingest did not get done with a message in 5 s");
            }
        }
        // The loop logs a capture that failed and goes on.
        let stored = state.report().last_message_ingested_at.is_some();
        assert!(stored, "a message in scope was not captured");
        true
    }

    /// Runs one of the jobs that `main` runs, for as long as the caller waits for it.
    pub async fn run_job(&self, name: &str) -> anyhow::Result<()> {
        let mut jobs = self.process.jobs()?;
        jobs.retain(|job| job.name == name);
        assert_eq!(jobs.len(), 1, "no job {name}");
        run_jobs(jobs).await
    }

    /// Somebody deletes a message.
    pub async fn delete(&self, message_id: i64) {
        self.process
            .handler
            .on_message_delete(message_id)
            .await
            .unwrap();
    }

    /// Extracts from everything captured, whether a batch is ready or not.
    pub async fn extract(&self) -> usize {
        self.process.asks.as_ref().unwrap().worker.flush_all().await
    }

    /// One pass over history, within the scope that stored configuration puts in force.
    pub async fn drain_backlog(&self) {
        self.process.scope.refresh().await;
        let store: Arc<_> = self.process.store.clone();
        let ledger = ScopedExtractionLedger::new(store, self.process.scope.clone());
        let limits = BacklogLimits {
            batch_messages: usize::try_from(self.settings.ask_extraction_window_messages).unwrap(),
            ..BacklogLimits::default()
        };
        let worker = self.process.asks.as_ref().unwrap().worker.clone();
        let backlog = BacklogExtractionWorker::new(worker, Arc::new(ledger)).with_limits(limits);
        backlog.run_once().await.unwrap();
    }

    /// `decisions-backfill --since`, over the scope the command reads.
    pub async fn backfill_decisions(&self, line: &[&str]) -> BackfillReport {
        let asked = Arguments::read(line.iter().copied()).unwrap();
        let scope = build_live_scope(&self.settings, &self.edges.pool, &Environment::new());
        let channels = decisions_backfill::indexing_scope(&scope).await.unwrap();
        decisions_backfill::backfill(&self.edges.pool, asked, channels)
            .await
            .unwrap()
    }

    /// One pass of the loop that withdraws traces: the search in Langfuse, then the deletions.
    pub async fn sweep_traces(&self) {
        let withdrawal = build_trace_withdrawal(&self.settings, &self.edges.pool, &self.edges.http);
        let withdrawal = withdrawal.unwrap().expect("tracing is configured");
        let state = HealthState::default();
        trace_withdrawal_pass(&withdrawal, &state, &self.edges.clock)
            .await
            .unwrap();
    }

    /// One pass of the loop that expires traces, as if it ran at `now`.
    pub async fn expire_traces(&self, now: DateTime<Utc>) {
        let retention = build_trace_retention(&self.settings, &self.edges.pool, &self.edges.http);
        let retention = retention.unwrap().expect("tracing is configured");
        let state = HealthState::default();
        trace_retention_pass(&retention, &state, &fixed_clock(now))
            .await
            .unwrap();
    }

    pub fn store(&self) -> Arc<dyn Store> {
        self.process.store.clone()
    }
}

pub fn channel_ref(id: i64) -> ChannelRef {
    ChannelRef::new("discord", id)
}
