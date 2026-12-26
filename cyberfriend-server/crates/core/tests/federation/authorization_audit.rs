//! The audit trail: append-only in shape, tamper-evident in content.
use chrono::{DateTime, TimeZone, Utc};
use cyberfriend_core::{
    app::{
        audit::{
            AuditOutcome, AuditTrail, GENESIS_DIGEST, InMemoryAuditTrail, evidence_summary,
            verify_chain,
        },
        authorization::{
            ActionOrigin, AuthorizationDecision, ConfirmationLedger, ConfirmationState,
            ContentKind, CredentialScope, InvocationRequest, Refusal, ToolEffect, ToolPermit,
            fence_all,
        },
    },
    domain::identity::PersonRef,
};
use serde_json::json;

use super::{arguments, public_functions};

const SOURCE: &str = include_str!("../../src/app/audit.rs");

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 13, 12, 0, 0).unwrap()
}

fn write() -> ToolPermit {
    ToolPermit {
        qualified_name: "github:close_issue".into(),
        server: "github".into(),
        tool: "close_issue".into(),
        effect: ToolEffect::Mutating,
        credential: CredentialScope::PerRequester,
        mutation_enabled: true,
        personal: false,
    }
}

fn allowed() -> AuthorizationDecision {
    AuthorizationDecision {
        allowed: true,
        confirmation: ConfirmationState::Granted,
        refusal: None,
        permit: Some(write()),
    }
}

fn refused() -> AuthorizationDecision {
    AuthorizationDecision {
        allowed: false,
        confirmation: ConfirmationState::Absent,
        refusal: Some(Refusal::ConfirmationRequired),
        permit: Some(write()),
    }
}

fn call(bodies: &[&str]) -> InvocationRequest {
    let bodies: Vec<_> = bodies.iter().map(|body| ("discord:100", *body)).collect();
    InvocationRequest {
        evidence: fence_all(ContentKind::RetrievedMessage, &bodies),
        ..InvocationRequest::new(
            PersonRef::new("discord", 1001),
            "close the auth bug issue",
            "github:close_issue",
            arguments(json!({"number": 42})),
            ActionOrigin::RequesterRequest,
        )
    }
}

/// A trail of one refusal and `invoked` calls after it.
fn trail(invoked: usize) -> InMemoryAuditTrail {
    let trail = InMemoryAuditTrail::default();
    trail.append(&call(&[]), &refused(), AuditOutcome::Refused, None, t0());
    for _ in 0..invoked {
        trail.append(&call(&[]), &allowed(), AuditOutcome::Invoked, None, t0());
    }
    trail
}

