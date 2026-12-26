//! People, channels and messages, as ingest would leave them.
use chrono::{DateTime, TimeZone, Utc};
use cyberfriend_core::app::optout::OptOutRegistry;
use cyberfriend_core::domain::identity::PersonRef;
use cyberfriend_postgres::retention_sql::PostgresRetentionStore;
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, postgres::PgPoolOptions};

use crate::support::TestDatabase;

/// An hour of September 2026, UTC.
pub fn september(day: u32, hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, day, hour, 0, 0).unwrap()
}

pub fn discord(user_id: i64) -> PersonRef {
    PersonRef::new("discord", user_id)
}

/// What a store is given in place of a code or an email: bytes that depend on all of `parts`.
pub fn digest(parts: &[&str]) -> Vec<u8> {
    Sha256::digest(parts.join("\n")).to_vec()
}

pub async fn seed_person(db: &TestDatabase, person: &PersonRef, name: &str) -> i64 {
    let id: i64 = db
        .value(format!(
            "INSERT INTO person (display_name) VALUES ('{name}') RETURNING id"
        ))
        .await;
    db.run(format!(
        "INSERT INTO person_platform_id (platform, platform_user_id, person_id) \
         VALUES ('{}', {}, {id})",
        person.platform, person.platform_user_id
    ))
    .await;
    id
}

pub async fn person_id(db: &TestDatabase, person: &PersonRef) -> i64 {
    db.value(format!(
        "SELECT person_id FROM person_platform_id \
         WHERE platform = '{}' AND platform_user_id = {}",
        person.platform, person.platform_user_id
    ))
    .await
}

/// Records the opt-out, creating the person if unseen. What it deletes from the stores under test
/// hangs off the record.
pub async fn opt_out(db: &TestDatabase, person: &PersonRef) {
    let store = PostgresRetentionStore::new(db.pool());
    store.record_opt_out(person, "test").await.unwrap();
}

/// What erasure calls, without an opt-out row.
pub async fn purge(db: &TestDatabase, person: &PersonRef) {
    let id = person_id(db, person).await;
    db.run(format!("SELECT purge_person_derived({id})")).await;
}

pub async fn delete_person(db: &TestDatabase, person: &PersonRef) {
    let id = person_id(db, person).await;
    db.run(format!(
        "DELETE FROM person_platform_id WHERE person_id = {id}; DELETE FROM person WHERE id = {id}"
    ))
    .await;
}

pub async fn seed_message(db: &TestDatabase, id: i64, channel: i64, author: i64, content: &str) {
    db.run(format!(
        "INSERT INTO channel (id, platform, name) VALUES ({channel}, 'discord', 'general') \
         ON CONFLICT DO NOTHING; \
         INSERT INTO message (id, channel_id, author_person_id, content, created_at) \
         VALUES ({id}, {channel}, {author}, '{content}', '2026-09-10 09:00Z')"
    ))
    .await;
}

/// The message of the database error that refuses `sql`.
pub async fn refusal(db: &TestDatabase, sql: &str) -> String {
    let error = sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(&**db)
        .await
        .expect_err(sql);
    let error = error.as_database_error().expect("the database refused it");
    error.message().to_owned()
}

/// Asserts that a constraint, and not a mistake in the statement, refuses `sql`.
pub async fn assert_violates_a_constraint(db: &TestDatabase, sql: &str) {
    let error = sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(&**db)
        .await
        .expect_err(sql);
    let code = error.as_database_error().and_then(|e| e.code()).unwrap();
    assert!(code.starts_with("23"), "{error}: {sql}");
}

/// A pool with room for `connections` at once, for tests about concurrent writers.
pub async fn wider_pool(db: &TestDatabase, connections: u32) -> sqlx::PgPool {
    PgPoolOptions::new()
        .max_connections(connections)
        .connect_with(db.connect_options().as_ref().clone())
        .await
        .unwrap()
}
