use std::collections::BTreeMap;

use async_trait::async_trait;

use super::Shared;
use crate::ports::usage::{UsageDirectory, UsageExclusions, UsageWindow, ViewedPerson, VoiceUsage};

/// Who is excluded, named and heard, whatever the window.
#[derive(Debug, Default)]
pub struct FakeUsageDirectory {
    pub exclusion: Shared<UsageExclusions>,
    pub display: BTreeMap<String, String>,
    pub people: BTreeMap<String, ViewedPerson>,
    pub voice_usage: VoiceUsage,
}

impl FakeUsageDirectory {
    pub fn excluding(exclusion: UsageExclusions) -> Self {
        Self {
            exclusion: Shared::new(exclusion),
            ..Self::default()
        }
    }
}

#[async_trait]
impl UsageDirectory for FakeUsageDirectory {
    async fn exclusions(&self, _window: &UsageWindow) -> anyhow::Result<UsageExclusions> {
        Ok(self.exclusion.get())
    }

    async fn names(&self, user_ids: &[String]) -> anyhow::Result<BTreeMap<String, String>> {
        let mut named = self.display.clone();
        named.retain(|user, _| user_ids.contains(user));
        Ok(named)
    }

    async fn person(&self, user_id: &str) -> anyhow::Result<Option<ViewedPerson>> {
        Ok(self.people.get(user_id).cloned())
    }

    async fn voice(&self, _window: &UsageWindow) -> anyhow::Result<VoiceUsage> {
        Ok(self.voice_usage.clone())
    }
}
