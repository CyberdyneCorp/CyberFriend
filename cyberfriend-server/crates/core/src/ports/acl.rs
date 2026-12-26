//! Permission resolution.
//!
//! [`AclResolver`] answers "what may *this person* read"; [`AudienceResolver`] answers "what may
//! *everyone receiving this answer* read". They resemble each other closely enough that reusing one
//! for the other is the likely defect, so they are separate traits with separate tests.
use async_trait::async_trait;

use crate::domain::{
    audience::Audience,
    identity::{ChannelRef, PersonRef, Viewer},
};

/// Resolves one person's own read access.
#[async_trait]
pub trait AclResolver: Send + Sync {
    /// The person's readable channels.
    ///
    /// Fails closed: a person who cannot be resolved to a member of the server gets an empty
    /// visible set, never a permissive default.
    async fn resolve_viewer(&self, person: &PersonRef) -> anyhow::Result<Viewer>;
}

/// Resolves the collective read access of everyone receiving an answer.
#[async_trait]
pub trait AudienceResolver: Send + Sync {
    /// The audience of a public reply in `destination`. `readable_channels` is the intersection
    /// across every member who can read `destination`.
    async fn resolve_for_channel(&self, destination: &ChannelRef) -> anyhow::Result<Audience>;

    /// The audience of a reply only `person` will see.
    async fn resolve_private(&self, person: &PersonRef) -> anyhow::Result<Audience>;
}
