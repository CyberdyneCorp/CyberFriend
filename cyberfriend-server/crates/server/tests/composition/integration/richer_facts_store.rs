//! How many wallets one person may keep.
use cyberfriend_core::{
    app::facts::FactResult,
    ports::facts::{FactKind, FactRejection, MAX_WALLETS_PER_KIND},
};
use cyberfriend_server::composition::build_personal_facts;

use super::support::{ALICE, TestDatabase, viewer};
use crate::support::GENERAL;

#[tokio::test]
async fn the_cap_refuses_a_sixth_wallet_but_not_a_repeat() {
    let db = TestDatabase::new().await;
    let service = build_personal_facts(&db);
    let alice = viewer(ALICE, &[GENERAL]);
    let save = async |number: usize| {
        let wallet = format!("0x{number:040x}");
        service
            .remember(&alice, FactKind::EthWallet, &wallet)
            .await
            .unwrap()
    };
    for number in 1..=MAX_WALLETS_PER_KIND {
        assert!(matches!(save(number).await, FactResult::Stored(_)));
    }
    let FactResult::Rejected(refused) = save(MAX_WALLETS_PER_KIND + 1).await else {
        panic!("a sixth was kept")
    };
    assert_eq!(refused.reason, FactRejection::TooMany);
    assert!(matches!(save(1).await, FactResult::Stored(_)));
    let kept = db.count("person_fact WHERE kind = 'eth_wallet'").await;
    assert_eq!(kept, MAX_WALLETS_PER_KIND as i64);
}
