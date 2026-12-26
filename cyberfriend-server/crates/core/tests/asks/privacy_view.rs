//! `/privacy`: where the report reads. What each view shows is the Discord adapter's.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{NaiveDate, TimeZone, Utc};
use cyberfriend_core::{
    app::{
        channel_listing::ChannelListingService,
        clock::fixed_clock,
        erasure::ErasureService,
        optout::OptOutService,
        privacy::{PrivacyService, RetentionFacts},
    },
    domain::identity::{ChannelRef, PersonRef},
    ports::privacy::{
        ErasureCounts, ErasureMode, ErasureRequest, ErasureStep, Inventory, PrivacyStore,
    },
    testing::{
        Shared, acl_resolver::FakeAcl, erasure_store::FakeErasureStore,
        optout_registry::FakeRegistry, scope::FakeScope,
    },
};

const RETENTION: RetentionFacts = RetentionFacts {
    tracing: true,
    trace_retention_days: 90,
    memory_retention_days: 30,
    backup_retention_days: None,
};

fn person() -> PersonRef {
    PersonRef::new("discord", 42)
}

#[derive(Default)]
struct Store(Shared<Vec<(PersonRef, Vec<i64>, NaiveDate)>>);

#[async_trait]
impl PrivacyStore for Store {
    async fn inventory(
        &self,
        person: &PersonRef,
        readable_channel_ids: &[i64],
        month: NaiveDate,
    ) -> anyhow::Result<Inventory> {
        let call = (person.clone(), readable_channel_ids.to_vec(), month);
        self.0.lock().push(call);
        Ok(Inventory {
            known: true,
            voice_seconds_this_month: 90,
            ..Inventory::default()
        })
    }
}

fn service(store: &Arc<Store>) -> PrivacyService {
    let now = Utc.with_ymd_and_hms(2026, 9, 25, 12, 0, 0).unwrap();
    PrivacyService::new(store.clone(), RETENTION).with_clock(fixed_clock(now))
}

#[tokio::test]
async fn only_archived_channels_the_person_can_read_are_read() {
    let store = Arc::new(Store::default());
    let readable = [100, 555].map(|id| ChannelRef::new("discord", id));
    let acl = FakeAcl::letting(&person(), readable);
    let scope = FakeScope::new([100, 300]);
    let listing = ChannelListingService::new(Arc::new(scope), Arc::new(acl));
    let service = service(&store).with_channels(Arc::new(listing));

    let report = service.report(&person()).await.unwrap();

    let september = NaiveDate::from_ymd_opt(2026, 9, 1).unwrap();
    assert_eq!(store.0.get(), [(person(), vec![100], september)]);
    assert_eq!(report.retention, RETENTION);
}

#[tokio::test]
async fn without_a_listing_no_channel_is_read() {
    let store = Arc::new(Store::default());
    service(&store).report(&person()).await.unwrap();
    assert!(store.0.get()[0].1.is_empty());
}

/// The counts in the reply are read before anything is deleted.
#[tokio::test]
async fn erasing_counts_first_and_needs_an_erasure_path() {
    let store = Arc::new(Store::default());
    let service = service(&store);
    assert!(!service.can_erase());
    let refused = service.erase(&person(), ErasureMode::Erase).await;
    assert!(refused.is_err());

    let request = ErasureRequest {
        id: 1,
        person_id: 7,
        person: person(),
        mode: ErasureMode::Erase,
        step: ErasureStep::Recorded,
        requested_at: Utc::now(),
        counts: ErasureCounts::default(),
    };
    let requests = FakeErasureStore::holding(request, Arc::default());
    let optouts = OptOutService::new(Arc::new(FakeRegistry::default()), None, None);
    let erasure = ErasureService::new(Arc::new(requests), Arc::new(optouts));
    let service = service.with_erasure(Arc::new(erasure));
    assert!(service.can_erase());

    let done = service.erase(&person(), ErasureMode::Erase).await.unwrap();
    assert!(done.complete());
    assert_eq!(done.counts.voice_seconds, 90);
}
