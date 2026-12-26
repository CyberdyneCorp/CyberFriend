//! Operator CLI for console credentials.
//!
//! A credential names an **operator**, and every change it makes is attributed to that name. Issue
//! one per person: two people sharing one puts the wrong name in the record, and nothing technical
//! can notice.
//!
//! `issue` prints the credential once. It is stored only as a hash, so a lost one is issued again and
//! the old one revoked. Issuing and revoking are themselves recorded, from this shell rather than
//! from a console session: the first credential has to be issued by somebody who holds none yet.
use clap::Subcommand;
use cyberfriend_core::admin::{
    audit::{ChangeRecord, ChangeRecordStore},
    auth::{Operator, OperatorTokens},
};
use cyberfriend_postgres::admin_postgres::{
    PostgresChangeRecord, PostgresOperatorTokens, grant_console_access, withdraw_console_access,
};
use sqlx::PgPool;

use crate::{
    admin::handlers::support::isoformat,
    composition::{lazy_pool, quoted},
    config::Settings,
};

#[derive(Clone, Debug, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// mint a credential for one named operator
    Issue {
        /// the operator's name, e.g. 'ana'
        operator: String,
        /// where this credential lives
        #[arg(long, default_value = "")]
        label: String,
    },
    /// withdraw one operator's credentials
    Revoke { operator: String },
    /// live credentials, hashes only
    List,
    /// the most recent configuration changes
    Log {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

pub async fn run(command: Command) -> anyhow::Result<()> {
    let settings = Settings::from_env()?;
    // No table is created here: against an unmigrated database this fails at once, where a table
    // quietly made by a CLI would drift from the schema unnoticed.
    let pool = lazy_pool(settings.database_url.expose())?;
    let lines = execute(&pool, command).await;
    pool.close().await;
    for line in lines? {
        println!("{line}");
    }
    Ok(())
}

/// Runs one command. Returns the lines to print.
pub async fn execute(pool: &PgPool, command: Command) -> anyhow::Result<Vec<String>> {
    match command {
        Command::Issue { operator, label } => {
            let issued = grant_console_access(pool, &Operator::new(operator)?, &label).await?;
            Ok(vec![issued.operator.to_string(), issued.token])
        }
        Command::Revoke { operator } => {
            let operator = Operator::new(operator)?;
            let revoked = withdraw_console_access(pool, &operator).await?;
            Ok(vec![format!(
                "revoked {revoked} credential(s) for {operator}"
            )])
        }
        Command::List => {
            let tokens = PostgresOperatorTokens::new(pool.clone());
            let records = tokens.active_tokens().await?;
            let lines = records.iter().map(|record| {
                let hash = record.token_hash.get(..12).unwrap_or(&record.token_hash);
                format!("{}  {hash}...  {}", record.operator, record.label)
            });
            Ok(lines.collect())
        }
        Command::Log { limit } => {
            let changes = PostgresChangeRecord::new(pool.clone());
            let entries = changes.recent(limit).await?;
            Ok(entries.iter().map(log_line).collect())
        }
    }
}

fn log_line(entry: &ChangeRecord) -> String {
    let value = |value: &Option<String>| value.as_deref().map_or("None".into(), quoted);
    let reason = entry.reason.as_deref().filter(|reason| !reason.is_empty());
    let reason = reason.map(|reason| format!("  ({reason})"));
    format!(
        "{}  {}  [{}]  {}: {} -> {}{}",
        isoformat(entry.recorded_at),
        entry.operator,
        entry.kind.as_str(),
        entry.setting,
        value(&entry.before),
        value(&entry.after),
        reason.unwrap_or_default()
    )
}
