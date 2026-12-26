//! Applies database migrations, then exits.
//!
//! A one-shot service the long-running ones wait on, so the schema is in place before anything
//! queries it. Reads `DATABASE_URL` directly rather than through the settings: a first deploy
//! without a bot token must still be able to migrate.
use std::time::Duration;

use cyberfriend_postgres::{connect::connect_options, schema::prepare_schema};
use sqlx::{PgPool, postgres::PgPoolOptions};

const CONNECT_ATTEMPTS: u32 = 30;
const CONNECT_DELAY: Duration = Duration::from_secs(2);

pub async fn run() -> anyhow::Result<()> {
    let url = std::env::var("DATABASE_URL").unwrap_or_default();
    anyhow::ensure!(
        !url.trim().is_empty(),
        "DATABASE_URL is not set; nothing to migrate against"
    );
    let pool = PgPoolOptions::new()
        .max_connections(3)
        .connect_lazy_with(connect_options(&url)?);
    wait_for_database(&pool, CONNECT_ATTEMPTS, CONNECT_DELAY).await?;
    tracing::info!("migrate.upgrading");
    prepare_schema(&pool).await?;
    tracing::info!("migrate.complete");
    Ok(())
}

/// Blocks until PostgreSQL answers. The database is a separate resource, not a compose service, so
/// a deploy that restarts both routinely starts this first.
async fn wait_for_database(pool: &PgPool, attempts: u32, delay: Duration) -> anyhow::Result<()> {
    let mut attempt = 1;
    while let Err(error) = sqlx::query("SELECT 1").execute(pool).await {
        if attempt >= attempts {
            tracing::error!(attempt, "migrate.database_unreachable");
            return Err(error.into());
        }
        attempt += 1;
        tokio::time::sleep(delay).await;
    }
    tracing::info!(attempt, "migrate.database_reachable");
    Ok(())
}
