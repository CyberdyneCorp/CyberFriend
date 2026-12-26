use std::collections::{BTreeMap, BTreeSet};

use anyhow::ensure;
use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::Shared;
use crate::{domain::identity::PersonRef, ports::tracing::TracingNoticeStore};

/// `TracingNoticeStore` in memory, with the same once-per-version rule.
#[derive(Debug, Default)]
pub struct FakeNoticeStore {
    /// The version each person was told, and when.
    pub told: Shared<BTreeMap<PersonRef, (i32, DateTime<Utc>)>>,
    pub opted_out: BTreeSet<PersonRef>,
    pub fail: bool,
}

#[async_trait]
impl TracingNoticeStore for FakeNoticeStore {
    async fn claim_notice(
        &self,
        person: &PersonRef,
        version: i32,
        now: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        ensure!(!self.fail, "database unavailable");
        let mut told = self.told.lock();
        let seen = told.get(person).map_or(0, |(version, _)| *version);
        if self.opted_out.contains(person) || seen >= version {
            return Ok(false);
        }
        told.insert(person.clone(), (version, now));
        Ok(true)
    }
}
