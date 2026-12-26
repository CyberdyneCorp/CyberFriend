//! Keeps ingest to one replica.
//!
//! Two processes on one bot token both receive every message. Discord reports no error, so the
//! duplication would be silent. A PostgreSQL advisory lock, held by a connection of its own for as
//! long as the process runs, lets one of them through.
//!
//! The lock belongs to the session, so it needs a direct connection or a session pooler. It is gone
//! as soon as the process is, however that ended.
use std::time::Duration;

use anyhow::bail;
use sqlx::{Connection, PgConnection, postgres::PgConnectOptions};

/// "ingest", as bytes. Shared by every release, so that a deploy never runs two.
const LOCK: i64 = 0x69_6e_67_65_73_74;

const RETRY: Duration = Duration::from_secs(5);

/// A server that stopped answering is noticed after this long.
const ANSWER_LIMIT: Duration = Duration::from_secs(10);

/// Has the server notice within a minute that this process vanished without closing its connection.
/// Otherwise the next one could wait hours for the lock.
const NOTICE_A_LOST_PEER: &str = "SELECT set_config('tcp_keepalives_idle', '30', false), \
     set_config('tcp_keepalives_interval', '10', false), \
     set_config('tcp_keepalives_count', '3', false)";

/// The right to ingest, for as long as it is held.
#[derive(Debug)]
pub struct Replica {
    options: PgConnectOptions,
    connection: PgConnection,
    retry: Duration,
}

impl Replica {
    /// Waits until no other ingest process runs, and for the database if it is not up yet.
    pub async fn wait(options: PgConnectOptions) -> Self {
        Self::wait_every(options, RETRY).await
    }

    pub async fn wait_every(options: PgConnectOptions, retry: Duration) -> Self {
        let mut has_said_so = false;
        loop {
            match try_lock(&options).await {
                Ok(Some(connection)) => {
                    return Self {
                        options,
                        connection,
                        retry,
                    };
                }
                Ok(None) if has_said_so => {}
                Ok(None) => {
                    tracing::warn!(
                        hint = "another ingest process is running; this one starts when it stops",
                        "ingest.waiting_for_other_replica"
                    );
                    has_said_so = true;
                }
                Err(error) => tracing::error!(%error, "ingest.replica_lock_unreachable"),
            }
            tokio::time::sleep(retry).await;
        }
    }

    /// Returns only when the right is lost to another process.
    ///
    /// The lock does not survive its connection, so after a database restart it is taken again. If
    /// somebody else was faster, this process must end.
    pub async fn hold(mut self) -> anyhow::Result<()> {
        loop {
            tokio::time::sleep(self.retry).await;
            let ping = tokio::time::timeout(ANSWER_LIMIT, self.connection.ping()).await;
            if matches!(ping, Ok(Ok(()))) {
                continue;
            }
            tracing::warn!("ingest.replica_lock_lost");
            self.connection = self.take_again().await?;
        }
    }

    async fn take_again(&self) -> anyhow::Result<PgConnection> {
        loop {
            match try_lock(&self.options).await {
                Ok(Some(connection)) => return Ok(connection),
                Ok(None) => bail!("another ingest process took over"),
                Err(error) => tracing::error!(%error, "ingest.replica_lock_unreachable"),
            }
            tokio::time::sleep(self.retry).await;
        }
    }
}

/// A connection holding the lock, or `None` while another one does.
async fn try_lock(options: &PgConnectOptions) -> sqlx::Result<Option<PgConnection>> {
    let attempt = async {
        let mut connection = PgConnection::connect_with(options).await?;
        sqlx::query(NOTICE_A_LOST_PEER)
            .execute(&mut connection)
            .await?;
        let is_ours: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(LOCK)
            .fetch_one(&mut connection)
            .await?;
        if is_ours {
            return Ok(Some(connection));
        }
        connection.close().await?;
        Ok(None)
    };
    let timed = tokio::time::timeout(ANSWER_LIMIT, attempt).await;
    timed.unwrap_or(Err(sqlx::Error::PoolTimedOut))
}
