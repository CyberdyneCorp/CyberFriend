//! Creating and adopting a database. Needs `TEST_DATABASE_URL`; each test creates its own database.
#![allow(clippy::unwrap_used)]

use cyberfriend_postgres::{
    connect::connect_options,
    schema::{PYTHON_REVISION, prepare_schema},
};
use sqlx::{ConnectOptions, Executor, PgPool, postgres::PgPoolOptions};

const BASELINE: &str = include_str!("../../migrations/0001_python_release_0037.sql");

/// An empty database called `name`, replacing what an earlier run left.
async fn database(name: &str) -> PgPool {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL names a test server");
    let options = connect_options(&url).unwrap();
    let mut server = options.connect().await.expect("the test server answers");
    for statement in ["DROP DATABASE IF EXISTS", "CREATE DATABASE"] {
        let sql = format!("{statement} cyberfriend_schema_{name}");
        server.execute(sqlx::AssertSqlSafe(sql)).await.unwrap();
    }
    let options = options.database(&format!("cyberfriend_schema_{name}"));
    PgPoolOptions::new()
        .max_connections(3)
        .connect_with(options)
        .await
        .unwrap()
}

/// A database as Alembic leaves it at `revision`, holding one channel.
async fn python_database(name: &str, revision: &str) -> PgPool {
    let pool = database(name).await;
    let mut tx = pool.begin().await.unwrap();
    tx.execute(BASELINE).await.unwrap();
    tx.execute("CREATE TABLE alembic_version (version_num varchar(32) PRIMARY KEY)")
        .await
        .unwrap();
    sqlx::query("INSERT INTO alembic_version VALUES ($1)")
        .bind(revision)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.execute("INSERT INTO channel (id, platform, name) VALUES (7, 'discord', 'general')")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    pool
}

async fn text(pool: &PgPool, sql: &'static str) -> Option<String> {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn an_empty_database_gets_the_full_schema() {
    let pool = database("empty").await;
    prepare_schema(&pool).await.unwrap();
    assert!(
        text(&pool, "SELECT to_regclass('conversation_turn')::text")
            .await
            .is_some()
    );
    prepare_schema(&pool)
        .await
        .expect("a second run changes nothing");
}

#[tokio::test]
async fn the_python_database_is_adopted_with_its_rows() {
    let pool = python_database("adopted", PYTHON_REVISION).await;
    prepare_schema(&pool).await.unwrap();
    assert_eq!(
        text(&pool, "SELECT name FROM channel WHERE id = 7")
            .await
            .unwrap(),
        "general"
    );
    let revision = text(&pool, "SELECT version_num FROM alembic_version").await;
    assert_eq!(revision.as_deref(), Some(PYTHON_REVISION));
    prepare_schema(&pool)
        .await
        .expect("a second run changes nothing");
}

/// The Python release's tests empty every table but `alembic_version`, the ledger included.
#[tokio::test]
async fn an_emptied_ledger_is_adopted_again() {
    let pool = python_database("emptied_ledger", PYTHON_REVISION).await;
    prepare_schema(&pool).await.unwrap();
    pool.execute("TRUNCATE _sqlx_migrations").await.unwrap();
    prepare_schema(&pool).await.unwrap();
    assert_eq!(
        text(&pool, "SELECT name FROM channel WHERE id = 7")
            .await
            .unwrap(),
        "general"
    );
}

#[tokio::test]
async fn an_older_revision_is_refused_without_changes() {
    let pool = python_database("older", "0036").await;
    let error = prepare_schema(&pool)
        .await
        .expect_err("refused")
        .to_string();
    assert!(error.contains("0036") && error.contains("0037"), "{error}");
    assert!(
        text(&pool, "SELECT to_regclass('_sqlx_migrations')::text")
            .await
            .is_none()
    );
}

#[tokio::test]
async fn a_foreign_database_is_refused() {
    let pool = database("foreign").await;
    pool.execute("CREATE TABLE invoices (id int)")
        .await
        .unwrap();
    assert!(prepare_schema(&pool).await.is_err());
}

#[tokio::test]
async fn processes_starting_together_migrate_once() {
    let pool = database("together").await;
    let (first, second) = tokio::join!(prepare_schema(&pool), prepare_schema(&pool));
    first.unwrap();
    second.unwrap();
}
