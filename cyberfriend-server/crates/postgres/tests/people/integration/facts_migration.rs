//! What the schema promises about facts whoever writes them: opting out and deleting a person reach
//! them through the database and not through a caller. `facts_store` tests the same through the store.
use crate::{
    seeds::{discord, opt_out, person_id, seed_person},
    support::TestDatabase,
};

/// Writes a fact past the guard, as a row from before the opt-out that no purge reached.
async fn leave_a_fact(db: &TestDatabase, person: i64) {
    db.run(format!(
        "SET session_replication_role = replica; \
         INSERT INTO person_fact (person_id, kind, value) \
         VALUES ({person}, 'preferred_name', 'Leo'); \
         SET session_replication_role = DEFAULT"
    ))
    .await;
}

/// Both halves of both triggers: `facts_store` sees the inserts, and an update is a write too.
#[tokio::test]
async fn facts_are_guarded_and_purged_by_the_opt_out() {
    let db = TestDatabase::new().await;
    let alice = discord(1001);
    let id = seed_person(&db, &alice, "Alice").await;
    let write = format!(
        "INSERT INTO person_fact (person_id, kind, value) VALUES ({id}, 'preferred_name', 'Leo')"
    );
    db.run(&*write).await;
    assert_eq!(db.count("person_fact").await, 1);
    opt_out(&db, &alice).await;
    assert_eq!(db.count("person_fact").await, 0, "purged");
    // Dropped, not refused: an error would end whatever else the statement does.
    db.run(&*write).await;
    assert_eq!(db.count("person_fact").await, 0, "guarded");

    assert_eq!(person_id(&db, &alice).await, id);
    leave_a_fact(&db, id).await;
    db.run("UPDATE person_fact SET value = 'Changed'").await;
    let value: String = db.value("SELECT value FROM person_fact").await;
    assert_eq!(value, "Leo", "an update is guarded");
    db.run("UPDATE person_opt_out SET reason = 'asked again'")
        .await;
    assert_eq!(db.count("person_fact").await, 0, "an update purges");
}

/// A change of the guard of conversation memory must not take the guard of facts with it.
#[tokio::test]
async fn the_guard_does_not_share_a_function_with_memory() {
    let db = TestDatabase::new().await;
    let guards = async |table: &str| -> Vec<String> {
        db.values(format!(
            "SELECT DISTINCT tgfoid::regproc::text FROM pg_trigger \
             WHERE tgrelid = '{table}'::regclass AND NOT tgisinternal \
               AND tgname LIKE '%_opt_out'"
        ))
        .await
    };
    let of_facts = guards("person_fact").await;
    assert_eq!(of_facts.len(), 1, "{of_facts:?}");
    for table in ["conversation_turn", "conversation_summary"] {
        let of_memory = guards(table).await;
        assert_eq!(of_memory.len(), 1, "{of_memory:?}");
        assert_ne!(of_facts, of_memory, "{table}");
    }
}
