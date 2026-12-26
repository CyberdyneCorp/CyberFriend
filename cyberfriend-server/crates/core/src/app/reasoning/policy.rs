//! The corrective policy: a pure function, then a table of conditions.
//!
//! - [`action_for`] maps a verdict to an action. Total, pure and context-free; the model never
//!   participates in the choice.
//! - Conditions decide whether an action is *executable* right now. Their vocabulary is a closed
//!   enum, so a configuration validates when it loads instead of failing mid-request.
//! - Permission is decided by a separate collaborator the configuration cannot name or reach. No
//!   [`Condition`] means "permitted", and the two predicates combine conjunctively.
//!
//! Absent on purpose: the budget (the driver is what stops), and any channel set ([`SearchQuery`]
//! has no permission field, so widening a search has none to widen).
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use super::{errors::ConfigurationError, verdicts::Verdict};
use crate::{domain::search::SearchQuery, pytext};

/// Ceiling on widening, matching the retrieval surface's own cap.
pub const MAX_RESULT_LIMIT: usize = 50;

/// Everything a run may do next. A closed set, like the verdicts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Action {
    Answer,
    Abstain,
    Reformulate,
    WidenResults,
    WidenTimeRange,
}

impl Action {
    pub const ALL: [Self; 5] = [
        Self::Answer,
        Self::Abstain,
        Self::Reformulate,
        Self::WidenResults,
        Self::WidenTimeRange,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Answer => "answer",
            Self::Abstain => "abstain",
            Self::Reformulate => "reformulate",
            Self::WidenResults => "widen_results",
            Self::WidenTimeRange => "widen_time_range",
        }
    }

    /// The conditions no configuration can remove.
    pub fn inherent_conditions(self) -> &'static [Condition] {
        match self {
            Self::Answer => &[Condition::RequiresEvidence],
            // Unconditional on purpose: the action that is always available is what makes "every
            // reachable state has something it may do" checkable at load time.
            Self::Abstain => &[],
            Self::Reformulate => &[Condition::RequiresRemainingAttempts],
            Self::WidenResults => &[
                Condition::RequiresRemainingAttempts,
                Condition::RequiresResultHeadroom,
            ],
            Self::WidenTimeRange => &[
                Condition::RequiresRemainingAttempts,
                Condition::RequiresTimeRange,
            ],
        }
    }
}

/// The closed vocabulary configuration may draw on.
///
/// Deliberately contains no member meaning "permitted": permission is not expressible here at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Condition {
    RequiresEvidence,
    RequiresOperatorOptIn,
    RequiresRemainingAttempts,
    RequiresResultHeadroom,
    RequiresTimeRange,
}

impl Condition {
    /// In alphabetical order, which is the order refusals list them in.
    pub const ALL: [Self; 5] = [
        Self::RequiresEvidence,
        Self::RequiresOperatorOptIn,
        Self::RequiresRemainingAttempts,
        Self::RequiresResultHeadroom,
        Self::RequiresTimeRange,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RequiresEvidence => "requires_evidence",
            Self::RequiresOperatorOptIn => "requires_operator_opt_in",
            Self::RequiresRemainingAttempts => "requires_remaining_attempts",
            Self::RequiresResultHeadroom => "requires_result_headroom",
            Self::RequiresTimeRange => "requires_time_range",
        }
    }

    fn satisfied(self, action: Action, context: &ActionContext) -> bool {
        match self {
            Self::RequiresEvidence => context.evidence_count > 0,
            Self::RequiresOperatorOptIn => context.operator_opt_in.contains(&action),
            Self::RequiresRemainingAttempts => context.attempts_remaining > 0,
            Self::RequiresResultHeadroom => context.result_headroom,
            Self::RequiresTimeRange => context.has_time_range,
        }
    }
}

/// Maps a verdict to the corrective action. Pure, total, model-free.
pub fn action_for(verdict: Verdict) -> Action {
    match verdict {
        Verdict::Sufficient => Action::Answer,
        // Partial coverage is the case a naive gate mistakes for complete: ask for more of the same
        // rather than changing the question.
        Verdict::Partial => Action::WidenResults,
        Verdict::Irrelevant | Verdict::Ambiguous => Action::Reformulate,
        // The query matched no window: reach further back in time before assuming the words were
        // wrong.
        Verdict::Empty => Action::WidenTimeRange,
        Verdict::Unanswerable => Action::Abstain,
    }
}

/// Why an action was not taken. A configured condition is reported apart from an inherent one, so a
/// terminal outcome can tell a policy problem from a corpus problem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockedReason {
    UnmetCondition,
    ConfiguredCondition,
    NotPermitted,
}

