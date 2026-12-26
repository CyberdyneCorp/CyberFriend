//! Which archived channels one person may be told about.
//!
//! The listing itself is an intersection, and the whole feature is which two sets it takes. Archived
//! channels come from live scope; readable channels come from the same [`AclResolver`] that scopes
//! retrieval. A listing computed any other way could disagree with what the person can actually
//! search, and the disagreement would be invisible until somebody noticed.
//!
//! Nothing is reported about what was filtered out: not the names, not the count, not that there
//! were any. "4 archived channels you cannot read" tells somebody private channels exist and how
//! many, which is most of what the ACL design exists to withhold.
use std::sync::Arc;

use super::scope::ScopeProvider;
use crate::{
    domain::identity::{ChannelRef, PersonRef},
    ports::acl::AclResolver,
};

const PLATFORM: &str = "discord";

/// The archived channels one person may be shown, and nothing else.
///
/// Deliberately carries no total, no "and N more" and no flag saying whether anything was withheld.
/// A field that exists gets rendered eventually.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelListing {
    /// By id.
    pub channels: Vec<ChannelRef>,
}

impl ChannelListing {
    pub fn is_empty(&self) -> bool {
        self.channels.is_empty()
    }
}

/// Lists the archived channels a person can read.
pub struct ChannelListingService {
    scope: Arc<dyn ScopeProvider>,
    acl: Arc<dyn AclResolver>,
}

impl ChannelListingService {
    pub fn new(scope: Arc<dyn ScopeProvider>, acl: Arc<dyn AclResolver>) -> Self {
        Self { scope, acl }
    }

    /// The archived channels this person can read, right now.
    ///
    /// Both halves are read per request: scope changes without a redeploy, and access changes
    /// without anything happening here at all.
    pub async fn for_person(&self, person: &PersonRef) -> anyhow::Result<ChannelListing> {
        let mut shown = self.scope.current();
        if shown.is_empty() {
            return Ok(ChannelListing::default());
        }
        // Fails closed by contract: a person who cannot be resolved to a member gets an empty
        // visible set, so they are shown nothing.
        let viewer = self.acl.resolve_viewer(person).await?;
        shown.retain(|id| {
            let mut readable = viewer.visible_channels.iter();
            readable.any(|channel| channel.platform_channel_id == *id)
        });
        // The number withheld is deliberately not logged either: a field that exists is a field that
        // gets surfaced later.
        tracing::info!(%person, shown = shown.len(), "channels.listed");
        let channels = shown.into_iter().map(|id| ChannelRef::new(PLATFORM, id));
        Ok(ChannelListing {
            channels: channels.collect(),
        })
    }
}
