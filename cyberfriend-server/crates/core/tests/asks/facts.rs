//! Personal facts: whose facts are written, and where they may appear.
//!
//! What a fact may contain is tested with the port. These pin down that every write lands on the
//! asker, and that an email never survives into a channel view.
use std::{collections::BTreeSet, sync::Arc};

use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        facts::{FactResult, PersonalFactsService, visible_facts},
        memory::ConversationMemory,
    },
    domain::identity::PersonRef,
    ports::{
        facts::{
            FactKind, FactRejection, InvalidFact, MAX_WALLETS_PER_KIND, PersonFactEraser,
            PersonalFact, PersonalFacts, StoredFact,
        },
        memory::{ConversationLocation, MemoryStore},
    },
    testing::{
        builders::{alice, bob, open_channel, viewer},
        fact_store::FakeFactStore,
        memory_store::FakeMemoryStore,
    },
};

fn in_channel() -> ConversationLocation {
    ConversationLocation {
        platform: "discord".into(),
        platform_location_id: 10,
        direct: false,
    }
}

fn in_dm() -> ConversationLocation {
    ConversationLocation {
        platform_location_id: 99,
        direct: true,
        ..in_channel()
    }
}

struct Facts {
    store: Arc<FakeFactStore>,
    service: PersonalFactsService,
}

impl Facts {
    fn over(store: FakeFactStore) -> Self {
        let store = Arc::new(store);
        Self {
            service: PersonalFactsService::new(store.clone()),
            store,
        }
    }

    fn new() -> Self {
        Self::over(FakeFactStore::default())
    }

    async fn remember(&self, person: PersonRef, kind: FactKind, value: &str) -> FactResult {
        let asker = viewer(person, [open_channel()]);
        self.service.remember(&asker, kind, value).await.unwrap()
    }

    /// Alice's own, as shown there.
    async fn shown(&self, person: PersonRef, location: &ConversationLocation) -> PersonalFacts {
        let asker = viewer(person, [open_channel()]);
        self.service.facts_for(&asker, location).await.unwrap()
    }

    async fn forget(&self, kind: FactKind, value: Option<&str>) -> bool {
        let asker = viewer(alice(), [open_channel()]);
        self.service.forget(&asker, kind, value).await.unwrap()
    }
}

// --- the service ------------------------------------------------------------

#[tokio::test]
async fn a_stored_fact_is_confirmed_with_its_stored_form() {
    let facts = Facts::new();
    let result = facts
        .remember(alice(), FactKind::PreferredName, "  Leo ")
        .await;
    let leo = PersonalFact::new(FactKind::PreferredName, "Leo").unwrap();
    assert_eq!(result, FactResult::Stored(leo.clone()));
    let rows = facts.store.rows.get();
    assert_eq!(rows[&(alice(), FactKind::PreferredName)], [leo]);
}

#[tokio::test]
async fn an_invalid_email_is_not_stored_and_says_why() {
    let facts = Facts::new();
    let result = facts.remember(alice(), FactKind::Email, "leo@").await;
    let refused = InvalidFact {
        kind: FactKind::Email,
        reason: FactRejection::Malformed,
    };
    assert_eq!(result, FactResult::Rejected(refused));
    assert!(facts.store.held().is_empty());
}

/// There is no argument naming whose fact it is: the asker's viewer is it.
#[tokio::test]
async fn a_write_lands_on_the_asker_and_nobody_else() {
    let facts = Facts::new();
    facts
        .remember(alice(), FactKind::Email, "joao@example.com")
        .await;
    assert_eq!(facts.store.held(), [(alice(), FactKind::Email)]);
    assert!(facts.shown(bob(), &in_dm()).await.is_empty());
}

#[tokio::test]
async fn an_opted_out_person_is_not_told_their_fact_was_stored() {
    let facts = Facts::over(FakeFactStore {
        opted_out: BTreeSet::from([alice()]),
        ..FakeFactStore::default()
    });
    let result = facts
        .remember(alice(), FactKind::PreferredName, "Leo")
        .await;
    assert_eq!(result, FactResult::NotStored(FactKind::PreferredName));
}

#[tokio::test]
async fn setting_again_replaces() {
    let facts = Facts::new();
    for name in ["Leo", "Leonardo"] {
        facts.remember(alice(), FactKind::PreferredName, name).await;
    }
    let shown = facts.shown(alice(), &in_dm()).await;
    assert_eq!(shown.get(FactKind::PreferredName), Some("Leonardo"));
    assert_eq!(shown.facts.len(), 1);
}

#[tokio::test]
async fn forgetting_one_fact_keeps_the_others() {
    let facts = Facts::new();
    facts
        .remember(alice(), FactKind::PreferredName, "Leo")
        .await;
    facts
        .remember(alice(), FactKind::Email, "leo@example.com")
        .await;

    assert!(facts.forget(FactKind::Email, None).await);

    let shown = facts.shown(alice(), &in_dm()).await;
    assert_eq!(shown.get(FactKind::Email), None);
    assert_eq!(shown.get(FactKind::PreferredName), Some("Leo"));
}

fn wallet(last: usize) -> String {
    format!("0xB26B933a075fbb3d4e8b0925cad4f2bc3454750{last}")
}

