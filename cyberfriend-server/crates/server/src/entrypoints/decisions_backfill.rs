//! Puts history captured before the decision log back in the extraction queue, then exits.
//!
//! It resets the extraction mark of live messages that carry a decision marker, said between two
//! days in the channels in indexing scope. The ingest process then reads them again at its usual
//! rate; see `docs/operations.md` for what that costs, and for what it does to the asks already
//! recorded on those messages.
use std::{collections::BTreeSet, sync::Arc};

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use clap::{CommandFactory, FromArgMatches, Parser, error::ErrorKind};
use cyberfriend_core::app::{
    decisions::backfill::{BackfillReport, BackfillWindow, DecisionBackfill},
    scope::{LiveScope, ScopeProvider},
};
use cyberfriend_postgres::decisions_postgres::PostgresDecisionBackfill;
use sqlx::PgPool;

use crate::{
    composition::{build_live_scope, connect},
    config::{Settings, process_environment},
};

#[derive(Clone, Copy, Debug, Parser)]
#[command(name = "decisions-backfill")]
pub struct Arguments {
    /// First day to reset, YYYY-MM-DD, from midnight UTC
    #[arg(long)]
    pub since: NaiveDate,

    /// First day NOT to reset, YYYY-MM-DD, from midnight UTC: the day decision extraction was
    /// deployed (default: up to now)
    #[arg(long)]
    pub until: Option<NaiveDate>,
}

impl Arguments {
    /// Refuses a window that is empty.
    pub fn check(self) -> Result<Self, clap::Error> {
        if self.until.is_some_and(|until| until <= self.since) {
            let reason = "--until must be a later day than --since";
            return Err(Self::command().error(ErrorKind::ValueValidation, reason));
        }
        Ok(self)
    }

    /// Reads a command line, without the name of the program.
    pub fn read<'a>(line: impl IntoIterator<Item = &'a str>) -> Result<Self, clap::Error> {
        let command = Self::command().no_binary_name(true);
        Self::from_arg_matches(&command.try_get_matches_from(line)?)?.check()
    }
}

pub fn start_of(day: NaiveDate) -> DateTime<Utc> {
    day.and_time(NaiveTime::MIN).and_utc()
}

pub async fn backfill(
    pool: &PgPool,
    asked: Arguments,
    channel_ids: BTreeSet<i64>,
) -> anyhow::Result<BackfillReport> {
    let window = BackfillWindow {
        since: start_of(asked.since),
        until: asked.until.map(start_of),
        channel_ids,
    };
    let ledger = Arc::new(PostgresDecisionBackfill::new(pool.clone()));
    DecisionBackfill::new(ledger).run(&window).await
}

/// The channels in indexing scope, as ingest reads them.
///
/// Ingest starts from the environment's scope when stored configuration cannot be read. That may
/// still list a channel an operator removed, and this can simply be run again, so it refuses.
pub async fn indexing_scope(scope: &LiveScope) -> anyhow::Result<BTreeSet<i64>> {
    anyhow::ensure!(
        scope.refresh().await.applied,
        "could not read stored configuration; nothing was reset"
    );
    Ok(scope.current())
}

pub fn describe(report: &BackfillReport, asked: Arguments) -> String {
    let mut window = format!("since {}", asked.since);
    if let Some(until) = asked.until {
        window.push_str(&format!(", before {until},"));
    }
    format!(
        "reset {} message(s) {window} for decision extraction ({} carry a decision marker, {} were \
         already pending; {} scanned)",
        report.reset,
        report.matched,
        report.already_pending(),
        report.scanned
    )
}

#[expect(clippy::print_stdout, reason = "the answer to whoever ran the command")]
pub async fn run(asked: Arguments) -> anyhow::Result<()> {
    let asked = asked.check().unwrap_or_else(|error| error.exit());
    let settings = Settings::from_env()?;
    let pool = connect(&settings)?;
    let scope = build_live_scope(&settings, &pool, &process_environment());
    let channels = indexing_scope(&scope).await?;
    println!("indexing scope: {} channel(s)", channels.len());
    let report = backfill(&pool, asked, channels).await?;
    println!("{}", describe(&report, asked));
    Ok(())
}
