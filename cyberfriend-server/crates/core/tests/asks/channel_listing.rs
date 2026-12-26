//! Which archived channels one person may be told about.
//!
//! The feature is an intersection, and everything that matters is what it must not disclose: naming
//! a channel tells somebody it exists, so nothing at all is said about what was removed.
use std::sync::Arc;

use cyberfriend_core::{
    app::channel_listing::{ChannelListing, ChannelListingService},
    domain::identity::{ChannelRef, PersonRef},
    testing::{acl_resolver::FakeAcl, scope::FakeScope},
};

const PUBLIC: i64 = 100;
const TEAM: i64 = 200;
const PRIVATE: i64 = 300;

fn leo() -> PersonRef {
    PersonRef::new("discord", 7)
}

fn channels(ids: &[i64]) -> Vec<ChannelRef> {
    ids.iter()
        .map(|id| ChannelRef::new("discord", *id))
        .collect()
}

struct Listing {
    scope: Arc<FakeScope>,
    acl: Arc<FakeAcl>,
    service: ChannelListingService,
}

impl Listing {
    fn new(indexed: &[i64], acl: FakeAcl) -> Self {
        let scope = Arc::new(FakeScope::new(indexed.iter().copied()));
        let acl = Arc::new(acl);
        Self {
            service: ChannelListingService::new(scope.clone(), acl.clone()),
            scope,
            acl,
        }
    }

    /// A listing for Leo, who can read `readable`.
    fn of(indexed: &[i64], readable: &[i64]) -> Self {
        Self::new(indexed, FakeAcl::letting(&leo(), channels(readable)))
    }

    async fn shown(&self) -> Vec<ChannelRef> {
        self.service.for_person(&leo()).await.unwrap().channels
    }
}

#[tokio::test]
async fn an_archived_channel_the_asker_can_read_is_listed() {
    let listing = Listing::of(&[PUBLIC], &[PUBLIC]);
    assert_eq!(listing.shown().await, channels(&[PUBLIC]));
}

/// The one that matters. Naming it tells them a private channel exists.
#[tokio::test]
async fn an_archived_channel_the_asker_cannot_read_is_absent() {
    let listing = Listing::of(&[PUBLIC, PRIVATE], &[PUBLIC]);
    assert_eq!(listing.shown().await, channels(&[PUBLIC]));
}

/// Readable is not the same as archived; this lists what is stored.
#[tokio::test]
async fn a_readable_channel_that_is_not_archived_is_absent() {
    let listing = Listing::of(&[PUBLIC], &[PUBLIC, TEAM]);
    assert_eq!(listing.shown().await, channels(&[PUBLIC]));
}

/// The resolver fails closed by contract; this must not paper over it.
#[tokio::test]
async fn an_unresolvable_person_is_shown_nothing() {
    let listing = Listing::new(&[PUBLIC, PRIVATE], FakeAcl::default());
    assert!(listing.shown().await.is_empty());
}

#[tokio::test]
async fn nothing_archived_is_empty_without_asking_the_resolver() {
    let listing = Listing::of(&[], &[PUBLIC]);
    assert!(listing.shown().await.is_empty());
    assert!(listing.acl.asked.get().is_empty());
}

/// Scope changes without a redeploy; a captured copy would name a channel somebody un-indexed this
/// morning.
#[tokio::test]
async fn scope_is_read_per_request_not_captured() {
    let listing = Listing::of(&[PUBLIC, TEAM], &[PUBLIC, TEAM]);
    assert_eq!(listing.shown().await.len(), 2);
    listing.scope.become_only([PUBLIC]);
    assert_eq!(listing.shown().await.len(), 1);
}

/// Somebody who lost access to a channel since it was archived must not be told it is there.
#[tokio::test]
async fn access_is_resolved_per_request_not_captured() {
    let listing = Listing::of(&[PUBLIC, TEAM], &[PUBLIC, TEAM]);
    assert_eq!(listing.shown().await.len(), 2);
    listing.acl.let_read(&leo(), channels(&[PUBLIC]));
    assert_eq!(listing.shown().await.len(), 1);
}

/// A field that exists gets rendered eventually. "and 4 you cannot read" tells somebody four private
/// archived channels exist.
#[test]
fn the_listing_carries_no_count_of_what_was_withheld() {
    // Naming every field: one more does not compile.
    let ChannelListing { channels } = ChannelListing::default();
    assert!(channels.is_empty());
}
