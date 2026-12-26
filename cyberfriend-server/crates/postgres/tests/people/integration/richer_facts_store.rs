//! Several wallets, a home address and a birth date, against a real database.
//!
//! The table's uniqueness is split in two partial indexes and the upserts name each one, so what
//! "saving again" means for each kind is tested against PostgreSQL: a wallet adds, anything else
//! replaces.
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::facts::{FactKind, FactStore, PersonalFact},
};
use cyberfriend_postgres::facts_postgres::PostgresFactStore;

use crate::{
    seeds::{assert_violates_a_constraint, discord},
    support::{TestDatabase, viewer},
};

fn leo() -> PersonRef {
    discord(2001)
}

fn ana() -> PersonRef {
    discord(2002)
}

fn wallet(number: usize) -> String {
    format!("0x{number:040x}")
}

async fn save(store: &PostgresFactStore, person: &PersonRef, kind: FactKind, value: &str) {
    let fact = PersonalFact::new(kind, value).unwrap();
    assert!(store.set_fact(person, &fact).await.unwrap());
}

async fn values(store: &PostgresFactStore, person: &PersonRef, kind: FactKind) -> Vec<String> {
    let facts = store.facts_of(&viewer(person, &[1])).await.unwrap();
    facts.values(kind)
}

#[tokio::test]
async fn saving_a_second_wallet_adds_it() {
    let db = TestDatabase::new().await;
    let store = PostgresFactStore::new(db.pool());
    // Idempotent: the same address again is still one row.
    for number in [1, 2, 1] {
        save(&store, &leo(), FactKind::EthWallet, &wallet(number)).await;
    }
    let read = values(&store, &leo(), FactKind::EthWallet).await;
    assert_eq!(read, [wallet(2), wallet(1)]);
    let rows: Vec<String> = db
        .values("SELECT value FROM person_fact WHERE kind = 'eth_wallet' ORDER BY id")
        .await;
    assert_eq!(rows, [wallet(1), wallet(2)]);
}

#[tokio::test]
async fn every_other_kind_is_still_replaced() {
    let db = TestDatabase::new().await;
    let store = PostgresFactStore::new(db.pool());
    save(&store, &leo(), FactKind::HomeAddress, "Vargem Grande").await;
    save(&store, &leo(), FactKind::HomeAddress, "Rio de Janeiro").await;
    save(&store, &leo(), FactKind::BirthDate, "21/06/1981").await;
    let address = values(&store, &leo(), FactKind::HomeAddress).await;
    assert_eq!(address, ["Rio de Janeiro"]);
    let born = values(&store, &leo(), FactKind::BirthDate).await;
    assert_eq!(born, ["1981-06-21"]);
}

#[tokio::test]
async fn the_table_refuses_a_second_row_of_a_single_kind() {
    let db = TestDatabase::new().await;
    let store = PostgresFactStore::new(db.pool());
    save(&store, &leo(), FactKind::Email, "leo@example.com").await;
    let sql = "INSERT INTO person_fact (person_id, kind, value) \
               SELECT person_id, 'email', 'x@y.z' FROM person_fact";
    assert_violates_a_constraint(&db, sql).await;
}

#[tokio::test]
async fn forgetting_one_wallet_keeps_the_others() {
    let db = TestDatabase::new().await;
    let store = PostgresFactStore::new(db.pool());
    for number in 1..=3 {
        save(&store, &leo(), FactKind::EthWallet, &wallet(number)).await;
    }
    save(&store, &ana(), FactKind::EthWallet, &wallet(2)).await;
    // Named in any case: the stored form is lowercase.
    let shouted = format!("0x{}", wallet(2)[2..].to_uppercase());
    let named = PersonalFact::new(FactKind::EthWallet, &shouted).unwrap();
    let forgotten = store
        .forget_fact(&leo(), FactKind::EthWallet, Some(named.value()))
        .await;
    assert!(forgotten.unwrap());
    let left = values(&store, &leo(), FactKind::EthWallet).await;
    assert_eq!(left, [wallet(1), wallet(3)]);
    // The same address saved by somebody else is theirs, and stays.
    let theirs = values(&store, &ana(), FactKind::EthWallet).await;
    assert_eq!(theirs, [wallet(2)]);
}

#[tokio::test]
async fn forgetting_the_wallet_kind_forgets_every_wallet() {
    let db = TestDatabase::new().await;
    let store = PostgresFactStore::new(db.pool());
    for number in 1..=3 {
        save(&store, &leo(), FactKind::EthWallet, &wallet(number)).await;
    }
    save(&store, &leo(), FactKind::Phone, "+5521980703795").await;
    let forgotten = store.forget_fact(&leo(), FactKind::EthWallet, None).await;
    assert!(forgotten.unwrap());
    assert!(values(&store, &leo(), FactKind::EthWallet).await.is_empty());
    let phone = values(&store, &leo(), FactKind::Phone).await;
    assert_eq!(phone, ["+5521980703795"]);
}