#[test]
fn an_invocation_records_everything_needed_to_reconstruct_it() {
    let entry = InMemoryAuditTrail::default().append(
        &call(&["please close it", "agreed"]),
        &allowed(),
        AuditOutcome::Invoked,
        None,
        t0(),
    );
    assert_eq!(entry.requester, "discord:1001");
    assert_eq!(entry.question, "close the auth bug issue");
    assert_eq!(
        (entry.server.as_str(), entry.tool.as_str()),
        ("github", "close_issue")
    );
    assert_eq!(entry.arguments, r#"{"number":42}"#);
    assert_eq!(entry.outcome, AuditOutcome::Invoked);
    assert_eq!(entry.confirmation, ConfirmationState::Granted);
    assert_eq!(entry.origin, "requester_request");
    // An incident review can see which fenced items were present when the call was proposed.
    assert_eq!(entry.evidence_fence_ids.len(), 2);
}

#[test]
fn a_refusal_is_recorded_with_its_reason() {
    let entry = &trail(0).entries()[0];
    assert_eq!(entry.outcome, AuditOutcome::Refused);
    assert_eq!(entry.refusal.as_deref(), Some("confirmation_required"));
}

/// There is no permit to read the server and tool from, and it still records.
#[test]
fn a_refused_call_to_an_unregistered_tool_still_names_what_was_attempted() {
    let unregistered = AuthorizationDecision {
        allowed: false,
        confirmation: ConfirmationState::NotRequired,
        refusal: Some(Refusal::NotRegistered),
        permit: None,
    };
    for (name, server, tool) in [
        ("github:exfiltrate", "github", "exfiltrate"),
        ("exfiltrate", "exfiltrate", "exfiltrate"),
        ("github:", "github", "github:"),
        ("a:b:c", "a", "b:c"),
        ("", "", ""),
    ] {
        let request = InvocationRequest {
            qualified_name: name.into(),
            ..call(&[])
        };
        let entry = InMemoryAuditTrail::default().append(
            &request,
            &unregistered,
            AuditOutcome::Refused,
            None,
            t0(),
        );
        assert_eq!(
            (entry.server.as_str(), entry.tool.as_str()),
            (server, tool),
            "{name}"
        );
        assert_eq!(entry.qualified_name, name);
    }
}

/// Same rendering in the prompt and in the trail, so they cannot diverge.
#[test]
fn the_arguments_recorded_are_the_bytes_that_were_confirmed() {
    let request = call(&[]);
    let prompt = ConfirmationLedger::default().propose(&request, &write(), t0());
    let entry = InMemoryAuditTrail::default().append(
        &request,
        &allowed(),
        AuditOutcome::Invoked,
        None,
        t0(),
    );
    assert_eq!(entry.arguments, prompt.arguments_rendered);
    assert_eq!(entry.argument_digest, prompt.digest);
}

/// The guarantee is the missing methods, not a rule someone remembers.
#[test]
fn the_trail_exposes_no_way_to_edit_or_delete() {
    assert_eq!(
        public_functions(SOURCE, "pub trait AuditTrail: Send + Sync"),
        ["append", "entries", "verify"]
    );
    let none: [&str; 0] = [];
    assert_eq!(public_functions(SOURCE, "impl InMemoryAuditTrail"), none);
}

#[test]
fn the_snapshot_does_not_alias_the_trail() {
    let trail = trail(0);
    let mut snapshot = trail.entries();
    trail.append(&call(&[]), &allowed(), AuditOutcome::Invoked, None, t0());
    assert_eq!(snapshot.len(), 1);
    assert_eq!(trail.entries().len(), 2);

    snapshot[0].outcome = AuditOutcome::Invoked;
    snapshot.clear();
    assert_eq!(trail.entries()[0].outcome, AuditOutcome::Refused);
    assert!(trail.verify());
}

#[test]
fn a_fresh_trail_verifies() {
    assert!(InMemoryAuditTrail::default().verify());
    assert!(trail(2).verify());
}

#[test]
fn the_first_entry_anchors_to_a_known_digest() {
    let first = &trail(0).entries()[0];
    assert_eq!(first.previous_digest, GENESIS_DIGEST);
    assert_eq!(GENESIS_DIGEST, "0".repeat(64));
    assert_eq!(first.sequence, 0);
}

#[test]
fn entries_chain_to_their_predecessor() {
    let entries = trail(1).entries();
    assert_eq!(entries[1].previous_digest, entries[0].digest);
}

/// Storage cannot stop a process with write access; it can expose one.
#[test]
fn editing_an_entry_is_detected() {
    let mut stored = trail(1).entries();
    assert!(verify_chain(&stored));
    stored[0].outcome = AuditOutcome::Invoked;
    assert!(!verify_chain(&stored));
}

#[test]
fn removing_an_entry_is_detected() {
    let mut stored = trail(2).entries();
    stored.remove(1);
    assert!(!verify_chain(&stored));
}

/// Resealing one entry does not reseal its successors.
#[test]
fn rewriting_an_entry_and_resealing_it_still_breaks_the_chain() {
    let mut stored = trail(1).entries();
    stored[0].outcome = AuditOutcome::Invoked;
    stored[0].digest = stored[0].recompute_digest();
    assert_eq!(stored[0].digest, stored[0].recompute_digest());
    assert!(!verify_chain(&stored));
}

#[test]
fn evidence_summary_reports_what_was_in_context() {
    let summary = evidence_summary(&call(&["a", "b"]));
    assert_eq!(summary["item_count"], 2);
    assert_eq!(summary["origins"], json!(["discord:100"]));
}

/// Digests the Python release computed for the same two entries.
#[test]
fn digests_are_those_of_the_python_release() {
    let trail = InMemoryAuditTrail::default();
    trail.append(&call(&[]), &refused(), AuditOutcome::Refused, None, t0());
    let later = t0() + chrono::TimeDelta::microseconds(1_500_020);
    let request = InvocationRequest {
        question: "feche a questão \"42\" 🙂".into(),
        arguments: arguments(json!({"b": 1.5e-7, "a": ["é", null]})),
        ..call(&[])
    };
    trail.append(&request, &allowed(), AuditOutcome::Invoked, None, later);
    let digests: Vec<_> = trail.entries().into_iter().map(|e| e.digest).collect();
    assert_eq!(digests, PYTHON_DIGESTS);
}

const PYTHON_DIGESTS: [&str; 2] = [
    "42069bbeb4665eb4f86bf3266b237a42e4c008cb5b04989d0a9f6e8270cd7480",
    "7c24e60e917335a200be7134c459b89207b912b4f3cfa11780aba09935f020e2",
];
