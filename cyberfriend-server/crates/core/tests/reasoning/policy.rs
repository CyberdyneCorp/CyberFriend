//! The corrective policy, exhaustively, with no model in the room.
use std::{collections::BTreeSet, sync::Arc};

use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use cyberfriend_core::{
    app::reasoning::{
        policy::{
            Action, ActionAuthorizer, ActionContext, BlockedReason, Condition, CorrectivePolicy,
            MAX_RESULT_LIMIT, PolicyConfig, PolicyDecision, action_for, apply_action,
            deterministic_reformulation, validate_config,
        },
        verdicts::Verdict,
    },
    domain::{identity::PersonRef, search::SearchQuery},
    testing::reasoning::channels,
};

const ASKED: &str = "who owns the deploy script";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 1, 12, 0, 0).unwrap()
}

fn query(limit: usize) -> SearchQuery {
    SearchQuery {
        limit,
        ..SearchQuery::new(ASKED)
    }
}

fn since(days: i64, until: Option<DateTime<Utc>>) -> SearchQuery {
    SearchQuery {
        since: Some(now() - TimeDelta::days(days)),
        until,
        ..query(20)
    }
}

fn permissive() -> ActionContext {
    ActionContext {
        evidence_count: 3,
        attempts_remaining: 2,
        has_time_range: true,
        result_headroom: true,
        ..ActionContext::default()
    }
}

fn configured(action: &str, conditions: &[&str]) -> PolicyConfig {
    PolicyConfig::from_mapping([(action, conditions.to_vec())]).unwrap()
}

fn decide(policy: &CorrectivePolicy, context: &ActionContext) -> PolicyDecision {
    policy.decide(Verdict::Irrelevant, context).unwrap()
}

/// Total over the enum: a new verdict cannot be added without a decision.
#[test]
fn every_verdict_maps_to_an_action() {
    for verdict in Verdict::ALL {
        assert!(Action::ALL.contains(&action_for(verdict)), "{verdict:?}");
    }
}

#[test]
fn the_same_verdict_always_yields_the_same_action() {
    for verdict in Verdict::ALL {
        let actions: BTreeSet<_> = (0..5).map(|_| action_for(verdict)).collect();
        assert_eq!(actions.len(), 1, "{verdict:?}");
    }
}

#[test]
fn the_mapping_is_the_one_specified() {
    for (verdict, action) in [
        (Verdict::Sufficient, Action::Answer),
        (Verdict::Partial, Action::WidenResults),
        (Verdict::Irrelevant, Action::Reformulate),
        (Verdict::Empty, Action::WidenTimeRange),
        (Verdict::Ambiguous, Action::Reformulate),
        (Verdict::Unanswerable, Action::Abstain),
    ] {
        assert_eq!(action_for(verdict), action, "{verdict:?}");
    }
}

/// `SearchQuery` has no permission field, so widening has no channel set to widen; `channels` is the
/// asker's own stated preference, and preserving it can never grant access.
#[test]
fn no_action_changes_the_channel_or_author_set() {
    let original = SearchQuery {
        channels: Some(channels(&[100])),
        authors: Some([PersonRef::new("discord", 7)].into()),
        ..since(1, Some(now()))
    };
    for action in Action::ALL {
        let widened = apply_action(original.clone(), action, Some("something else"));
        assert_eq!(widened.channels, original.channels, "{action:?}");
        assert_eq!(widened.authors, original.authors, "{action:?}");
    }
}

/// Not merely untested: the signature has no parameter to pass one through.
#[test]
fn apply_action_cannot_be_given_a_viewer() {
    let _: fn(SearchQuery, Action, Option<&str>) -> SearchQuery = apply_action;
}

#[test]
fn widening_results_doubles_up_to_the_cap() {
    let widened = |limit| apply_action(query(limit), Action::WidenResults, None).limit;
    assert_eq!(widened(20), 40);
    assert_eq!(widened(40), MAX_RESULT_LIMIT);
}

#[test]
fn widening_time_doubles_the_span_backwards() {
    let widened = apply_action(since(2, Some(now())), Action::WidenTimeRange, None);
    assert_eq!(widened.since, Some(now() - TimeDelta::days(4)));
    assert_eq!(widened.until, Some(now()));
}

#[test]
fn widening_time_without_an_upper_bound_drops_the_lower_one() {
    let widened = apply_action(since(2, None), Action::WidenTimeRange, None);
    assert_eq!(widened.since, None);
}

#[test]
fn reformulation_prefers_a_suggestion_and_falls_back_deterministically() {
    let suggested = apply_action(query(20), Action::Reformulate, Some("deploy ownership"));
    assert_eq!(suggested.text, "deploy ownership");
    let unaided = apply_action(query(20), Action::Reformulate, None);
    assert_eq!(unaided.text, deterministic_reformulation(ASKED));
    assert_eq!(deterministic_reformulation(ASKED), "owns deploy script");
}

#[test]
fn terminal_actions_leave_the_query_untouched() {
    for action in [Action::Answer, Action::Abstain] {
        assert_eq!(apply_action(query(20), action, None), query(20));
    }
}