/// Saving one already held is never refused, and one wallet is forgotten in whatever case it is
/// typed.
#[tokio::test]
async fn wallets_are_capped_and_forgotten_one_by_one() {
    let facts = Facts::new();
    let kind = FactKind::EthWallet;
    for last in 0..MAX_WALLETS_PER_KIND {
        let result = facts.remember(alice(), kind, &wallet(last)).await;
        assert!(matches!(result, FactResult::Stored(_)), "{result:?}");
    }
    let reason = FactRejection::TooMany;
    let one_more = facts.remember(alice(), kind, &wallet(9)).await;
    assert_eq!(one_more, FactResult::Rejected(InvalidFact { kind, reason }));
    let held = facts.remember(alice(), kind, &wallet(0)).await;
    assert!(matches!(held, FactResult::Stored(_)));

    assert!(facts.forget(kind, Some(&wallet(0))).await);
    assert!(!facts.forget(kind, Some(&wallet(0))).await);
    assert!(!facts.forget(kind, Some("not a wallet")).await);
    let left = facts.shown(alice(), &in_dm()).await.values(kind);
    assert_eq!(left.len(), MAX_WALLETS_PER_KIND - 1);
}

// --- where facts may appear -------------------------------------------------

fn everything() -> PersonalFacts {
    let facts = [
        (FactKind::Email, "leo@example.com"),
        (FactKind::PreferredLanguage, "Portuguese"),
        (FactKind::PreferredName, "Leo"),
    ];
    let stored = |(kind, value)| StoredFact {
        fact: PersonalFact::new(kind, value).unwrap(),
        updated_at: DateTime::<Utc>::UNIX_EPOCH,
    };
    PersonalFacts {
        facts: facts.map(stored).into(),
    }
}

#[test]
fn a_direct_message_shows_the_owner_everything() {
    assert_eq!(visible_facts(everything(), &in_dm()), everything());
}

#[test]
fn a_channel_view_omits_the_email() {
    let shown = visible_facts(everything(), &in_channel());
    assert_eq!(shown.get(FactKind::Email), None);
    assert_eq!(shown.get(FactKind::PreferredName), Some("Leo"));
    assert!(!format!("{shown:?}").contains("leo@example.com"));
}

/// With and without a stored email, a channel sees the same thing.
#[test]
fn a_channel_view_does_not_reveal_whether_an_email_exists() {
    let mut without_email = everything();
    let is_email = |stored: &StoredFact| stored.fact.kind() == FactKind::Email;
    without_email.facts.retain(|stored| !is_email(stored));
    assert_eq!(
        visible_facts(everything(), &in_channel()),
        visible_facts(without_email, &in_channel())
    );
}

#[tokio::test]
async fn the_service_applies_the_channel_rule() {
    let facts = Facts::new();
    let email = "leo@example.com";
    facts.remember(alice(), FactKind::Email, email).await;
    facts
        .remember(alice(), FactKind::PreferredName, "Leo")
        .await;

    let in_channel = facts.shown(alice(), &in_channel()).await;
    assert_eq!(in_channel.get(FactKind::Email), None);
    assert_eq!(in_channel.get(FactKind::PreferredName), Some("Leo"));
    let in_dm = facts.shown(alice(), &in_dm()).await;
    assert_eq!(in_dm.get(FactKind::Email), Some(email));
}

// --- /forget everywhere -----------------------------------------------------

/// Two facts of Alice and one of Bob.
async fn seeded() -> Arc<FakeFactStore> {
    let facts = Facts::new();
    for (person, kind, value) in [
        (alice(), FactKind::Email, "leo@example.com"),
        (alice(), FactKind::PreferredName, "Leo"),
        (bob(), FactKind::PreferredName, "Bob"),
    ] {
        facts.remember(person, kind, value).await;
    }
    facts.store
}

/// A history in which Alice asked one question in the channel and one in a direct message, and what
/// forgets it.
async fn remembering(
    facts: Option<Arc<FakeFactStore>>,
) -> (Arc<FakeMemoryStore>, ConversationMemory) {
    let store = Arc::new(FakeMemoryStore::default());
    for location in [in_channel(), in_dm()] {
        let sources = [open_channel()].into();
        let recorded = store
            .record_turn(&alice(), &location, "q", "a", &sources)
            .await;
        assert!(recorded.unwrap());
    }
    let facts = facts.map(|facts| facts as Arc<dyn PersonFactEraser>);
    let memory = ConversationMemory::new(store.clone(), 5, facts).unwrap();
    (store, memory)
}

#[tokio::test]
async fn forget_everywhere_deletes_all_of_the_persons_facts() {
    let facts = seeded().await;
    let (history, memory) = remembering(Some(facts.clone())).await;

    let purge = memory.forget(&alice(), None).await.unwrap();

    assert_eq!(purge.turns, 2);
    assert!(history.turns.lock().is_empty());
    assert_eq!(facts.held(), [(bob(), FactKind::PreferredName)]);
}

/// A fact belongs to the person, not to the channel the forget ran in.
#[tokio::test]
async fn forget_here_keeps_facts() {
    let facts = seeded().await;
    let (history, memory) = remembering(Some(facts.clone())).await;

    let here = in_channel();
    let purge = memory.forget(&alice(), Some(&here)).await.unwrap();

    assert_eq!(purge.turns, 1);
    assert_eq!(history.turns.lock()[0].location, in_dm());
    assert!(facts.held().contains(&(alice(), FactKind::Email)));
}

#[tokio::test]
async fn forget_everywhere_without_a_fact_store_still_forgets_history() {
    let (history, memory) = remembering(None).await;
    memory.forget(&alice(), None).await.unwrap();
    assert!(history.turns.lock().is_empty());
}