impl BlockedReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnmetCondition => "unmet_condition",
            Self::ConfiguredCondition => "configured_condition",
            Self::NotPermitted => "not_permitted",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockedAction {
    pub action: Action,
    pub reason: BlockedReason,
    pub detail: String,
}

/// Everything the conditions are evaluated against.
///
/// `attempts_remaining` can only *block* an action here: the driver re-checks its own budget
/// whatever this says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActionContext {
    pub evidence_count: usize,
    pub attempts_remaining: u32,
    pub has_time_range: bool,
    pub result_headroom: bool,
    pub operator_opt_in: BTreeSet<Action>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyDecision {
    pub action: Action,
    pub blocked: Vec<BlockedAction>,
}

impl PolicyDecision {
    /// Whether a configured, as opposed to inherent, condition refused a preferred action.
    pub fn blocked_by_configuration(&self) -> bool {
        self.blocked
            .iter()
            .any(|b| b.reason == BlockedReason::ConfiguredCondition)
    }
}

/// Permission, as a collaborator configuration cannot reach.
///
/// Passed to the policy by the composition root; not a field on [`PolicyConfig`] and not nameable
/// from the condition vocabulary.
pub trait ActionAuthorizer: Send + Sync {
    fn may(&self, action: Action) -> bool;
}

/// The default authorizer.
///
/// Every corrective action rewrites a query and reads again, so all of them are permitted. The
/// point is that the denial mechanism exists outside configuration's reach, so a future denial
/// cannot be configured away.
pub struct ReadOnlyCorrectiveActions;

impl ActionAuthorizer for ReadOnlyCorrectiveActions {
    fn may(&self, action: Action) -> bool {
        Action::ALL.contains(&action)
    }
}

/// Deployment-editable restrictions. Restrictions only.
///
/// Conditions attached here *union* with an action's inherent ones. There is no representation for
/// removing one, and none for granting permission.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PolicyConfig {
    pub added_conditions: BTreeMap<Action, BTreeSet<Condition>>,
}

impl PolicyConfig {
    /// Parses and validates at load. Unknown words are a boot failure.
    pub fn from_mapping<'a>(
        raw: impl IntoIterator<Item = (&'a str, Vec<&'a str>)>,
    ) -> Result<Self, ConfigurationError> {
        let mut added_conditions = BTreeMap::new();
        for (action, conditions) in raw {
            let action = named(&Action::ALL, Action::as_str, action, "action")?;
            let conditions = conditions
                .into_iter()
                .map(|name| named(&Condition::ALL, Condition::as_str, name, "condition"))
                .collect::<Result<_, _>>()?;
            added_conditions.insert(action, conditions);
        }
        Ok(Self { added_conditions })
    }

    /// Inherent conditions, plus whatever configuration added. Never fewer.
    pub fn conditions_for(&self, action: Action) -> BTreeSet<Condition> {
        let added = self.added_conditions.get(&action).into_iter().flatten();
        action
            .inherent_conditions()
            .iter()
            .chain(added)
            .copied()
            .collect()
    }

    fn added(&self, action: Action, condition: Condition) -> bool {
        self.added_conditions
            .get(&action)
            .is_some_and(|added| added.contains(&condition))
    }
}

fn named<T: Copy>(
    vocabulary: &[T],
    name: fn(T) -> &'static str,
    value: &str,
    kind: &str,
) -> Result<T, ConfigurationError> {
    let found = vocabulary.iter().copied().find(|word| name(*word) == value);
    found.ok_or_else(|| {
        let mut allowed: Vec<_> = vocabulary.iter().map(|word| name(*word)).collect();
        allowed.sort_unstable();
        ConfigurationError(format!(
            "unknown {kind} '{value}'; the vocabulary is closed and allows: {}",
            allowed.join(", ")
        ))
    })
}

/// Chooses the next action: a pure mapping, filtered by availability.
///
/// The fallback order is fixed and ends at abstention, which no configuration may condition.
pub struct CorrectivePolicy {
    config: PolicyConfig,
    /// Separate object, separate source. The config cannot name it.
    authorizer: Arc<dyn ActionAuthorizer>,
}

impl Default for CorrectivePolicy {
    fn default() -> Self {
        Self {
            config: PolicyConfig::default(),
            authorizer: Arc::new(ReadOnlyCorrectiveActions),
        }
    }
}

impl CorrectivePolicy {
    pub fn new(config: PolicyConfig) -> Result<Self, ConfigurationError> {
        Self::with_authorizer(config, Arc::new(ReadOnlyCorrectiveActions))
    }

    pub fn with_authorizer(
        config: PolicyConfig,
        authorizer: Arc<dyn ActionAuthorizer>,
    ) -> Result<Self, ConfigurationError> {
        validate_config(&config)?;
        Ok(Self { config, authorizer })
    }