#[test]
fn configuration_conditions_union_with_inherent_ones() {
    let config = configured("widen_results", &["requires_operator_opt_in"]);
    let conditions = config.conditions_for(Action::WidenResults);
    for condition in [
        Condition::RequiresOperatorOptIn,
        Condition::RequiresRemainingAttempts,
        Condition::RequiresResultHeadroom,
    ] {
        assert!(conditions.contains(&condition), "{condition:?}");
    }
}

/// An empty list is not a way to say "no conditions".
#[test]
fn configuration_cannot_remove_an_inherent_condition() {
    let conditions = configured("answer", &[]).conditions_for(Action::Answer);
    assert_eq!(conditions, [Condition::RequiresEvidence].into());
}

#[test]
fn the_condition_vocabulary_is_closed() {
    let refused = |action, conditions| {
        let config = PolicyConfig::from_mapping([(action, conditions)]);
        config.unwrap_err().to_string()
    };
    let unknown = refused("answer", vec!["requires_admin_blessing"]);
    assert!(unknown.contains("unknown condition"));
    assert!(refused("escalate", vec![]).contains("unknown action"));
}

/// No condition means "allowed", and the config has no field for one: the destructuring stops
/// compiling when a field is added.
#[test]
fn permission_is_not_expressible_in_configuration() {
    let vocabulary = Condition::ALL.map(Condition::as_str).join(" ");
    for word in [
        "permit", "allow", "authoris", "authoriz", "grant", "channel", "viewer",
    ] {
        assert!(!vocabulary.contains(word), "{word}");
    }
    let PolicyConfig {
        added_conditions: _,
    } = PolicyConfig::default();
}

/// Every reachable state must keep one action needing no conditions.
#[test]
fn a_configuration_that_conditions_abstention_is_rejected_at_load() {
    let stranded = configured("abstain", &["requires_operator_opt_in"]);
    let refused = validate_config(&stranded).unwrap_err();
    assert!(refused.to_string().contains("unconditional action"));
    assert!(CorrectivePolicy::new(stranded).is_err());
}

#[test]
fn the_preferred_action_is_taken_when_nothing_blocks_it() {
    let policy = CorrectivePolicy::default();
    let decision = policy.decide(Verdict::Partial, &permissive()).unwrap();
    assert_eq!(decision.action, Action::WidenResults);
}

#[test]
fn an_exhausted_attempt_allowance_blocks_corrective_actions() {
    let context = ActionContext {
        attempts_remaining: 0,
        ..permissive()
    };
    let decision = decide(&CorrectivePolicy::default(), &context);
    assert_eq!(decision.action, Action::Answer);
    let blocked: Vec<_> = decision
        .blocked
        .iter()
        .map(|b| (b.action, b.reason))
        .collect();
    assert_eq!(
        blocked,
        [(Action::Reformulate, BlockedReason::UnmetCondition)]
    );
    assert!(!decision.blocked_by_configuration());
}

#[test]
fn with_no_evidence_and_no_attempts_the_run_abstains() {
    let decision = decide(&CorrectivePolicy::default(), &ActionContext::default());
    assert_eq!(decision.action, Action::Abstain);
    let blocked: BTreeSet<_> = decision.blocked.iter().map(|b| b.action).collect();
    assert_eq!(blocked, [Action::Reformulate, Action::Answer].into());
}

fn opt_in_required() -> CorrectivePolicy {
    let config = configured("reformulate", &["requires_operator_opt_in"]);
    CorrectivePolicy::new(config).unwrap()
}

/// So an operator can tell a policy problem from a corpus problem.
#[test]
fn a_configured_condition_is_reported_separately_from_an_inherent_one() {
    let decision = decide(&opt_in_required(), &permissive());
    assert_eq!(decision.action, Action::Answer);
    assert_eq!(
        decision.blocked[0].reason,
        BlockedReason::ConfiguredCondition
    );
    assert!(decision.blocked_by_configuration());
}

#[test]
fn an_operator_opt_in_satisfies_the_condition_it_added() {
    let context = ActionContext {
        operator_opt_in: [Action::Reformulate].into(),
        ..permissive()
    };
    let decision = decide(&opt_in_required(), &context);
    assert_eq!(decision.action, Action::Reformulate);
}

/// A permission collaborator, of the kind configuration cannot reach.
struct DenyReformulation;

impl ActionAuthorizer for DenyReformulation {
    fn may(&self, action: Action) -> bool {
        action != Action::Reformulate
    }
}

/// The two predicates come from two objects and combine conjunctively.
#[test]
fn configuration_cannot_override_the_authorizer() {
    let config = configured("reformulate", &[]);
    let policy = CorrectivePolicy::with_authorizer(config, Arc::new(DenyReformulation)).unwrap();
    let decision = decide(&policy, &permissive());
    assert_ne!(decision.action, Action::Reformulate);
    assert_eq!(decision.blocked[0].reason, BlockedReason::NotPermitted);
}

/// The configuration's one field, and what it can hold: actions and conditions, no authorizer.
#[test]
fn the_authorizer_is_not_reachable_from_the_configuration() {
    let PolicyConfig { added_conditions } = configured("reformulate", &[]);
    let only: Vec<(Action, BTreeSet<Condition>)> = added_conditions.into_iter().collect();
    assert_eq!(only, [(Action::Reformulate, BTreeSet::new())]);
}
