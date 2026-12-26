//! `/privacy`: what the assistant holds about the person asking.
//!
//! One read across every store, plus the facts about retention that make the reply honest: how long
//! questions and answers are traced, how long other people's remembered answers last, and whether
//! database backups exist. Those come from settings, so the reply cannot promise a period the
//! deployment does not keep.
//!
//! Archive coverage comes from [`ChannelListingService`], the same intersection of live scope and
//! readable channels that `/channels` shows. Only those channels are read for message and media
//! counts, so a channel the person can no longer read is neither named nor counted. Without a
//! listing, no channel is.
//!
//! `erase` is [Delete everything...]: it reads the same inventory for the counts the reply gives,
//! then hands over to [`erasure`](super::erasure), which deletes everything of the person's in every
//! channel, readable or not.
use std::sync::Arc;

use anyhow::Context;

use super::{
    channel_listing::ChannelListingService,
    clock::{Clock, system_clock},
    erasure::ErasureService,
    voice::month_of,
};
use crate::{
    domain::identity::PersonRef,
    ports::privacy::{ErasureCounts, ErasureMode, ErasureRequest, Inventory, PrivacyStore},
};

/// What `/privacy` states about keeping data, as the deployment is configured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetentionFacts {
    /// Whether questions and answers are exported to the trace store now.
    pub tracing: bool,
    pub trace_retention_days: i64,
    pub memory_retention_days: i64,
    /// `None`: no database backups are kept.
    pub backup_retention_days: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivacyReport {
    pub inventory: Inventory,
    pub retention: RetentionFacts,
}

/// Builds one person's privacy report, for them alone.
pub struct PrivacyService {
    store: Arc<dyn PrivacyStore>,
    retention: RetentionFacts,
    channels: Option<Arc<ChannelListingService>>,
    clock: Clock,
    erasure: Option<Arc<ErasureService>>,
}

impl PrivacyService {
    pub fn new(store: Arc<dyn PrivacyStore>, retention: RetentionFacts) -> Self {
        Self {
            store,
            retention,
            channels: None,
            clock: system_clock(),
            erasure: None,
        }
    }

    pub fn with_channels(mut self, channels: Arc<ChannelListingService>) -> Self {
        self.channels = Some(channels);
        self
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_erasure(mut self, erasure: Arc<ErasureService>) -> Self {
        self.erasure = Some(erasure);
        self
    }

    /// Whether [Delete everything...] is offered: false without an erasure path.
    pub fn can_erase(&self) -> bool {
        self.erasure.is_some()
    }

    pub async fn report(&self, person: &PersonRef) -> anyhow::Result<PrivacyReport> {
        let readable = self.readable_channel_ids(person).await?;
        let month = month_of((self.clock)().date_naive());
        let inventory = self.store.inventory(person, &readable, month).await?;
        tracing::info!(%person, known = inventory.known, "privacy.reported");
        Ok(PrivacyReport {
            inventory,
            retention: self.retention,
        })
    }

    /// Deletes everything held about `person`.
    ///
    /// The counts the reply gives are read first, from the same inventory the dashboard shows, so
    /// messages in channels the person cannot read now are deleted but not counted.
    pub async fn erase(
        &self,
        person: &PersonRef,
        mode: ErasureMode,
    ) -> anyhow::Result<ErasureRequest> {
        let erasure = self.erasure.as_ref();
        let erasure = erasure.context("erasure is not wired in this process")?;
        let report = self.report(person).await?;
        let counts = ErasureCounts::of(&report.inventory);
        erasure.erase(person, mode, &counts).await
    }

    async fn readable_channel_ids(&self, person: &PersonRef) -> anyhow::Result<Vec<i64>> {
        let Some(channels) = &self.channels else {
            return Ok(Vec::new());
        };
        let listing = channels.for_person(person).await?;
        let ids = listing.channels.iter().map(|c| c.platform_channel_id);
        Ok(ids.collect())
    }
}
