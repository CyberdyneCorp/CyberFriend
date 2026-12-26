//! The one door every federated call goes through.
//!
//! [`Federation::call`] is transport and [`Authorizer::authorize`] is policy; this joins them and is
//! the only thing the reasoning loop is handed. Every path out of [`GuardedInvoker::invoke`] writes an
//! audit entry.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        audit::{AuditEntry, AuditOutcome, AuditTrail},
        authorization::{
            Arguments, AuthorizationDecision, Authorizer, ConfirmationLedger, ConfirmationPrompt,
            FencedContent, InvocationRequest, Refusal, ToolPermit,
        },
        clock::Clock,
        egress::{
            AuthorizedQuery, EgressGuard, EgressRefused, EgressRequest, ProvenancedQuery,
            QueryOrigin, RefusalReason, authorized, keep_asker_words,
        },
    },
    domain::identity::PersonRef,
    pytext::strip,
};
use serde_json::Value;

use super::{
    client::{Failure, FederatedResult, Federation},
    routing::RoutedTools,
};

/// What happened, and what the surface should do next.
///
/// `prompt` is set exactly when the run waits on the requesting person. It is not a hint to the
/// model: the only way to obtain a confirmation is for a person to answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvocationOutcome {
    pub decision: AuthorizationDecision,
    pub entry: AuditEntry,
    pub result: Option<FederatedResult>,
    pub prompt: Option<ConfirmationPrompt>,
}

impl InvocationOutcome {
    pub fn invoked(&self) -> bool {
        self.result.as_ref().is_some_and(FederatedResult::ok)
    }

    pub fn awaiting_confirmation(&self) -> bool {
        self.prompt.is_some()
    }

    /// The result as fenced data, or nothing when there is no result.
    pub fn evidence(&self) -> Option<FencedContent> {
        let result = self.result.as_ref().filter(|result| result.ok())?;
        Some(result.as_evidence())
    }

    pub fn notice(&self) -> Option<String> {
        self.result.as_ref()?.notice()
    }
}

/// Each asker's own key for the servers that take one.
#[async_trait]
pub trait PersonalBearers: Send + Sync {
    /// Whether `server`'s personal tools are called with the asker's own key.
    fn covers(&self, server: &str) -> bool;

    async fn bearer(&self, person: &PersonRef, server: &str) -> anyhow::Result<Option<String>>;
}

/// Authorize, invoke, record. In that order, for every call.
pub struct GuardedInvoker {
    federation: Arc<Federation>,
    authorizer: Arc<Authorizer>,
    audit: Arc<dyn AuditTrail>,
    confirmations: Arc<ConfirmationLedger>,
    clock: Clock,
    egress: EgressGuard,
    personal_keys: Option<Arc<dyn PersonalBearers>>,
}

impl GuardedInvoker {
    /// `confirmations` must be the ledger `authorizer` reads.
    pub fn new(
        federation: Arc<Federation>,
        authorizer: Arc<Authorizer>,
        audit: Arc<dyn AuditTrail>,
        confirmations: Arc<ConfirmationLedger>,
        clock: Clock,
    ) -> Self {
        Self {
            federation,
            authorizer,
            audit,
            confirmations,
            clock,
            egress: EgressGuard::default(),
            personal_keys: None,
        }
    }

    #[must_use]
    pub fn with_egress(self, egress: EgressGuard) -> Self {
        Self { egress, ..self }
    }

    /// Without keys no server takes an asker's own, and personal tools are called as others are.
    #[must_use]
    pub fn with_personal_keys(self, keys: Arc<dyn PersonalBearers>) -> Self {
        Self {
            personal_keys: Some(keys),
            ..self
        }
    }

    pub async fn invoke(
        &self,
        request: &InvocationRequest,
        routed: &RoutedTools,
    ) -> anyhow::Result<InvocationOutcome> {
        let decision = self
            .authorizer
            .authorize(request, &routed.names(), self.now());
        // An allowed decision always carries the permit it was allowed against.
        let permit = match &decision.permit {
            Some(permit) if decision.allowed => permit.clone(),
            _ => {
                let entry = self.record(request, &decision, AuditOutcome::Refused);
                let prompt = self.propose(request, &decision);
                return Ok(InvocationOutcome {
                    decision,
                    entry,
                    result: None,
                    prompt,
                });
            }
        };
        // Spent before the call and whatever its outcome: an approval authorises one attempt, not one
        // success. A "yes" still in the ledger while the call runs, or after it failed, could be used
        // by a second call without asking anyone.
        self.confirmations.consume(request);
        let result = self.dispatch(request, &permit).await?;
        let entry = self.record(request, &decision, audited(result.as_ref()));
        if let Some(result) = &result {
            log_result(request, result);
        }
        Ok(InvocationOutcome {
            decision,
            entry,
            result,
            prompt: None,
        })
    }

