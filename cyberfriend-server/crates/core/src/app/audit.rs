//! The record of every federated tool invocation, and why it happened.
//!
//! - **Append-only.** The port has one write method. No update and no delete at any layer, so "a
//!   requester must not be able to alter or remove it" is a shape and not a rule to remember.
//! - **Tamper-evident.** Each entry hashes its fields together with the previous entry's digest, so
//!   editing or dropping one breaks every digest after it. A process with write access cannot be
//!   stopped from rewriting history; the rewrite can be detected, which [`verify_chain`] does.
//!
//! A refusal is recorded exactly like an invocation: after an incident the question is usually what
//! was declined.
use std::sync::{Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, SubsecRound, Timelike, Utc};
use serde_json::{Map, Value, json};

use super::authorization::{
    AuthorizationDecision, ConfirmationState, InvocationRequest, Refusal, ToolPermit,
    canonical_arguments, canonical_json, sha256_hex,
};

/// The previous digest of the first entry. Anchors the chain at a known value.
pub const GENESIS_DIGEST: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditOutcome {
    Invoked,
    Refused,
    Failed,
    TimedOut,
}

impl AuditOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Invoked => "invoked",
            Self::Refused => "refused",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
        }
    }
}

/// One line of the trail.
///
/// `arguments` is the rendering shown to the person who confirmed, so an auditor compares the text
/// that was approved with the text that was sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEntry {
    pub sequence: usize,
    pub recorded_at: DateTime<Utc>,
    pub requester: String,
    pub question: String,
    pub server: String,
    pub tool: String,
    pub qualified_name: String,
    pub origin: String,
    pub arguments: String,
    pub argument_digest: String,
    pub evidence_fence_ids: Vec<String>,
    pub outcome: AuditOutcome,
    pub refusal: Option<String>,
    pub confirmation: ConfirmationState,
    pub previous_digest: String,
    pub digest: String,
}

impl AuditEntry {
    /// The digest of every other field, as the Python release computes it.
    pub fn recompute_digest(&self) -> String {
        let payload = json!({
            "sequence": self.sequence,
            "recorded_at": isoformat(self.recorded_at),
            "requester": self.requester,
            "question": self.question,
            "server": self.server,
            "tool": self.tool,
            "qualified_name": self.qualified_name,
            "origin": self.origin,
            "arguments": self.arguments,
            "argument_digest": self.argument_digest,
            "evidence_fence_ids": self.evidence_fence_ids,
            "outcome": self.outcome.as_str(),
            "refusal": self.refusal,
            "confirmation": self.confirmation.as_str(),
            "previous_digest": self.previous_digest,
        });
        let empty = Map::new();
        sha256_hex(&canonical_json(payload.as_object().unwrap_or(&empty)))
    }
}

/// `datetime.isoformat()`: microseconds only when there are any.
fn isoformat(at: DateTime<Utc>) -> String {
    let format = if at.nanosecond() / 1_000 == 0 {
        "%Y-%m-%dT%H:%M:%S+00:00"
    } else {
        "%Y-%m-%dT%H:%M:%S%.6f+00:00"
    };
    at.format(format).to_string()
}

/// The audit port. The method list is the guarantee: a deletion or an edit is not something a
/// caller can express.
pub trait AuditTrail: Send + Sync {
    /// Records one decision and its result. `permit` is the decision's own when `None`.
    fn append(
        &self,
        request: &InvocationRequest,
        decision: &AuthorizationDecision,
        outcome: AuditOutcome,
        permit: Option<&ToolPermit>,
        now: DateTime<Utc>,
    ) -> AuditEntry;

    /// A copy of every entry, oldest first.
    fn entries(&self) -> Vec<AuditEntry>;

    /// Whether the hash chain is intact.
    fn verify(&self) -> bool;
}

/// A trail that lasts as long as the process. Storage that outlives it belongs behind the same port.
#[derive(Debug, Default)]
pub struct InMemoryAuditTrail {
    entries: Mutex<Vec<AuditEntry>>,
}

impl InMemoryAuditTrail {
    fn stored(&self) -> MutexGuard<'_, Vec<AuditEntry>> {
        // Entries are only pushed, complete, so a poisoned list is still consistent.
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl AuditTrail for InMemoryAuditTrail {
    fn append(
        &self,
        request: &InvocationRequest,
        decision: &AuthorizationDecision,
        outcome: AuditOutcome,
        permit: Option<&ToolPermit>,
        now: DateTime<Utc>,
    ) -> AuditEntry {
        // A refused call may name a tool no server provides. Without a permit, server and tool come
        // from the name the model emitted.
        let (server, tool) = match permit.or(decision.permit.as_ref()) {
            Some(permit) => (permit.server.as_str(), permit.tool.as_str()),
            None => halves(&request.qualified_name),
        };
        let mut entries = self.stored();
        let mut entry = AuditEntry {
            sequence: entries.len(),
            // Python's clock has microseconds; a finer one would not survive storage.
            recorded_at: now.trunc_subsecs(6),
            requester: request.requester.to_string(),
            question: request.question.clone(),
            server: server.to_owned(),
            tool: tool.to_owned(),
            qualified_name: request.qualified_name.clone(),
            origin: request.origin.as_str().to_owned(),
            arguments: canonical_arguments(&request.arguments),
            argument_digest: request.digest(),
            evidence_fence_ids: request.evidence.fence_ids(),
            outcome,
            refusal: decision.refusal.map(Refusal::as_str).map(str::to_owned),
            confirmation: decision.confirmation,
            previous_digest: entries
                .last()
                .map_or_else(|| GENESIS_DIGEST.to_owned(), |last| last.digest.clone()),
            digest: String::new(),
        };
        entry.digest = entry.recompute_digest();
        entries.push(entry.clone());
        drop(entries);
        tracing::info!(
            sequence = entry.sequence,
            requester = entry.requester,
            tool = entry.qualified_name,
            outcome = outcome.as_str(),
            refusal = entry.refusal,
            confirmation = entry.confirmation.as_str(),
            "audit.recorded"
        );
        entry
    }

    fn entries(&self) -> Vec<AuditEntry> {
        self.stored().clone()
    }

    fn verify(&self) -> bool {
        verify_chain(&self.stored())
    }
}

/// Whether `entries` are complete, in order and unedited.
pub fn verify_chain(entries: &[AuditEntry]) -> bool {
    let mut expected = GENESIS_DIGEST;
    for (index, entry) in entries.iter().enumerate() {
        let linked = entry.sequence == index && entry.previous_digest == expected;
        if !linked || entry.digest != entry.recompute_digest() {
            return false;
        }
        expected = &entry.digest;
    }
    true
}

fn halves(qualified_name: &str) -> (&str, &str) {
    match qualified_name.split_once(':') {
        Some((server, "")) => (server, qualified_name),
        Some(halves) => halves,
        None => (qualified_name, qualified_name),
    }
}

/// What was in context when this call was proposed, for an operator view.
pub fn evidence_summary(request: &InvocationRequest) -> Value {
    json!({
        "fence_ids": request.evidence.fence_ids(),
        "origins": request.evidence.origins(),
        "item_count": request.evidence.items.len(),
    })
}
