//! Creating the schema, or adopting the one of the Python release.
use sqlx::{PgConnection, PgPool, migrate::Migrator};

pub static MIGRATOR: Migrator = sqlx::migrate!();

/// Migration that equals the schema of [`PYTHON_REVISION`].
const BASELINE: i64 = 1;
/// The last Alembic revision of the Python release.
pub const PYTHON_REVISION: &str = "0037";
/// Held while deciding what to do. Different from the lock sqlx takes to migrate.
const SETUP_LOCK: i64 = 0x6379_6265_7266;

#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    #[error(
        "the database is at revision {0} of the Python release, but {PYTHON_REVISION} is \
         required: run the last Python release's migrate step once to upgrade it"
    )]
    UnsupportedRevision(String),
    #[error("the database has tables but was not created by CyberFriend")]
    UnknownDatabase,
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Empty,
    /// Created by the Python release and never migrated by this one.
    Python,
    Current,
}

/// Brings the database to the current schema without touching existing rows.
///
/// Fails before any change when the database is neither empty nor at a supported revision.
pub async fn prepare_schema(pool: &PgPool) -> anyhow::Result<()> {
    let mut connection = pool.acquire().await?;
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(SETUP_LOCK)
        .execute(&mut *connection)
        .await?;
    let result = migrate(pool, &mut connection).await;
    // Closed rather than unlocked, so the lock is released even when the connection is broken.
    connection.close().await?;
    result
}

async fn migrate(pool: &PgPool, connection: &mut PgConnection) -> anyhow::Result<()> {
    if inspect(connection).await? == State::Python {
        tracing::info!(
            revision = PYTHON_REVISION,
            "migrate.adopting_python_database"
        );
        MIGRATOR.skip(pool, Some(BASELINE)).await?;
    }
    MIGRATOR.run(pool).await?;
    Ok(())
}

async fn inspect(connection: &mut PgConnection) -> anyhow::Result<State> {
    let adopted = baseline_recorded(connection).await?;
    if table_exists(connection, "alembic_version").await? {
        let revision: Option<String> =
            sqlx::query_scalar("SELECT version_num FROM alembic_version")
                .fetch_optional(&mut *connection)
                .await?;
        if revision.as_deref() != Some(PYTHON_REVISION) {
            let found = revision.unwrap_or_else(|| "(none)".to_owned());
            return Err(SchemaError::UnsupportedRevision(found).into());
        }
        return Ok(if adopted {
            State::Current
        } else {
            State::Python
        });
    }
    if adopted {
        return Ok(State::Current);
    }
    let has_tables: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM pg_tables WHERE schemaname = current_schema() \
         AND tablename <> '_sqlx_migrations')",
    )
    .fetch_one(connection)
    .await?;
    if has_tables {
        Err(SchemaError::UnknownDatabase.into())
    } else {
        Ok(State::Empty)
    }
}

/// Whether the ledger holds the baseline. Its table alone says nothing: the Python release's tests
/// empty every table but `alembic_version`, and an interrupted first run can leave it empty.
async fn baseline_recorded(connection: &mut PgConnection) -> anyhow::Result<bool> {
    if !table_exists(connection, "_sqlx_migrations").await? {
        return Ok(false);
    }
    let query = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM _sqlx_migrations WHERE version = $1 AND success)",
    );
    Ok(query.bind(BASELINE).fetch_one(connection).await?)
}

async fn table_exists(connection: &mut PgConnection, name: &str) -> anyhow::Result<bool> {
    let query = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL").bind(name);
    Ok(query.fetch_one(connection).await?)
}
