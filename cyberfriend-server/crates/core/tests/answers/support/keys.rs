//! `PersonalKeyStore` in memory. The adapter's encryption is tested on Postgres.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
};

use async_trait::async_trait;
use cyberfriend_core::{
    app::personal_keys::{PersonalKeyStore, last_four},
    domain::identity::PersonRef,
    ports::privacy::HeldKey,
};

use super::utc;

pub const SECRET: &str = "a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_Zq9";
pub const CONNECTED_AT: &str = "2026-09-26T12:00:00Z";

pub fn key() -> String {
    format!("cwk_live_ABCDEFGHJK_{SECRET}")
}

#[derive(Default)]
pub struct MemoryKeyStore {
    pub keys: Mutex<BTreeMap<(PersonRef, String), String>>,
    pub opted_out: BTreeSet<PersonRef>,
    /// Whose key was opened, in order.
    pub opened: Mutex<Vec<(PersonRef, String)>>,
    /// Every call fails when set.
    pub unreachable: bool,
}

impl MemoryKeyStore {
    fn reach(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.unreachable, "the store could not be reached");
        Ok(())
    }

    pub fn stored(&self) -> Vec<(PersonRef, String, String)> {
        let keys = self.keys.lock().unwrap();
        let row = |((who, service), key): (&(PersonRef, String), &String)| {
            (who.clone(), service.clone(), key.clone())
        };
        keys.iter().map(row).collect()
    }
}

fn shown(service: &str, key: &str) -> HeldKey {
    HeldKey {
        service: service.into(),
        last4: last_four(key).into(),
        connected_at: utc(CONNECTED_AT),
    }
}

#[async_trait]
impl PersonalKeyStore for MemoryKeyStore {
    async fn save(
        &self,
        person: &PersonRef,
        service: &str,
        key: &str,
    ) -> anyhow::Result<Option<HeldKey>> {
        self.reach()?;
        if self.opted_out.contains(person) {
            return Ok(None);
        }
        let row = (person.clone(), service.to_owned());
        self.keys.lock().unwrap().insert(row, key.to_owned());
        Ok(Some(shown(service, key)))
    }

    async fn key_for(&self, person: &PersonRef, service: &str) -> anyhow::Result<Option<String>> {
        self.reach()?;
        let row = (person.clone(), service.to_owned());
        self.opened.lock().unwrap().push(row.clone());
        Ok(self.keys.lock().unwrap().get(&row).cloned())
    }

    async fn held(&self, person: &PersonRef, service: &str) -> anyhow::Result<Option<HeldKey>> {
        self.reach()?;
        let row = (person.clone(), service.to_owned());
        let keys = self.keys.lock().unwrap();
        Ok(keys.get(&row).map(|key| shown(service, key)))
    }

    async fn forget(&self, person: &PersonRef, service: Option<&str>) -> anyhow::Result<u64> {
        self.reach()?;
        let mut keys = self.keys.lock().unwrap();
        let before = keys.len();
        keys.retain(|(who, kind), _| who != person || service.is_some_and(|s| s != kind));
        Ok((before - keys.len()) as u64)
    }
}
