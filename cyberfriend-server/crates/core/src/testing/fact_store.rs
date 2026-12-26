use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::Shared;
use crate::{
    domain::identity::{PersonRef, Viewer},
    ports::facts::{
        FactKind, FactStore, PersonFactEraser, PersonalFact, PersonalFacts, StoredFact,
    },
};

type Rows = BTreeMap<(PersonRef, FactKind), Vec<PersonalFact>>;

/// One value per person and kind, or several in save order for a wallet kind, as the table's two
/// unique indexes keep them.
#[derive(Debug, Default)]
pub struct FakeFactStore {
    pub rows: Shared<Rows>,
    /// Their rows are dropped, as the database's trigger does.
    pub opted_out: BTreeSet<PersonRef>,
}

impl FakeFactStore {
    /// The kinds held, with whose they are.
    pub fn held(&self) -> Vec<(PersonRef, FactKind)> {
        self.rows.lock().keys().cloned().collect()
    }
}

#[async_trait]
impl PersonFactEraser for FakeFactStore {
    async fn forget_all_facts(&self, person: &PersonRef) -> anyhow::Result<u64> {
        let mut rows = self.rows.lock();
        let theirs = rows.extract_if(.., |(who, _), _| who == person);
        Ok(theirs.map(|(_, facts)| facts.len() as u64).sum())
    }
}

#[async_trait]
impl FactStore for FakeFactStore {
    async fn set_fact(&self, person: &PersonRef, fact: &PersonalFact) -> anyhow::Result<bool> {
        if self.opted_out.contains(person) {
            return Ok(false);
        }
        let mut rows = self.rows.lock();
        let held = rows.entry((person.clone(), fact.kind())).or_default();
        if !fact.kind().is_multi_valued() {
            held.clear();
        }
        if !held.contains(fact) {
            held.push(fact.clone());
        }
        Ok(true)
    }

    async fn facts_of(&self, viewer: &Viewer) -> anyhow::Result<PersonalFacts> {
        let rows = self.rows.lock();
        let theirs = rows.iter().filter(|((who, _), _)| *who == viewer.person);
        let mut facts: Vec<_> = theirs.flat_map(|(_, facts)| facts.clone()).collect();
        // As the statement orders them: by the kind's name, wallets last.
        facts.sort_by_key(|fact| (fact.kind().is_multi_valued(), fact.kind().as_str()));
        let stored = |fact| StoredFact {
            fact,
            updated_at: DateTime::<Utc>::UNIX_EPOCH,
        };
        Ok(PersonalFacts {
            facts: facts.into_iter().map(stored).collect(),
        })
    }

    async fn forget_fact(
        &self,
        person: &PersonRef,
        kind: FactKind,
        value: Option<&str>,
    ) -> anyhow::Result<bool> {
        let mut rows = self.rows.lock();
        let key = (person.clone(), kind);
        let Some(held) = rows.get_mut(&key) else {
            return Ok(false);
        };
        let before = held.len();
        held.retain(|fact| value.is_some_and(|value| fact.value() != value));
        let is_forgotten = held.len() < before;
        if held.is_empty() {
            rows.remove(&key);
        }
        Ok(is_forgotten)
    }
}
