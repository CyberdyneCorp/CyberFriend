use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};

use super::Shared;
use crate::ports::configuration::{ConfigurationStore, StoredSetting};

/// When every stored setting was written.
pub fn stored_at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
        .single()
        .expect("a valid moment")
}

pub fn stored(key: &str, raw: &str) -> StoredSetting {
    StoredSetting {
        key: key.into(),
        raw: raw.into(),
        updated_by: "ana".into(),
        updated_at: stored_at(),
    }
}

/// Lets others run, as waiting for a database does, so a race shows.
async fn round_trip() {
    tokio::task::yield_now().await;
}

/// Stored rows an operator edits between refreshes, or an outage.
#[derive(Debug, Default)]
pub struct FakeConfigurationStore {
    pub rows: Shared<Vec<StoredSetting>>,
    /// What `load` fails with.
    pub outage: Shared<Option<String>>,
    /// Key, text and operator.
    pub puts: Shared<Vec<(String, String, String)>>,
    /// Key and operator.
    pub cleared: Shared<Vec<(String, String)>>,
    /// Key, operator and reason.
    pub refusals: Shared<Vec<(String, String, String)>>,
    pub loads: Shared<usize>,
}

impl FakeConfigurationStore {
    pub fn holding(rows: impl IntoIterator<Item = (&'static str, &'static str)>) -> Self {
        let store = Self::default();
        for (key, raw) in rows {
            store.hold(key, raw);
        }
        store
    }

    /// Replaces what is stored under `key`, as an edit made elsewhere.
    pub fn hold(&self, key: &str, raw: &str) {
        self.replace(key, Some(stored(key, raw)));
    }

    pub fn hold_scope(&self, channel_ids: &[i64]) {
        let ids: Vec<_> = channel_ids.iter().map(i64::to_string).collect();
        self.hold("indexed_channel_ids", &ids.join(" "));
    }

    pub fn fail(&self, reason: &str) {
        self.outage.set(Some(reason.into()));
    }

    pub fn recover(&self) {
        self.outage.set(None);
    }

    fn replace(&self, key: &str, row: Option<StoredSetting>) {
        let mut rows = self.rows.lock();
        rows.retain(|held| held.key != key);
        rows.extend(row);
    }
}

#[async_trait]
impl ConfigurationStore for FakeConfigurationStore {
    async fn load(&self) -> anyhow::Result<Vec<StoredSetting>> {
        *self.loads.lock() += 1;
        round_trip().await;
        match self.outage.get() {
            Some(reason) => Err(anyhow::Error::msg(reason)),
            None => Ok(self.rows.get()),
        }
    }

    async fn put(
        &self,
        key: &str,
        raw: &str,
        operator: &str,
        _display: Option<&str>,
    ) -> anyhow::Result<()> {
        round_trip().await;
        let mut puts = self.puts.lock();
        puts.push((key.into(), raw.into(), operator.into()));
        let row = StoredSetting {
            updated_by: operator.into(),
            ..stored(key, raw)
        };
        self.replace(key, Some(row));
        Ok(())
    }

    async fn clear(&self, key: &str, operator: &str, _display: Option<&str>) -> anyhow::Result<()> {
        self.cleared.lock().push((key.into(), operator.into()));
        self.replace(key, None);
        Ok(())
    }

    async fn record_refusal(
        &self,
        key: &str,
        operator: &str,
        reason: &str,
        _display: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut refusals = self.refusals.lock();
        refusals.push((key.into(), operator.into(), reason.into()));
        Ok(())
    }
}