    /// Makes an authorized call. `None` when the egress guard refused it.
    async fn dispatch(
        &self,
        request: &InvocationRequest,
        permit: &ToolPermit,
    ) -> anyhow::Result<Option<FederatedResult>> {
        let bearer = match self.keys_for(permit) {
            None => None,
            Some(keys) => {
                let key = keys.bearer(&request.requester, &permit.server).await?;
                if key.is_none() {
                    // Somebody who has connected no key: nothing is sent.
                    return Ok(Some(
                        self.federation.not_called(permit, Failure::NoPersonalKey),
                    ));
                }
                key
            }
        };
        let (clearance, arguments) = match self.clear(request, permit) {
            Ok(cleared) => cleared,
            Err(refused) => {
                tracing::warn!(
                    tool = request.qualified_name,
                    requester = %request.requester,
                    reason = refused.reason.as_str(),
                    "federation.egress_refused"
                );
                return Ok(None);
            }
        };
        let call = self.federation.call(permit, &arguments, bearer.as_deref());
        let result = authorized(clearance, call).await;
        if result.personal && !request.direct {
            // Marked personal by the server, whatever the tool is called. The text is dropped here,
            // before anything upstream can read it.
            tracing::info!(
                tool = request.qualified_name,
                "federation.personal_result_withheld"
            );
            return Ok(Some(result.withheld()));
        }
        Ok(Some(result))
    }

    /// The askers' own keys, when this call must carry one: only for a personal tool, which the
    /// authorizer has already held to their direct messages. The key is looked up from the requester,
    /// never from anything the model wrote.
    fn keys_for(&self, permit: &ToolPermit) -> Option<&dyn PersonalBearers> {
        self.personal_keys
            .as_deref()
            .filter(|keys| permit.personal && keys.covers(&permit.server))
    }

    /// The egress clearance for this call, and the arguments it clears.
    ///
    /// This is the one place that knows both the asker's words and the provider about to be called. A
    /// provider reached any other way finds no clearance and refuses.
    fn clear(
        &self,
        request: &InvocationRequest,
        permit: &ToolPermit,
    ) -> Result<(AuthorizedQuery, Arguments), EgressRefused> {
        let refused = match self.egress.authorize(&egress_request(request, permit)) {
            Ok(clearance) => return Ok((clearance, request.arguments.clone())),
            Err(refused) => refused,
        };
        // A read-only reformulation with words the asker did not write gets one more chance without
        // them. Not content-derived text: trimming it would still send what content chose.
        if refused.reason != RefusalReason::NotRootedInQuestion || permit.effect.mutates() {
            return Err(refused);
        }
        let Some(arguments) = rooted_arguments(request) else {
            return Err(refused);
        };
        let trimmed = InvocationRequest {
            arguments,
            ..request.clone()
        };
        let clearance = self.egress.authorize(&egress_request(&trimmed, permit))?;
        tracing::info!(
            tool = request.qualified_name,
            requester = %request.requester,
            "federation.query_trimmed_to_asker_words"
        );
        Ok((clearance, trimmed.arguments))
    }

    /// Asks the requester, when asking is what stands in the way.
    ///
    /// Only for refusals a person can resolve. A prompt for a tool nobody registered or enabled would
    /// train people to click through the one prompt that matters.
    fn propose(
        &self,
        request: &InvocationRequest,
        decision: &AuthorizationDecision,
    ) -> Option<ConfirmationPrompt> {
        let resolvable = matches!(
            decision.refusal,
            Some(
                Refusal::ConfirmationRequired
                    | Refusal::ArgumentsChanged
                    | Refusal::ConfirmationExpired
            )
        );
        let permit = decision.permit.as_ref().filter(|_| resolvable)?;
        Some(self.confirmations.propose(request, permit, self.now()))
    }

    fn record(
        &self,
        request: &InvocationRequest,
        decision: &AuthorizationDecision,
        outcome: AuditOutcome,
    ) -> AuditEntry {
        self.audit
            .append(request, decision, outcome, None, self.now())
    }

    fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }
}

/// How a dispatched call is audited. `None` is an egress refusal.
fn audited(result: Option<&FederatedResult>) -> AuditOutcome {
    let Some(result) = result else {
        return AuditOutcome::Refused;
    };
    match result.failure {
        None => AuditOutcome::Invoked,
        Some(Failure::PersonalWithheld | Failure::NoPersonalKey) => AuditOutcome::Refused,
        Some(Failure::Timeout) => AuditOutcome::TimedOut,
        Some(Failure::KeyRejected | Failure::Unavailable | Failure::ToolError) => {
            AuditOutcome::Failed
        }
    }
}

fn log_result(request: &InvocationRequest, result: &FederatedResult) {
    if result.failure == Some(Failure::NoPersonalKey) {
        tracing::info!(
            tool = request.qualified_name,
            "federation.personal_key_missing"
        );
        return;
    }
    tracing::info!(
        tool = request.qualified_name,
        requester = %request.requester,
        ok = result.ok(),
        failure = result.failure.map(Failure::as_str),
        truncated = result.truncated,
        "federation.invoked"
    );
}

fn egress_request(request: &InvocationRequest, permit: &ToolPermit) -> EgressRequest {
    EgressRequest {
        asker: request.requester.clone(),
        query: query_for(request, permit),
        provider: permit.server.clone(),
        private: request.private,
    }
}

/// The arguments with every word the asker did not write removed.
///
/// `None` when that leaves a text empty: an empty query is not a smaller version of the same call.
pub fn rooted_arguments(request: &InvocationRequest) -> Option<Arguments> {
    rooted_object(&request.arguments, &request.question)
}

fn rooted_object(object: &Arguments, question: &str) -> Option<Arguments> {
    object
        .iter()
        .map(|(key, value)| Some((key.clone(), rooted(value, question)?)))
        .collect()
}

/// Lists and objects included: a text is sent wherever it stands.
fn rooted(value: &Value, question: &str) -> Option<Value> {
    match value {
        Value::String(text) if !strip(text).is_empty() => {
            let kept = keep_asker_words(text, question);
            (!kept.is_empty()).then_some(Value::String(kept))
        }
        Value::Array(items) => {
            let kept: Option<Vec<_>> = items.iter().map(|item| rooted(item, question)).collect();
            kept.map(Value::Array)
        }
        Value::Object(object) => rooted_object(object, question).map(Value::Object),
        other => Some(other.clone()),
    }
}

/// Every text in `value` that is not blank.
fn texts_in<'a>(value: &'a Value, texts: &mut Vec<&'a str>) {
    match value {
        Value::String(text) if !strip(text).is_empty() => texts.push(strip(text)),
        Value::Array(items) => items.iter().for_each(|item| texts_in(item, texts)),
        Value::Object(object) => object.values().for_each(|value| texts_in(value, texts)),
        _ => {}
    }
}

/// The query this call would send, with where its text came from.
///
/// The model writes a tool's arguments, so their text is a reformulation at best. The question is
/// taken from the request, because the arguments are the thing being checked.
pub fn query_for(request: &InvocationRequest, permit: &ToolPermit) -> ProvenancedQuery {
    let own_words = ProvenancedQuery {
        asker_facts: request.asker_values.clone(),
        ..ProvenancedQuery::from_asker(&request.question)
    };
    // A mutating call was shown to the requester, argument for argument, and they approved it.
    // Rooting its text would refuse every legitimate action: nobody types the body of the comment
    // they ask the agent to post.
    if permit.effect.mutates() {
        return own_words;
    }
    // EVERY text argument, not one named key: what is checked has to be what is sent.
    let mut texts = Vec::new();
    for value in request.arguments.values() {
        texts_in(value, &mut texts);
    }
    let origin = match texts.as_slice() {
        // Nothing textual leaves. Recorded against the question, so the audit still names the run.
        [] => return own_words,
        [text] if *text == strip(&request.question) => QueryOrigin::Asker,
        // Their words, typed when they saved it. Labelled so the audit says why it was allowed.
        [text] if request.asker_values.contains(*text) => QueryOrigin::AskerFact,
        _ => QueryOrigin::ModelReformulation,
    };
    ProvenancedQuery {
        text: texts.join(" "),
        origin,
        ..own_words
    }
}
