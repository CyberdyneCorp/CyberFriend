//! Letting people fix what extraction got wrong about them.
//!
//! Two rules, both load-bearing:
//!
//! *Corrections outrank extraction, permanently.* Without a persisted override, an ask somebody
//! dismissed reappears the next time its source is reprocessed, which reads as the system ignoring
//! them, and that is the point at which people stop reading the list at all.
//!
//! *Only the addressee may correct their own asks.* Otherwise marking someone else's obligations
//! done becomes a way to hide them.
use std::sync::Arc;

use super::{
    model::{
        Ask, AskPolicy, Correction, CorrectionOutcome, CorrectionResolution, ObligationRequest,
        ReportedAsk,
    },
    ports::AskStore,
};
use crate::domain::identity::{PersonRef, Viewer};

/// How many asks a surface offers for correction.
pub const CORRECTABLE_LIMIT: usize = 25;

/// Whether `person` may correct this ask.
///
/// Group-directed and unattributed asks are nobody's to correct: there is no addressee, so there is
/// no one whose statement about it outranks the record. Letting any member of a group close a group
/// ask would let one person silently clear an obligation the rest still hold.
pub fn may_correct(ask: &Ask, person: &PersonRef) -> bool {
    ask.addressee.person() == Some(person)
}

pub struct CorrectionService {
    store: Arc<dyn AskStore>,
    policy: AskPolicy,
}

impl CorrectionService {
    pub fn new(store: Arc<dyn AskStore>, policy: AskPolicy) -> Self {
        Self { store, policy }
    }

    /// The viewer's own outstanding asks, so a surface can offer them.
    ///
    /// Read through the same viewer-scoped predicate and the same confidence threshold the answer
    /// path uses. Offering a sub-threshold extraction would defeat the threshold from the other
    /// side: the person would be asked about a claim the system had already decided was too weak to
    /// make.
    ///
    /// Whether an ask can actually be corrected is still the store's predicate, not this list.
    pub async fn correctable(
        &self,
        viewer: &Viewer,
        limit: usize,
    ) -> anyhow::Result<Vec<ReportedAsk>> {
        let request = ObligationRequest {
            min_confidence: self.policy.min_confidence,
            limit,
            ..ObligationRequest::default()
        };
        self.store.obligations(viewer, &request).await
    }

    pub async fn mark_done(
        &self,
        viewer: &Viewer,
        ask_key: &str,
    ) -> anyhow::Result<CorrectionOutcome> {
        self.correct(viewer, ask_key, CorrectionResolution::Done)
            .await
    }

    pub async fn mark_not_applicable(
        &self,
        viewer: &Viewer,
        ask_key: &str,
    ) -> anyhow::Result<CorrectionOutcome> {
        self.correct(viewer, ask_key, CorrectionResolution::NotApplicable)
            .await
    }

    /// Records the viewer's correction to one of their own asks.
    ///
    /// The corrector is taken from the viewer rather than from an argument, so correcting on
    /// somebody else's behalf is not expressible; the store additionally binds it as a predicate, so
    /// the check is not a step that can be skipped by a caller.
    pub async fn correct(
        &self,
        viewer: &Viewer,
        ask_key: &str,
        resolution: CorrectionResolution,
    ) -> anyhow::Result<CorrectionOutcome> {
        let correction = Correction {
            ask_key: ask_key.to_owned(),
            by: viewer.person.clone(),
            resolution,
        };
        let outcome = self.store.apply_correction(viewer, &correction).await?;
        tracing::info!(
            ask_key,
            by = %viewer.person,
            resolution = resolution.as_str(),
            outcome = outcome.as_str(),
            "asks.correction"
        );
        Ok(outcome)
    }
}
