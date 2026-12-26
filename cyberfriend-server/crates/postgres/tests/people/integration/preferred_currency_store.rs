//! The preferred currency against a real database: one row per person, like the language.
use cyberfriend_core::ports::facts::{FactKind, FactStore, PersonalFact};
use cyberfriend_postgres::facts_postgres::PostgresFactStore;

use crate::{
    seeds::discord,
    support::{TestDatabase, viewer},
};

#[tokio::test]
async fn the_currency_is_stored_as_its_code_and_replaced() {
    let db = TestDatabase::new().await;
    let store = PostgresFactStore::new(db.pool());
    let leo = discord(2101);
    let currency = FactKind::PreferredCurrency;
    for named in ["reais", "euros"] {
        let fact = PersonalFact::new(currency, named).unwrap();
        assert!(store.set_fact(&leo, &fact).await.unwrap());
    }
    let facts = store.facts_of(&viewer(&leo, &[1])).await.unwrap();
    assert_eq!(facts.values(currency), ["EUR"]);
    assert!(store.forget_fact(&leo, currency, None).await.unwrap());
    let facts = store.facts_of(&viewer(&leo, &[1])).await.unwrap();
    assert_eq!(facts.get(currency), None);
}
