//! A database per test, and the seeds the store tests share.
//!
//! Each test gets a copy of a migrated template, so tests run in parallel without seeing each
//! other's rows. The copy is dropped with its [`TestDatabase`], also when the test fails.
use std::{
    ops::Deref,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::optout::{OptOutService, PersonPurge},
    domain::identity::{ChannelRef, PersonRef, Viewer},
    ports::sources::EmbeddingClient,
};
use cyberfriend_postgres::{
    connect::connect_options,
    retention_sql::PostgresRetentionStore,
    schema::{MIGRATOR, prepare_schema},
    sql,
};
use sqlx::{
    AssertSqlSafe, ConnectOptions, Connection, PgConnection, PgPool, Postgres, Row,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use tokio::sync::OnceCell;

/// Enough for a test that runs two operations at once and looks at the result.
const CONNECTIONS: u32 = 4;

/// Somebody who may read these Discord channels.
pub fn viewer(person: &PersonRef, channel_ids: &[i64]) -> Viewer {
    let channels = channel_ids.iter();
    Viewer {
        person: person.clone(),
        visible_channels: channels.map(|&id| ChannelRef::new("discord", id)).collect(),
    }
}

/// A fixed moment, from RFC 3339.
pub fn moment(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

/// The dimensions of a stored vector.
pub const DIMENSIONS: usize = 1536;

/// An embedding client that is a function of the text.
pub struct Embeddings<F>(pub F);

#[async_trait]
impl<F> EmbeddingClient for Embeddings<F>
where
    F: Fn(&str) -> anyhow::Result<Vec<f32>> + Send + Sync,
{
    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        texts.iter().map(|text| self.0(text)).collect()
    }

    fn dimensions(&self) -> usize {
        DIMENSIONS
    }
}

/// The unit vector of one axis.
pub fn unit(axis: usize) -> Vec<f32> {
    let mut vector = vec![0.0; DIMENSIONS];
    vector[axis] = 1.0;
    vector
}

/// What an endpoint that is down answers.
pub fn unavailable(_text: &str) -> anyhow::Result<Vec<f32>> {
    anyhow::bail!("embedding endpoint unavailable")
}

/// A window as the ranked statements return it.
#[derive(sqlx::FromRow)]
pub struct Found {
    pub channel_id: i64,
    pub text: String,
    pub ends_at: DateTime<Utc>,
}

pub fn texts(found: &[Found]) -> Vec<&str> {
    found.iter().map(|window| window.text.as_str()).collect()
}

/// Dereferences to its pool.
pub struct TestDatabase {
    pool: PgPool,
    server: PgConnectOptions,
    name: String,
}

impl Deref for TestDatabase {
    type Target = PgPool;

    fn deref(&self) -> &PgPool {
        &self.pool
    }
}

impl TestDatabase {
    /// A database with the current schema and no rows.
    pub async fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        static TEMPLATE: OnceCell<String> = OnceCell::const_new();

        let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL names a database");
        let server = connect_options(&url).unwrap();
        let template = TEMPLATE.get_or_init(|| template(&server)).await;
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            "{}_test_{}_{number}",
            server.get_database().unwrap(),
            std::process::id()
        );
        let mut connection = server.connect().await.expect("the test server answers");
        // Left behind only by a killed run that had the same process id.
        command(&mut connection, format!("DROP DATABASE IF EXISTS {name}")).await;
        command(
            &mut connection,
            format!("CREATE DATABASE {name} TEMPLATE {template}"),
        )
        .await;
        connection.close().await.unwrap();
        let pool = PgPoolOptions::new()
            .max_connections(CONNECTIONS)
            .connect_lazy_with(server.clone().database(&name));
        Self { pool, server, name }
    }

    /// A clone of the pool, as the stores take it.
    pub fn pool(&self) -> PgPool {
        self.pool.clone()
    }

    /// Runs one or more statements without parameters.
    pub async fn run(&self, sql: impl Into<String>) {
        sqlx::raw_sql(AssertSqlSafe(sql.into()))
            .execute(&self.pool)
            .await
            .unwrap();
    }

    /// The first column of the only row.
    pub async fn value<T>(&self, sql: impl Into<String>) -> T
    where
        T: for<'r> sqlx::Decode<'r, Postgres> + sqlx::Type<Postgres>,
    {
        let row = sqlx::query(AssertSqlSafe(sql.into()))
            .fetch_one(&self.pool)
            .await
            .unwrap();
        row.get(0)
    }

    /// The first column of every row.
    pub async fn values<T>(&self, sql: impl Into<String>) -> Vec<T>
    where
        T: for<'r> sqlx::Decode<'r, Postgres> + sqlx::Type<Postgres>,
    {
        let rows = sqlx::query(AssertSqlSafe(sql.into()))
            .fetch_all(&self.pool)
            .await
            .unwrap();
        rows.iter().map(|row| row.get(0)).collect()
    }

    /// A channel in indexing scope.
    pub async fn channel(&self, id: i64) {
        self.run(format!(
            "INSERT INTO channel (id, platform, name, is_indexed) \
             VALUES ({id}, 'discord', 'channel-{id}', TRUE) ON CONFLICT DO NOTHING"
        ))
        .await;
    }

    /// A person with one platform account; returns the row id.
    pub async fn person(&self, person: &PersonRef, name: &str) -> i64 {
        let mut tx = self.pool.begin().await.unwrap();
        let id: i64 =
            sqlx::query_scalar("INSERT INTO person (display_name) VALUES ($1) RETURNING id")
                .bind(name)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        sqlx::query(
            "INSERT INTO person_platform_id (platform, platform_user_id, person_id) \
             VALUES ($1, $2, $3)",
        )
        .bind(&person.platform)
        .bind(person.platform_user_id)
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        id
    }

    /// What the lexical statement returns to a viewer of these channels.
    pub async fn lexical(
        &self,
        text: &str,
        channel_ids: &[i64],
        since: Option<DateTime<Utc>>,
        limit: i64,
    ) -> Vec<Found> {
        sqlx::query_as(sql::LEXICAL_SEARCH)
            .bind(text)
            .bind(channel_ids)
            .bind(since)
            .bind(None::<DateTime<Utc>>)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }

    /// What the vector statement returns to a viewer of these channels.
    pub async fn nearest(&self, vector: &[f32], channel_ids: &[i64], limit: i64) -> Vec<Found> {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query(sql::SESSION_SETUP)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query_as(sql::VECTOR_SEARCH)
            .bind(sql::vector_literal(vector))
            .bind(channel_ids)
            .bind(None::<DateTime<Utc>>)
            .bind(None::<DateTime<Utc>>)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await
            .unwrap()
    }

    /// Opts a person out of the conversation corpus.
    pub async fn opt_out(&self, person: &PersonRef) -> PersonPurge {
        let registry = Arc::new(PostgresRetentionStore::new(self.pool()));
        let service = OptOutService::new(registry, None, None);
        service.opt_out(person, "").await.unwrap().corpus
    }

    /// How many rows `source` has: a table, optionally followed by a WHERE clause.
    pub async fn count(&self, source: &str) -> i64 {
        self.value(format!("SELECT count(*) FROM {source}")).await
    }
}