    pub fn config(&self) -> &PolicyConfig {
        &self.config
    }

    /// Fails only if an authorizer denies abstention, which validation of the configuration cannot
    /// rule out; kept so a regression fails loudly.
    pub fn decide(
        &self,
        verdict: Verdict,
        context: &ActionContext,
    ) -> Result<PolicyDecision, ConfigurationError> {
        let mut blocked = Vec::new();
        for action in candidates(verdict) {
            match self.refusal(action, context) {
                None => return Ok(PolicyDecision { action, blocked }),
                Some(refusal) => blocked.push(refusal),
            }
        }
        Err(ConfigurationError(
            "no action available; configuration conditioned abstention".into(),
        ))
    }

    fn refusal(&self, action: Action, context: &ActionContext) -> Option<BlockedAction> {
        if !self.authorizer.may(action) {
            return Some(BlockedAction {
                action,
                reason: BlockedReason::NotPermitted,
                detail: String::new(),
            });
        }
        let mut unmet = self.config.conditions_for(action);
        unmet.retain(|condition| !condition.satisfied(action, context));
        if unmet.is_empty() {
            return None;
        }
        let configured = unmet.iter().any(|c| self.config.added(action, *c));
        let names: Vec<_> = unmet.iter().map(|c| c.as_str()).collect();
        Some(BlockedAction {
            action,
            reason: if configured {
                BlockedReason::ConfiguredCondition
            } else {
                BlockedReason::UnmetCondition
            },
            detail: names.join(", "),
        })
    }
}

fn candidates(verdict: Verdict) -> Vec<Action> {
    let preferred = action_for(verdict);
    let fallbacks = [Action::Reformulate, Action::Answer, Action::Abstain];
    let rest = fallbacks.into_iter().filter(|a| *a != preferred);
    std::iter::once(preferred).chain(rest).collect()
}

/// Rejects a configuration that could strand a run.
///
/// From every verdict at least one candidate action must require no conditions at all; otherwise a
/// run could arrive somewhere with nothing it may do, and discover it mid-request.
pub fn validate_config(config: &PolicyConfig) -> Result<(), ConfigurationError> {
    for verdict in Verdict::ALL {
        let mut actions = candidates(verdict).into_iter();
        if !actions.any(|action| config.conditions_for(action).is_empty()) {
            let value = verdict.as_str();
            return Err(ConfigurationError(format!(
                "no unconditional action remains for verdict <Verdict.{}: '{value}'>; \
                 configuration may restrict actions but must leave a way out",
                value.to_uppercase()
            )));
        }
    }
    Ok(())
}

/// Reaches further back, leaving every other facet alone.
pub fn widen_time_range(mut query: SearchQuery) -> SearchQuery {
    // Doubles the span backwards rather than dropping the bound entirely: an unbounded scan is a
    // different query, not a wider one.
    query.since = match (query.since, query.until) {
        (Some(since), Some(until)) => Some(since - (until - since)),
        _ => None,
    };
    query
}

const INTERROGATIVE_FRAME: [&str; 27] = [
    "what", "who", "when", "where", "why", "how", "did", "does", "do", "is", "are", "was", "were",
    "the", "a", "an", "of", "to", "in", "on", "any", "anyone", "someone", "please", "tell", "me",
    "about",
];

/// A reformulation that needs no model: drops the interrogative frame so the remaining terms carry
/// the lexical search. Used when the critic suggests nothing.
pub fn deterministic_reformulation(text: &str) -> String {
    let spaced = text.replace('?', " ");
    let kept: Vec<_> = pytext::split(&spaced)
        .filter(|word| !INTERROGATIVE_FRAME.contains(&word.to_lowercase().as_str()))
        .collect();
    if kept.is_empty() {
        text.into()
    } else {
        kept.join(" ")
    }
}

/// Rewrites a query for a corrective action.
///
/// Takes no viewer and no channel set, and returns a [`SearchQuery`], which has no permission
/// field: broadening the channels searched is not something this could express.
pub fn apply_action(query: SearchQuery, action: Action, suggestion: Option<&str>) -> SearchQuery {
    match action {
        Action::Reformulate => {
            let suggestion = suggestion.filter(|text| !text.is_empty());
            let text = suggestion.map_or_else(
                || deterministic_reformulation(&query.text),
                ToOwned::to_owned,
            );
            SearchQuery { text, ..query }
        }
        Action::WidenResults => SearchQuery {
            limit: (query.limit * 2).min(MAX_RESULT_LIMIT),
            ..query
        },
        Action::WidenTimeRange => widen_time_range(query),
        Action::Answer | Action::Abstain => query,
    }
}
