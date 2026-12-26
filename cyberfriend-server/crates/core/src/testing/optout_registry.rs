use std::collections::BTreeSet;

use anyhow::ensure;
use async_trait::async_trait;

use super::{Calls, Shared};
use crate::{
    app::optout::{OptOutRegistry, PersonDocumentPurge, PersonPurge, PersonTraces},
    domain::identity::PersonRef,
};

/// All three halves of an opt-out in memory. `calls` holds the order they were asked in, which is
/// what the rules are about.
#[derive(Debug, Default)]
pub struct FakeRegistry {
    pub calls: Calls,
    pub excluded: Shared<BTreeSet<PersonRef>>,
    pub purged: Shared<Vec<PersonRef>>,
    /// The next purge dies.
    pub fail_purge: Shared<bool>,
}

#[async_trait]
impl OptOutRegistry for FakeRegistry {
    async fn record_opt_out(&self, person: &PersonRef, reason: &str) -> anyhow::Result<()> {
        self.calls.lock().push(format!("exclude:{reason}"));
        self.excluded.lock().insert(person.clone());
        Ok(())
    }

    async fn clear_opt_out(&self, person: &PersonRef) -> anyhow::Result<()> {
        self.calls.lock().push("clear".into());
        self.excluded.lock().remove(person);
        Ok(())
    }

    async fn is_opted_out(&self, person: &PersonRef) -> anyhow::Result<bool> {
        Ok(self.excluded.lock().contains(person))
    }

    async fn purge_person(&self, person: &PersonRef) -> anyhow::Result<PersonPurge> {
        ensure!(!std::mem::take(&mut *self.fail_purge.lock()), "killed");
        self.calls.lock().push("purge".into());
        self.purged.lock().push(person.clone());
        Ok(PersonPurge {
            windows: 2,
            messages: 7,
            asks: 1,
            reactions: 3,
            mentions: 4,
            ..PersonPurge::default()
        })
    }
}

#[async_trait]
impl PersonDocumentPurge for FakeRegistry {
    async fn purge_person_documents(&self, _person: &PersonRef) -> anyhow::Result<u64> {
        self.calls.lock().push("documents".into());
        Ok(5)
    }
}

#[async_trait]
impl PersonTraces for FakeRegistry {
    async fn request_deletion_for_person(&self, _person: &PersonRef) -> anyhow::Result<i64> {
        self.calls.lock().push("traces".into());
        Ok(3)
    }
}