impl Drop for TestDatabase {
    fn drop(&mut self) {
        let server = self.server.clone();
        let sql = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name);
        // On its own thread and runtime: the runtime of the test cannot be waited on from here.
        let dropping = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(async {
                let mut connection = server.connect().await?;
                sqlx::raw_sql(AssertSqlSafe(sql))
                    .execute(&mut connection)
                    .await?;
                connection.close().await?;
                anyhow::Ok(())
            })
        });
        if !matches!(dropping.join(), Ok(Ok(()))) {
            eprintln!("the test database {} was not dropped", self.name);
        }
    }
}

async fn command(connection: &mut PgConnection, sql: String) {
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(connection)
        .await
        .unwrap();
}

/// The name of a migrated database without rows, created once per version of the migrations.
///
/// Migrated under another name first, so an interrupted run leaves no half-migrated template.
async fn template(server: &PgConnectOptions) -> String {
    let base = server.get_database().unwrap();
    let mut version = 0_u32;
    for byte in MIGRATOR.iter().flat_map(|m| m.checksum.iter()) {
        version = version.wrapping_mul(31).wrapping_add(u32::from(*byte));
    }
    let name = format!("{base}_template_{version:08x}");
    let mut connection = server.connect().await.expect("the test server answers");
    // Test binaries may start together. Released when the connection closes.
    command(
        &mut connection,
        "SELECT pg_advisory_lock(hashtext('cyberfriend test template'))".to_owned(),
    )
    .await;
    let ready: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1)")
            .bind(&name)
            .fetch_one(&mut connection)
            .await
            .unwrap();
    if !ready {
        let building = format!("{name}_new");
        let drop = format!("DROP DATABASE IF EXISTS {building} WITH (FORCE)");
        command(&mut connection, drop).await;
        command(&mut connection, format!("CREATE DATABASE {building}")).await;
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(server.clone().database(&building))
            .await
            .unwrap();
        prepare_schema(&pool).await.unwrap();
        pool.close().await;
        let rename = format!("ALTER DATABASE {building} RENAME TO {name}");
        command(&mut connection, rename).await;
    }
    connection.close().await.unwrap();
    name
}

impl TestDatabase {
    /// Waits until a statement of this database waits for a lock.
    pub async fn until_blocked(&self) {
        let waiting = "pg_stat_activity WHERE datname = current_database() \
             AND wait_event_type = 'Lock'";
        for _ in 0..1000 {
            if self.count(waiting).await > 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("nothing waits for a lock");
    }
}
