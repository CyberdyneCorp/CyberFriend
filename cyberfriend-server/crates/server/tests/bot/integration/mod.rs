//! The bot as it runs, over a real database: `TEST_DATABASE_URL` names one that may be created in.
use cyberfriend_server::composition::Edges;

use self::database::{Embeddings, TestDatabase, unit};
use crate::support::{GENERAL, LEAD, LEADERSHIP, STAFF, edges_on, person};

mod answering;
mod commands;
/// The database of the store tests.
#[allow(dead_code)]
#[path = "../../../../postgres/tests/integration/support.rs"]
pub mod database;
mod sweeping;

/// Edges over `db`, where every text has the same meaning. Their clock stands at `support::now()`,
/// months before the one on the wall.
fn edges_over(db: &TestDatabase) -> Edges {
    Edges {
        embeddings: std::sync::Arc::new(Embeddings(|_: &str| Ok(unit(0)))),
        ..edges_on(db.pool())
    }
}

/// A database that knows the channels, and the lead and a member of the staff.
async fn seeded() -> TestDatabase {
    let db = TestDatabase::new().await;
    for id in [GENERAL, LEADERSHIP] {
        db.channel(id).await;
    }
    db.person(&person(LEAD), "Ana").await;
    db.person(&person(STAFF), "Leo").await;
    db
}

/// The row of a person in SQL.
fn row_of(who: i64) -> String {
    format!("(SELECT person_id FROM person_platform_id WHERE platform_user_id = {who})")
}

/// The lead said `text` in `place`, an hour ago, and it is found by its meaning.
async fn said(db: &TestDatabase, id: i64, place: i64, text: &str) {
    let ana = row_of(LEAD);
    let vector = cyberfriend_postgres::sql::vector_literal(&unit(0));
    let at = "'2026-03-01T11:00:00Z'";
    db.run(format!(
        "INSERT INTO message (id, channel_id, author_person_id, content, created_at) \
         VALUES ({id}, {place}, {ana}, '{text}', {at}); \
         WITH formed AS (INSERT INTO conversation_window \
             (channel_id, text, starts_at, ends_at, search_tsv, embedding) \
             VALUES ({place}, 'Ana: {text}', {at}, {at}, to_tsvector('english', '{text}'), \
                     CAST('{vector}' AS vector)) RETURNING id) \
         INSERT INTO conversation_window_message (window_id, message_id, position) \
         SELECT id, {id}, 0 FROM formed"
    ))
    .await;
}

/// The lead asked the member of the staff for something, in message `id`.
async fn asked(db: &TestDatabase, id: i64) {
    said(db, id, GENERAL, "can you review the migration?").await;
    let leo = row_of(STAFF);
    db.run(format!(
        "INSERT INTO ask (ask_key, source_message_id, channel_id, requester_person_id, \
         addressee_kind, addressee_person_id, kind, text, confidence, asked_at) \
         SELECT 'ask-{id}', id, channel_id, author_person_id, 'person', {leo}, 'request', \
         'review the migration', 0.9, created_at FROM message WHERE id = {id}"
    ))
    .await;
}
