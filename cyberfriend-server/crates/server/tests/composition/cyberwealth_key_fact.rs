//! The CyberWealth key, listed among the personal facts by the composed ask service.
use std::sync::Arc;

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        clock::fixed_clock,
        facts::PersonalFactsService,
        personal_keys::{PersonalKeyStore, PersonalKeys},
    },
    domain::identity::PersonRef,
    ports::privacy::HeldKey,
    testing::{Shared, fact_store::FakeFactStore},
};
use cyberfriend_server::composition::{AskParts, build_ask_service, build_personal_keys};

use crate::support::{
    Answers, LEAD, ask, capture_logs, logged, no_database, now, readers, settings,
};

/// One person's sealed key, which cannot be opened: showing one must not try.
#[derive(Default)]
struct Sealed(Shared<Option<HeldKey>>);

#[async_trait]
impl PersonalKeyStore for Sealed {
    async fn save(&self, _: &PersonRef, _: &str, _: &str) -> anyhow::Result<Option<HeldKey>> {
        Ok(None)
    }

    async fn key_for(&self, _: &PersonRef, _: &str) -> anyhow::Result<Option<String>> {
        panic!("the plaintext key was read to answer a fact request")
    }

    async fn held(&self, _: &PersonRef, _: &str) -> anyhow::Result<Option<HeldKey>> {
        Ok(self.0.get())
    }

    async fn forget(&self, _: &PersonRef, _: Option<&str>) -> anyhow::Result<u64> {
        Ok(u64::from(self.0.lock().take().is_some()))
    }
}

async fn facts_shown(keys: Option<PersonalKeys>) -> String {
    let parts = AskParts {
        facts: Some(Arc::new(PersonalFactsService::new(Arc::new(
            FakeFactStore::default(),
        )))),
        personal_keys: keys.map(Arc::new),
        ..AskParts::default()
    };
    let asks = build_ask_service(readers(), Answers::saying("ok"), parts, fixed_clock(now()));
    ask(&asks, LEAD, "what do you know about me?", None)
        .await
        .text
}

#[tokio::test]
async fn the_built_bot_lists_the_key() {
    let held = HeldKey {
        service: "cyberwealth".into(),
        last4: "Nd4k".into(),
        connected_at: now(),
    };
    let keys = PersonalKeys::new(Arc::new(Sealed(Shared::new(Some(held)))));
    let shown = facts_shown(Some(keys)).await;
    assert!(shown.contains("CyberWealth key: `…Nd4k`"), "{shown}");
}

#[tokio::test]
async fn a_composed_ask_service_holds_no_key_until_one_is_attached() {
    let shown = facts_shown(None).await;
    assert!(!shown.contains("CyberWealth"), "{shown}");
}

/// Without the key they are sealed under there is nowhere to keep one. A wrong one switches the
/// feature off, loudly and without being repeated.
#[tokio::test]
async fn personal_keys_exist_only_where_they_can_be_sealed() {
    let pool = no_database();
    assert!(build_personal_keys(&settings(&[]), &pool).is_none());
    let sealing = [(
        "PERSONAL_SECRETS_KEY",
        "MDEyMzQ1Njc4OTAxMjM0NTY3ODkwMTIzNDU2Nzg5MDE=",
    )];
    assert!(build_personal_keys(&settings(&sealing), &pool).is_some());
    capture_logs();
    let wrong = [("PERSONAL_SECRETS_KEY", "zzz-too-short")];
    assert!(build_personal_keys(&settings(&wrong), &pool).is_none());
    let log = logged();
    assert!(
        log.contains("PERSONAL_SECRETS_KEY") && log.contains("ERROR"),
        "{log}"
    );
    assert!(!log.contains("zzz-too-short"), "{log}");
}
