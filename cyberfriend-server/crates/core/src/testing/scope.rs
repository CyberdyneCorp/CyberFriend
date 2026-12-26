use std::collections::BTreeSet;

use super::Shared;
use crate::app::scope::ScopeProvider;

/// A scope the test changes while the pieces under test hold it.
#[derive(Debug, Default)]
pub struct FakeScope(Shared<BTreeSet<i64>>);

impl FakeScope {
    pub fn new(channel_ids: impl IntoIterator<Item = i64>) -> Self {
        let scope = Self::default();
        scope.become_only(channel_ids);
        scope
    }

    pub fn become_only(&self, channel_ids: impl IntoIterator<Item = i64>) {
        self.0.set(channel_ids.into_iter().collect());
    }
}

impl ScopeProvider for FakeScope {
    fn current(&self) -> BTreeSet<i64> {
        self.0.get()
    }
}
