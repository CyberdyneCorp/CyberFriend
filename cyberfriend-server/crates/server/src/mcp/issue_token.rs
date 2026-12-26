//! The operator's command for the mapping from a token to a person.
//!
//! `issue` and `rotate` print the credential once. It is stored only as a hash, so a lost token is
//! rotated, never recovered, and `rotate` touches nobody else's credential, which is what makes
//! rotating one routine enough to happen.
use std::io::Write;

use clap::Subcommand;
use cyberfriend_core::{app::tokens::TokenStore, domain::identity::PersonRef};

use super::auth::{PLATFORM, PostgresTokenStore};
use crate::{composition::connect, config::Settings};

#[derive(Clone, Debug, PartialEq, Eq, Subcommand)]
pub enum TokenCommand {
    /// Mint an additional token for one person
    Issue {
        /// Discord user id
        #[arg(allow_negative_numbers = true)]
        user_id: i64,
        /// Where this token lives
        #[arg(long, default_value = "")]
        label: String,
    },
    /// Replace every token of one person with a new one
    Rotate {
        /// Discord user id
        #[arg(allow_negative_numbers = true)]
        user_id: i64,
        /// Where this token lives
        #[arg(long, default_value = "")]
        label: String,
    },
    /// Revoke every token of one person
    Revoke {
        /// Discord user id
        #[arg(allow_negative_numbers = true)]
        user_id: i64,
    },
    /// List the live tokens: hashes and labels, never a credential
    List,
}

pub async fn run(command: TokenCommand) -> anyhow::Result<()> {
    let settings = Settings::from_env()?;
    let pool = connect(&settings)?;
    let store = PostgresTokenStore::new(pool.clone());
    let done = execute(&store, command, &mut std::io::stdout()).await;
    pool.close().await;
    done
}

/// Runs one command and writes what the operator is to read to `out`.
pub async fn execute(
    store: &dyn TokenStore,
    command: TokenCommand,
    out: &mut (dyn Write + Send),
) -> anyhow::Result<()> {
    let issued = match command {
        TokenCommand::List => {
            for record in store.active_tokens().await? {
                let hash: String = record.token_hash.chars().take(12).collect();
                writeln!(out, "{}  {hash}...  {}", record.person, record.label)?;
            }
            return Ok(());
        }
        TokenCommand::Revoke { user_id } => {
            let person = PersonRef::new(PLATFORM, user_id);
            let revoked = store.revoke(&person).await?;
            writeln!(out, "revoked {revoked} token(s) for {person}")?;
            return Ok(());
        }
        TokenCommand::Issue { user_id, label } => {
            store
                .issue(&PersonRef::new(PLATFORM, user_id), &label)
                .await?
        }
        TokenCommand::Rotate { user_id, label } => {
            store
                .rotate(&PersonRef::new(PLATFORM, user_id), &label)
                .await?
        }
    };
    // Shown this once. Nothing stores it.
    writeln!(out, "{}\n{}", issued.person, issued.token)?;
    Ok(())
}
