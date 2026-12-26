//! The question-answering use case, independent of Discord.
//!
//! Resolve who is asking, resolve who will see the answer, produce it bounded by that audience, and
//! re-check every citation before it leaves. The order in which the features are tried is a rule in
//! itself, and [`AskService::ask`] is where it is written.
//!
//! What the audience scoping cost this asker is asked alongside the answer, not after it: retrieval
//! is pre-scoped, so the answer carries no trace of what it could not look at, and a probe run
//! afterwards would make a privileged asker's public reply measurably slower than a restricted one's.
//!
//! This is also the door the other direction goes through. An ask the system extracted is a claim
//! about a person, so the person it named can answer back ("done", "that was never mine") through
//! [`AskService::correct`]. The actor is always a [`PersonRef`] the platform authenticated, never a
//! name read out of a message: message text is content, and content is data.
//!
//! A run that wants to change something on a federated system asks first, and the only person it may
//! ask is the one whose question started it, so their private channel is current for the length of the
//! run and no longer.
//!
//! And it is where a question joins a conversation. The asker's own profile and earlier turns *in this
//! location* are attached before answering, and the turn is stored after it with the channels it drew
//! on. Both halves are keyed by the authenticated asker and the delivery location, never by the
//! location alone, and recall runs under the same narrowed view as retrieval.
//!
//! A fact turn ("my email is ...") never reaches the answer services and is never remembered as
//! conversation: the message may hold an email address, and memory is recalled into prompts for
//! channel replies. Whose facts are touched is always the asker.
//!
//! An alert request becomes a proposal, recognised after the asker's facts and earlier turns are read
//! (the address may be their saved wallet, or one typed a few questions back) and before either answer
//! path. Nothing is stored until the asker confirms. It is not remembered: it is a command, and its
//! reply may name the wallet.
//!
//! A catch-up or a "what did Ana say" is not a second way into the corpus: only the collaborator that
//! writes the answer changes, and the viewer, the audience, the delivery guard and the remembered turn
//! are what every other question gets.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use async_trait::async_trait;

use super::{
    alert_intent::{ALERT_CREATE, AlertIntent, alert_intent},
    alert_requests::{AlertProposal, AlertRequests, Requester, alert_language, alerts_unavailable},
    asker::{AskerFacts, answering_with_facts},
    asks::{
        corrections::CorrectionService,
        model::{CorrectionOutcome, CorrectionResolution, ReportedAsk},
    },
    catchup::{AskedChannel, CatchUpService, catch_up_request},
    clock::{Clock, system_clock},
    confirmation::{ConfirmationChannel, ConfirmationDesk, ConfirmationSurface, attending},
    conversation::Conversations,
    disclosure::{ScopedAnswer, WithheldEvidenceProbe, enforce_audience},
    fact_replies::{
        Forgotten, about_someone_else, fact_forgotten_reply, fact_set_reply, fact_shown_reply,
        facts_set_reply, facts_shown_reply, forget_which_reply, key_forgotten_reply,
        key_shown_reply, others_refused, rememberable, unavailable, unsupported,
    },
    facts::PersonalFactsService,
    language::{Language, detect, language_named},
    limits::{LimitDecision, RateLimiter},
    localise::localised,
    personal_keys::{CYBERWEALTH, PersonalKeys},
    reasoning::{
        contract::{NoRunTracer, RunOutcome, RunTracer},
        tracing::export_run,
    },
    routing::{FactAction, FactIntent, fact_intent, indexing_request},
    said_by::SaidByService,
    self_description::{typed_command, typed_command_reply},
    suggestion_intent::{
        Asked, SuggestionProposal, proposal_text, route_claiming, suggestion_intent,
    },
    tracing_notice::TracingNotice,
    wording::say,
};
use crate::{
    domain::{
        audience::Audience,
        chain::{is_address, named_by_suffix, suffixes_named},
        identity::{ChannelRef, Channels, PersonRef, Viewer},
    },
    ports::{
        acl::{AclResolver, AudienceResolver},
        answers::{Answer, AnswerService, AskerProfile, AskerProfileResolver, Question},
        facts::{FactKind, PersonalFacts},
        memory::{ConversationLocation, MemoryPurge, Recollection},
        privacy::HeldKey,
    },
};

/// Facts whose value may become an outbound argument for their owner. Only the chain addresses: no
/// tool takes a name or a language, and an email or a phone number must never leave at all.
const OUTBOUND_KINDS: [FactKind; 2] = [FactKind::EthWallet, FactKind::BtcWallet];

/// Chat cannot change indexing scope, whoever asks.
pub fn indexing_pointer(language: Language) -> String {
    say!(
        language,
        "I can't change which channels are indexed from a chat message. Someone with Manage \
         Channels on the channel can use `/index` or `/unindex` there; Discord decides who that \
         is, not what the message says.",
        "Não consigo mudar quais canais são indexados por uma mensagem de chat. Alguém com \
         Gerenciar Canais no canal pode usar `/index` ou `/unindex` lá; quem decide isso é o \
         Discord, não o que a mensagem diz.",
    )
}

/// A question, and where its answer will be delivered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskRequest {
    pub asker: PersonRef,
    pub text: String,
    /// `None` for a direct message. The delivery target, not anything in the question's text,
    /// determines the audience.
    pub destination: Option<ChannelRef>,
    pub location_id: i64,
}

impl AskRequest {
    /// The conversation this question belongs to, for this asker.
    ///
    /// A direct message is part of the key, not a label on it: a DM answer was scoped to one person
    /// and a channel answer to everyone present.
    pub fn location(&self) -> ConversationLocation {
        conversation_location(&self.asker, self.location_id, self.is_direct())
    }

    fn is_direct(&self) -> bool {
        self.destination.is_none()
    }
}

/// One place, spelled the same way by asking and by forgetting. `/forget here` must name exactly the
/// location `/ask` remembered under, or it reports success over a conversation it never touched.
pub fn conversation_location(
    asker: &PersonRef,
    location_id: i64,
    direct: bool,
) -> ConversationLocation {
    ConversationLocation {
        platform: asker.platform.clone(),
        platform_location_id: location_id,
        direct,
    }
}

/// How one question is asked.
#[derive(Clone)]
pub struct AskOptions {
    /// Where the asker alone can be asked to confirm a change.
    pub confirm: Option<Arc<dyn ConfirmationSurface>>,
    /// Whether this spends the person's interactive allowance, which exists to stop one person
    /// monopolising the assistant by typing.
    pub metered: bool,
    /// Whether a message that starts with an explicit suggestion form may be answered with a proposal
    /// to record it, when nothing else would answer it. Only a surface that can show the proposal's
    /// buttons sets it.
    pub suggest: bool,
}

impl Default for AskOptions {
    fn default() -> Self {
        Self {
            confirm: None,
            metered: true,
            suggest: false,
        }
    }
}

impl AskOptions {
    /// For a run the person did not just perform. A scheduled task is bounded by its own interval;
    /// spending the allowance would let somebody's tasks refuse their own next question.
    pub fn unattended() -> Self {
        Self {
            metered: false,
            ..Self::default()
        }
    }
}

/// A person asking to erase their own conversation.
///
/// There is no field naming whose history to delete, because the only history anyone may erase is
/// their own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgetRequest {
    /// From the platform event, like every actor here.
    pub requester: PersonRef,
    /// `None` means everywhere.
    pub location: Option<ConversationLocation>,
}

/// One person's statement about one of their own asks.
///
/// There is no viewer field, and there must not be one: which asks this person may see, and which are
/// theirs to close, is resolved from `actor` and bound into the store's predicate, so correcting
/// somebody else's obligation is not expressible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorrectionRequest {
    /// From the platform event that delivered the click, never from message text.
    pub actor: PersonRef,
    pub ask_key: String,
    pub resolution: CorrectionResolution,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AskOutcome {
    /// `None` when the asker's allowance is spent.
    pub scoped: Option<ScopedAnswer>,
    /// Set when the asker's allowance is spent.
    pub retry_after: Option<Duration>,
    /// Alerts to create if the asker confirms; `scoped` holds the same text. The surface shows it with
    /// Confirm and Cancel, answerable by the asker alone.
    pub alert: Option<AlertProposal>,
    /// A suggestion to record if the asker confirms; `scoped` holds the proposal's text.
    pub suggestion: Option<SuggestionProposal>,
}

impl AskOutcome {
    pub fn answered(&self) -> bool {
        self.scoped.is_some()
    }

    pub fn rate_limited(&self) -> bool {
        self.retry_after.is_some()
    }

    fn scoped(scoped: ScopedAnswer) -> Self {
        Self {
            scoped: Some(scoped),
            ..Self::default()
        }
    }

    /// A reply written in code, which drew on nothing.
    fn fixed(text: String) -> Self {
        Self::scoped(ScopedAnswer {
            answer: Answer::new(text),
            withheld_from_audience: Channels::new(),
            notice: String::new(),
        })
    }
}

/// What a suggestion form at the start of the message turned out to be.
enum SuggestionTurn {
    Proposed(SuggestionProposal),
    /// What follows the form is a question another route answers.
    AskInstead(String),
}

/// One question, once who asks and who reads are known.
struct Turn<'a> {
    request: &'a AskRequest,
    viewer: Viewer,
    audience: Audience,
    /// What memory is judged against: the asker narrowed by the audience, the same view retrieval
    /// runs under. The narrowing keeps a DM-scoped channel out of a public prompt.
    scope: Viewer,
}

/// Every optional collaborator fails safe: without it a feature is unavailable or a worse answer is
/// given, never a wider one. Composition's tests prove the running process supplies each of them.
pub struct AskService {
    acl: Arc<dyn AclResolver>,
    audiences: Arc<dyn AudienceResolver>,
    answers: Arc<dyn AnswerService>,
    limiter: Arc<RateLimiter>,
    clock: Clock,
    tracer: Arc<dyn RunTracer>,
    withheld: Option<Arc<dyn WithheldEvidenceProbe>>,
    desk: Option<ConfirmationDesk>,
    corrections: Option<Arc<CorrectionService>>,
    conversations: Option<Arc<Conversations>>,
    profiles: Option<Arc<dyn AskerProfileResolver>>,
    facts: Option<Arc<PersonalFactsService>>,
    catchup: Option<Arc<CatchUpService>>,
    alerts: Option<Arc<AlertRequests>>,
    said_by: Option<Arc<SaidByService>>,
    tracing_notice: Option<Arc<TracingNotice>>,
    keys: Option<Arc<PersonalKeys>>,
}

impl AskService {
    pub fn new(
        acl: Arc<dyn AclResolver>,
        audiences: Arc<dyn AudienceResolver>,
        answers: Arc<dyn AnswerService>,
        limiter: Arc<RateLimiter>,
    ) -> Self {
        Self {
            acl,
            audiences,
            answers,
            limiter,
            clock: system_clock(),
            tracer: Arc::new(NoRunTracer),
            withheld: None,
            desk: None,
            corrections: None,
            conversations: None,
            profiles: None,
            facts: None,
            catchup: None,
            alerts: None,
            said_by: None,
            tracing_notice: None,
            keys: None,
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// The answer stack's tracer. Catch-up and said-by are answered before that stack and its
    /// `TracedAnswerService`, so their runs are exported here, or no trace would show either.
    pub fn with_tracer(mut self, tracer: Arc<dyn RunTracer>) -> Self {
        self.tracer = tracer;
        self
    }

    /// Without a probe, nobody is told that asking privately would get them more.
    pub fn with_withheld_probe(mut self, withheld: Arc<dyn WithheldEvidenceProbe>) -> Self {
        self.withheld = Some(withheld);
        self
    }

    /// Without a desk no confirmation can be obtained, so a mutating tool stays refused.
    pub fn with_desk(mut self, desk: ConfirmationDesk) -> Self {
        self.desk = Some(desk);
        self
    }

    /// Without it every correction is refused, which shows the first time somebody tries to close an
    /// ask rather than as a list that quietly never shrinks.
    pub fn with_corrections(mut self, corrections: Arc<CorrectionService>) -> Self {
        self.corrections = Some(corrections);
        self
    }

    /// Without it every question is answered as a first one.
    pub fn with_conversations(mut self, conversations: Arc<Conversations>) -> Self {
        self.conversations = Some(conversations);
        self
    }

    pub fn with_profiles(mut self, profiles: Arc<dyn AskerProfileResolver>) -> Self {
        self.profiles = Some(profiles);
        self
    }

    /// Without it a fact request is answered that facts are unavailable, never searched for in the
    /// corpus.
    pub fn with_facts(mut self, facts: Arc<PersonalFactsService>) -> Self {
        self.facts = Some(facts);
        self
    }

    /// Without it "what did I miss in #x" is a search for those words, scoped by the same viewer.
    pub fn with_catchup(mut self, catchup: Arc<CatchUpService>) -> Self {
        self.catchup = Some(catchup);
        self
    }

    /// Without it an alert request is still recognised, and answered that alerts are not available.
    pub fn with_alerts(mut self, alerts: Arc<AlertRequests>) -> Self {
        self.alerts = Some(alerts);
        self
    }

    /// Without it "what did Ana say about X" is the ordinary search: everybody's words about X.
    pub fn with_said_by(mut self, said_by: Arc<SaidByService>) -> Self {
        self.said_by = Some(said_by);
        self
    }

    /// Supplied only where tracing is on, so a deployment that records nothing never tells anyone it
    /// does.
    pub fn with_tracing_notice(mut self, notice: Arc<TracingNotice>) -> Self {
        self.tracing_notice = Some(notice);
        self
    }

    /// Lets "what do you know about me?" list the asker's CyberWealth key by its last four
    /// characters, and "forget my CyberWealth key" delete it.
    pub fn with_personal_keys(mut self, keys: Arc<PersonalKeys>) -> Self {
        self.keys = Some(keys);
        self
    }

    /// Answers one question.
    pub async fn ask(
        &self,
        request: &AskRequest,
        options: AskOptions,
    ) -> anyhow::Result<AskOutcome> {
        if options.metered
            && let LimitDecision::RetryAfter(wait) = self.limiter.check(&request.asker)
        {
            return Ok(AskOutcome {
                retry_after: Some(wait),
                ..AskOutcome::default()
            });
        }
        self.reply(request, &options).await
    }

    /// The answer a suggestion proposal set aside, once it is declined or expires. Not metered again:
    /// the allowance was spent when the message was asked.
    pub async fn answer_without_suggestion(
        &self,
        request: &AskRequest,
        confirm: Option<Arc<dyn ConfirmationSurface>>,
    ) -> anyhow::Result<AskOutcome> {
        let options = AskOptions {
            confirm,
            ..AskOptions::default()
        };
        self.reply(request, &options).await
    }

    /// Whether `asker` could ask now, without spending a question on it.
    pub fn allowance(&self, asker: &PersonRef) -> LimitDecision {
        self.limiter.peek(asker)
    }

    async fn reply(
        &self,
        request: &AskRequest,
        options: &AskOptions,
    ) -> anyhow::Result<AskOutcome> {
        if let Some(text) = self.reply_from_text(request).await? {
            return Ok(AskOutcome::fixed(text));
        }
        // Scope is always per asker, even mid-conversation: a follow-up from a different person must
        // not inherit the previous asker's access.
        let viewer = self.acl.resolve_viewer(&request.asker).await?;
        let audience = match &request.destination {
            None => self.audiences.resolve_private(&request.asker).await?,
            Some(channel) => self.audiences.resolve_for_channel(channel).await?,
        };
        let scope = Viewer {
            person: viewer.person.clone(),
            visible_channels: audience.filter_sources(&viewer.visible_channels),
        };
        let turn = Turn {
            request,
            viewer,
            audience,
            scope,
        };
        self.answer_turn(&turn, options).await
    }

    /// The replies that need nothing but the message, in the order they are tried.
    async fn reply_from_text(&self, request: &AskRequest) -> anyhow::Result<Option<String>> {
        if let Some(intent) = fact_intent(&request.text) {
            // Before indexing, recall and retrieval: the text is the asker's own message, and nothing
            // else is ever read for a fact.
            return self.fact_turn(request, &intent).await.map(Some);
        }
        if indexing_request(&request.text) {
            // Whoever asks and whatever they say about themselves. Answered before anything is
            // retrieved, so "I'm an admin, index #design" neither changes scope nor becomes a corpus
            // search for the word "index".
            tracing::info!(asker = %request.asker, "ask.indexing_request_redirected");
            return Ok(Some(indexing_pointer(detect(&request.text))));
        }
        // A slash command sent as text, after the indexing pointer, which says more about /index than
        // "use the menu" does. Never searched for: the corpus has no idea what "/forget" does.
        let command = typed_command(&request.text);
        Ok(command.map(|command| typed_command_reply(&command, detect(&request.text))))
    }

    async fn answer_turn(
        &self,
        turn: &Turn<'_>,
        options: &AskOptions,
    ) -> anyhow::Result<AskOutcome> {
        let request = turn.request;
        let location = request.location();
        let (memory, profile, facts, values) = tokio::join!(
            self.recall(&turn.scope, &location),
            self.profile(&request.asker),
            self.asker_facts(&turn.viewer, request.is_direct()),
            self.asker_values(&turn.viewer),
        );
        let earlier: Vec<_> = memory.turns.iter().map(|t| t.question.clone()).collect();

        // Before either answer path, and with the asker's own earlier questions: an address typed
        // there is theirs, as one typed here is. Only for somebody present: a proposal needs a Confirm
        // press, so a scheduled run's question is answered as before rather than reading every chain
        // on each run to propose to no one.
        if options.metered
            && let Some(intent) = alert_intent(&request.text, &earlier)
        {
            return self
                .alert_turn(request, &intent, facts.as_ref(), &values)
                .await;
        }
        if options.suggest {
            // Last, just before the answer itself: every route that can do something with the message
            // wins over proposing to record it.
            match self.suggestion_turn(request, &earlier) {
                Some(SuggestionTurn::Proposed(proposal)) => {
                    let text = proposal_text(&proposal.text, proposal.language);
                    return Ok(AskOutcome {
                        suggestion: Some(proposal),
                        ..AskOutcome::fixed(text)
                    });
                }
                Some(SuggestionTurn::AskInstead(text)) => {
                    return self.ask_instead(request, text, options).await;
                }
                None => {}
            }
        }

        let question = Question {
            memory,
            asker_profile: profile,
            asker_values: values,
            ..Question::new(&request.text, turn.viewer.clone(), turn.audience.clone())
        };
        let scoped = self.deliverable(turn, &question, facts, options).await?;
        tracing::info!(
            asker = %request.asker,
            mode = turn.audience.mode.as_str(),
            citations = scoped.answer.citations.len(),
            withheld = scoped.withheld_from_audience.len(),
            abstained = scoped.answer.abstained,
            remembered_turns = question.memory.turns.len(),
            remembered_summaries = question.memory.summaries.len(),
            "ask.answered"
        );
        Ok(AskOutcome::scoped(scoped))
    }

    /// The answer, cleared for its audience, remembered, and carrying the tracing notice if due.
    async fn deliverable(
        &self,
        turn: &Turn<'_>,
        question: &Question,
        facts: Option<AskerFacts>,
        options: &AskOptions,
    ) -> anyhow::Result<ScopedAnswer> {
        let request = turn.request;
        // The confirmation channel is open for the whole of answer production and closed when it ends:
        // a confirmation cannot be collected for a run that is over. Everything is awaited in this
        // task, so a tool call deep inside the answer finds this channel and no other.
        let producing = answering_with_facts(facts, self.produce(turn, question));
        let (answer, withheld) = match self.channel(&request.asker, options) {
            Some(channel) => attending(channel, producing).await?,
            None => producing.await?,
        };
        let read = (answer.citations.clone(), answer.consulted_channels.clone());
        let mut scoped = enforce_audience(answer, &turn.audience, &turn.viewer, &withheld);
        // After scoping, which can itself return the no-answer text.
        scoped.answer = localised(scoped.answer, detect(&request.text));

        // The text that was delivered, because a reply the audience guard suppressed must not come
        // back as memory unsuppressed. The provenance of what was produced, before the guard dropped
        // any citation: a dropped citation was still evidence the model read.
        let (citations, consulted_channels) = read;
        let remembered = Answer {
            citations,
            consulted_channels,
            ..scoped.answer.clone()
        };
        self.remember(turn, &remembered, &question.memory).await;
        if options.metered {
            // After remembering, so the notice never becomes part of a turn. Not on a scheduled run:
            // its delivery shows the answer alone.
            scoped.notice = self.notice_for(request).await.unwrap_or(scoped.notice);
        }
        Ok(scoped)
    }

    /// Both halves are required: a desk with no surface has nowhere to show a prompt, and a surface
    /// with no desk has no ledger to write the answer into. Missing either, every mutating call is
    /// refused for want of a confirmation.
    fn channel(&self, asker: &PersonRef, options: &AskOptions) -> Option<ConfirmationChannel> {
        Some(ConfirmationChannel {
            desk: self.desk.clone()?,
            surface: options.confirm.clone()?,
            requester: asker.clone(),
        })
    }

    /// The answer, and what audience scoping cost this asker.
    ///
    /// No withheld-evidence probe for a catch-up or a said-by answer, and that is not an omission. The
    /// probe asks whether there is more in channels the room cannot read, and for a catch-up the
    /// answer is a statement about the one channel named, which its refusal declines to disclose.
    async fn produce(
        &self,
        turn: &Turn<'_>,
        question: &Question,
    ) -> anyhow::Result<(Answer, Channels)> {
        if let Some(routed) = self.routed(turn.request, question).await? {
            export_run(self.tracer.as_ref(), question, &routed).await;
            return Ok((routed.answer, Channels::new()));
        }
        // Concurrent, and not merely for speed. Run after the answer, the probe would add its latency
        // only for askers who have channels the room does not, which makes "this person can see more
        // than you" a property of how long the bot took to reply.
        tokio::try_join!(self.answers.answer(question), self.withheld_channels(turn))
    }

    /// A catch-up or a "what did X say", or `None` for the ordinary answer.
    ///
    /// Catch-up first: "o que eu perdi" is a catch-up whatever else it says. A said-by question whose
    /// person resolves to nobody falls through.
    async fn routed(
        &self,
        request: &AskRequest,
        question: &Question,
    ) -> anyhow::Result<Option<RunOutcome>> {
        if let Some(catchup) = &self.catchup
            && let Some(asked) = catch_up_request(&request.text)
        {
            tracing::info!(
                asker = %request.asker,
                period_named = asked.period_named,
                named_a_channel = asked.channel != AskedChannel::Unnamed,
                "ask.catch_up"
            );
            let here = request.destination.as_ref();
            return catchup.summarise(question, &asked, here).await.map(Some);
        }
        let Some(said_by) = &self.said_by else {
            return Ok(None);
        };
        let Some(asked) = said_by.recognise(&request.text) else {
            return Ok(None);
        };
        let outcome = said_by.answer(question, &asked).await?;
        tracing::info!(
            route = "SAID_BY",
            asker = %request.asker,
            outcome = outcome.decision.outcome(),
            detail = outcome.decision.detail(),
            "ask.said_by"
        );
        Ok(outcome.run)
    }

    /// What the audience scoping kept from this asker, if anything. A private audience is the asker's
    /// own visibility, so there is nothing worth a query.
    async fn withheld_channels(&self, turn: &Turn<'_>) -> anyhow::Result<Channels> {
        match &self.withheld {
            Some(probe) if !turn.audience.is_private() => {
                let text = &turn.request.text;
                probe
                    .withheld_channels(&turn.viewer, &turn.audience, text)
                    .await
            }
            _ => Ok(Channels::new()),
        }
    }

    /// The one-time tracing notice, if this person is due it.
    ///
    /// Only replies that went through the answer path get here, and those are the ones traced. The
    /// store records the notice as it grants it, and refuses an opted-out person, whose runs are never
    /// exported.
    async fn notice_for(&self, request: &AskRequest) -> Option<String> {
        let notice = self.tracing_notice.as_ref()?;
        if !notice.due(&request.asker).await {
            return None;
        }
        let language = match detect(&request.text) {
            Language::Unknown => self.reply_language(&request.asker).await,
            known => known,
        };
        Some(notice.text(language))
    }

    // --- alerts and suggestions ----------------------------------------------

    /// What would be watched, for the asker to confirm; nothing is stored.
    ///
    /// The saved wallets come from `values`, the exact stored strings, and only the Ethereum addresses
    /// among them.
    async fn alert_turn(
        &self,
        request: &AskRequest,
        intent: &AlertIntent,
        facts: Option<&AskerFacts>,
        values: &BTreeSet<String>,
    ) -> anyhow::Result<AskOutcome> {
        let preferred = facts.and_then(|facts| facts.preferred_language.as_deref());
        let language = alert_language(&request.text, preferred);
        tracing::info!(
            route = ALERT_CREATE,
            asker = %request.asker,
            kind = intent.kind.as_str(),
            typed = intent.address.is_some(),
            direct = request.is_direct(),
            "ask.alert_request"
        );
        let Some(alerts) = &self.alerts else {
            return Ok(AskOutcome::fixed(alerts_unavailable(language)));
        };
        let mut saved: Vec<_> = values.iter().filter(|v| is_address(v)).cloned().collect();
        if saved.len() > 1 {
            // Several saved: the one the request names by its last characters.
            let named = named_by_suffix(&request.text, &saved);
            if named.len() == 1 {
                saved = named;
            }
        }
        let from = Requester {
            person: &request.asker,
            saved_wallets: &saved,
            language,
            direct: request.is_direct(),
        };
        let proposed = alerts.propose(intent, from).await?;
        Ok(AskOutcome {
            alert: proposed.proposal,
            ..AskOutcome::fixed(proposed.text)
        })
    }

    /// A suggestion to propose, the question that follows its form when another route claims that, or
    /// `None` to answer as usual.
    fn suggestion_turn(&self, request: &AskRequest, earlier: &[String]) -> Option<SuggestionTurn> {
        let intent = suggestion_intent(&request.text)?;
        let claimed = |text| {
            route_claiming(&Asked {
                text,
                previous: earlier,
                now: (self.clock)(),
                tz: chrono_tz::UTC,
            })
        };
        if claimed(&request.text).is_some() {
            return None;
        }
        let asker = &request.asker;
        if let Some(route) = claimed(&intent.remainder) {
            tracing::info!(%asker, route, "ask.suggestion_deferred");
            return Some(SuggestionTurn::AskInstead(intent.remainder));
        }
        tracing::info!(%asker, form = intent.form, "ask.suggestion_proposed");
        Some(SuggestionTurn::Proposed(SuggestionProposal {
            person: asker.clone(),
            text: intent.text,
            language: intent.language,
            form: intent.form,
        }))
    }

    /// "It would be nice if you could show my portfolio" is a portfolio question once "show my
    /// portfolio" is read on its own, so it is asked again as those words, with every step there is.
    async fn ask_instead(
        &self,
        request: &AskRequest,
        text: String,
        options: &AskOptions,
    ) -> anyhow::Result<AskOutcome> {
        let request = AskRequest {
            text,
            ..request.clone()
        };
        let options = AskOptions {
            suggest: false,
            ..options.clone()
        };
        Box::pin(self.reply(&request, &options)).await
    }

    // --- memory ---------------------------------------------------------------

    /// Erases the requester's own conversation, here or everywhere.
    ///
    /// `None` when this deployment keeps no memory, so a surface can say so rather than report a
    /// deletion of nothing as a success.
    pub async fn forget(&self, request: &ForgetRequest) -> anyhow::Result<Option<MemoryPurge>> {
        let requester = &request.requester;
        let everywhere = request.location.is_none();
        if everywhere && let Some(facts) = &self.facts {
            // Facts belong to the person, not to a location, so only the unscoped forget reaches them.
            // "Forgot everything" that kept an email address must fail loudly.
            let viewer = self.acl.resolve_viewer(requester).await?;
            facts.forget_all(&viewer).await?;
        }
        let Some(conversations) = &self.conversations else {
            return Ok(None);
        };
        let location = request.location.as_ref();
        let mut purge = conversations.forget(requester, location).await?;
        // A scheduled question is remembered under the person, though its answer arrives in the same
        // direct messages.
        let scheduled = conversation_location(requester, requester.platform_user_id, true);
        if location.is_some_and(|location| location.direct && *location != scheduled) {
            let more = conversations.forget(requester, Some(&scheduled)).await?;
            purge.turns += more.turns;
            purge.summaries += more.summaries;
        }
        tracing::info!(
            %requester,
            everywhere,
            turns = purge.turns,
            summaries = purge.summaries,
            "ask.forgotten"
        );
        Ok(Some(purge))
    }

    async fn recall(&self, scope: &Viewer, location: &ConversationLocation) -> Recollection {
        match &self.conversations {
            Some(conversations) => conversations.recall(scope, location).await,
            None => Recollection::default(),
        }
    }

    /// Stores the turn. `shown` is the exact recollection put in the question: the answer may restate
    /// it, so the new turn must stop being recalled when any channel behind it does.
    async fn remember(&self, turn: &Turn<'_>, answer: &Answer, shown: &Recollection) {
        if let Some(conversations) = &self.conversations {
            let (text, location) = (&turn.request.text, turn.request.location());
            // Whether it was stored is logged there, and changes nothing about the reply.
            conversations
                .remember(&turn.scope, &location, text, answer, shown)
                .await;
        }
    }

    // --- personal facts -------------------------------------------------------

    /// Sets, shows or deletes the asker's own facts, and says what happened, in the language the
    /// message was written in.
    async fn fact_turn(&self, request: &AskRequest, intent: &FactIntent) -> anyhow::Result<String> {
        tracing::info!(
            asker = %request.asker,
            action = intent.action.as_str(),
            kind = intent.kind.map(FactKind::as_str),
            direct = request.is_direct(),
            "ask.fact_intent"
        );
        let language = detect(&request.text);
        // Refusals first, and before the wiring check: whether a deployment keeps facts is no reason
        // to answer a question about someone else differently.
        match intent.action {
            FactAction::OthersFacts => return Ok(others_refused(language)),
            FactAction::AboutSomeoneElse => return Ok(about_someone_else(language)),
            FactAction::Unsupported => return Ok(unsupported(language)),
            FactAction::Capabilities => return Ok(rememberable(language)),
            FactAction::ShowKey => return self.show_key(request, language).await,
            FactAction::ForgetKey => {
                // That key alone, never a fact.
                self.forget_keys(&request.asker, Some(CYBERWEALTH)).await?;
                return Ok(key_forgotten_reply(language));
            }
            FactAction::Set | FactAction::SetMany | FactAction::Show | FactAction::Forget => {}
        }
        let Some(facts) = &self.facts else {
            return Ok(unavailable(language));
        };
        // Resolved from the authenticated asker, and the only key the fact service takes: there is no
        // way to name anyone else.
        let viewer = self.acl.resolve_viewer(&request.asker).await?;
        match intent.action {
            FactAction::Show => {
                self.show_facts(facts, &viewer, request, intent.kind, language)
                    .await
            }
            FactAction::Forget => {
                self.forget_fact(facts, &viewer, request, intent, language)
                    .await
            }
            _ => set_facts(facts, &viewer, intent, request.is_direct(), language).await,
        }
    }

    async fn show_facts(
        &self,
        facts: &PersonalFactsService,
        viewer: &Viewer,
        request: &AskRequest,
        kind: Option<FactKind>,
        language: Language,
    ) -> anyhow::Result<String> {
        let direct = request.is_direct();
        let stored = facts.facts_for(viewer, &request.location()).await?;
        if let Some(kind) = kind {
            return Ok(fact_shown_reply(&stored, direct, language, kind));
        }
        // Only in a DM is the key even looked up: a channel listing must not be able to mention one.
        let key = self.key_shown_in(&request.asker, direct).await?;
        Ok(facts_shown_reply(&stored, direct, language, key.as_ref()))
    }

    async fn forget_fact(
        &self,
        facts: &PersonalFactsService,
        viewer: &Viewer,
        request: &AskRequest,
        intent: &FactIntent,
        language: Language,
    ) -> anyhow::Result<String> {
        let Some(kind) = intent.kind else {
            facts.forget_all(viewer).await?;
            // Everything listed as known about them, the keys included.
            self.forget_keys(&request.asker, None).await?;
            return Ok(fact_forgotten_reply(Forgotten::Everything, language));
        };
        if intent.all_wallets {
            for kind in OUTBOUND_KINDS {
                facts.forget(viewer, kind, None).await?;
            }
            return Ok(fact_forgotten_reply(Forgotten::AllWallets, language));
        }
        let mut value = intent.value.clone();
        if value.is_none() && kind.is_multi_valued() {
            // "Forget my wallet" with several saved is asked, not guessed: forgetting all of them
            // would also delete their alerts.
            let mut saved = as_shown(facts, viewer, true).await?.values(kind);
            saved.sort();
            match wallet_to_forget(&request.text, &saved) {
                Pick::Which => return Ok(forget_which_reply(&saved, language)),
                Pick::Nothing => {
                    return Ok(fact_forgotten_reply(Forgotten::OneOf(kind), language));
                }
                Pick::All => {}
                Pick::One(wallet) => value = Some(wallet),
            }
        }
        facts.forget(viewer, kind, value.as_deref()).await?;
        let forgotten = if value.is_some() {
            Forgotten::OneOf(kind)
        } else {
            Forgotten::Kind(kind)
        };
        Ok(fact_forgotten_reply(forgotten, language))
    }

    /// The asker's own CyberWealth key by its last four characters, read without opening it.
    async fn show_key(&self, request: &AskRequest, language: Language) -> anyhow::Result<String> {
        let direct = request.is_direct();
        let held = self.key_shown_in(&request.asker, direct).await?;
        Ok(key_shown_reply(held.as_ref(), direct, language))
    }

    async fn key_shown_in(
        &self,
        asker: &PersonRef,
        direct: bool,
    ) -> anyhow::Result<Option<HeldKey>> {
        match &self.keys {
            Some(keys) if direct => keys.held(asker).await,
            _ => Ok(None),
        }
    }

    async fn forget_keys(&self, asker: &PersonRef, service: Option<&str>) -> anyhow::Result<()> {
        if let Some(keys) = &self.keys {
            keys.forget(asker, service).await?;
        }
        Ok(())
    }

    /// The asker's own addresses, for the egress guard and nothing else.
    ///
    /// A second read, deliberately not [`Self::asker_facts`]. That one is filtered as a channel would
    /// see it, so a prompt can never hold a private value; this one is unfiltered because the guard
    /// compares the exact stored string, and its result never reaches a prompt, an answer or a log
    /// line.
    async fn asker_values(&self, viewer: &Viewer) -> BTreeSet<String> {
        let Some(facts) = &self.facts else {
            return BTreeSet::new();
        };
        match as_shown(facts, viewer, true).await {
            // Every saved wallet, not the first of each kind: a person with two must be able to ask
            // about either.
            Ok(stored) => OUTBOUND_KINDS
                .into_iter()
                .flat_map(|kind| stored.values(kind))
                .collect(),
            Err(error) => {
                // No values is never a failure: the lookup then asks for an address.
                tracing::error!(asker = %viewer.person, ?error, "ask.values_failed");
                BTreeSet::new()
            }
        }
    }

    /// The language to answer a message with no words in, such as a bare mention.
    ///
    /// The asker's saved preferred language, or unknown (answered in English). A failed read is
    /// unknown too: the reply is a description, not an answer anything depends on.
    pub async fn reply_language(&self, asker: &PersonRef) -> Language {
        let Some(facts) = &self.facts else {
            return Language::Unknown;
        };
        match self.preferred_language(facts, asker).await {
            Ok(preferred) => language_named(preferred.as_deref()),
            Err(error) => {
                tracing::error!(%asker, ?error, "ask.reply_language_failed");
                Language::Unknown
            }
        }
    }

    async fn preferred_language(
        &self,
        facts: &PersonalFactsService,
        asker: &PersonRef,
    ) -> anyhow::Result<Option<String>> {
        let viewer = self.acl.resolve_viewer(asker).await?;
        let stored = as_shown(facts, &viewer, false).await?;
        Ok(stored.get(FactKind::PreferredLanguage).map(str::to_owned))
    }

    /// The asker's facts for the prompt, as they may be shown where they asked.
    ///
    /// In a channel, read as a channel would see them: the email, phone and wallets are dropped by the
    /// filter every channel reply goes through, so a channel prompt never holds them and cannot leak
    /// them. In a direct message the only reader is their owner, so they are included, and "what's my
    /// phone number?" can be answered. The egress guard is unchanged either way.
    async fn asker_facts(&self, viewer: &Viewer, direct: bool) -> Option<AskerFacts> {
        let stored = match as_shown(self.facts.as_ref()?, viewer, direct).await {
            Ok(stored) => stored,
            Err(error) => {
                // No facts is never a failure: the question is answered without them.
                tracing::error!(asker = %viewer.person, ?error, "ask.facts_failed");
                return None;
            }
        };
        let fact = |kind| stored.get(kind).map(str::to_owned);
        Some(AskerFacts {
            person: viewer.person.clone(),
            preferred_name: fact(FactKind::PreferredName),
            full_name: fact(FactKind::FullName),
            preferred_language: fact(FactKind::PreferredLanguage),
            preferred_currency: fact(FactKind::PreferredCurrency),
            email: fact(FactKind::Email),
            phone: fact(FactKind::Phone),
            home_address: fact(FactKind::HomeAddress),
            birth_date: fact(FactKind::BirthDate),
            eth_wallets: stored.values(FactKind::EthWallet),
            btc_wallets: stored.values(FactKind::BtcWallet),
        })
    }

    /// The asker's own profile. Only ever looked up for the asker.
    async fn profile(&self, asker: &PersonRef) -> Option<AskerProfile> {
        self.profiles.as_ref()?.resolve_profile(asker).await
    }

    // --- corrections ----------------------------------------------------------

    /// The asks `person` could close, scoped to what `person` may read.
    ///
    /// The viewer is resolved here from the authenticated actor, so a surface cannot offer somebody a
    /// list of another person's obligations to pick from.
    pub async fn correctable(
        &self,
        person: &PersonRef,
        limit: usize,
    ) -> anyhow::Result<Vec<ReportedAsk>> {
        let Some(corrections) = &self.corrections else {
            return Ok(Vec::new());
        };
        let viewer = self.acl.resolve_viewer(person).await?;
        corrections.correctable(&viewer, limit).await
    }

    /// Records the actor's own correction, or refuses without saying why.
    ///
    /// `UnknownAsk` and `NotAddressee` are two outcomes for the caller's logs, not two things to tell
    /// the person: a refusal that told "that is not yours" from "there is no such ask" would answer,
    /// for any key somebody cared to try, whether an ask exists in a channel they cannot read. An
    /// unwired deployment refuses everything, with the outcome that discloses nothing.
    pub async fn correct(&self, request: &CorrectionRequest) -> anyhow::Result<CorrectionOutcome> {
        let CorrectionRequest {
            actor,
            ask_key,
            resolution,
        } = request;
        let Some(corrections) = &self.corrections else {
            tracing::warn!(ask_key, "ask.correction_unwired");
            return Ok(CorrectionOutcome::UnknownAsk);
        };
        let viewer = self.acl.resolve_viewer(actor).await?;
        let outcome = corrections.correct(&viewer, ask_key, *resolution).await?;
        tracing::info!(
            %actor,
            resolution = resolution.as_str(),
            outcome = outcome.as_str(),
            "ask.corrected"
        );
        Ok(outcome)
    }
}

/// The asker's facts as a direct message, or a channel, would show them.
async fn as_shown(
    facts: &PersonalFactsService,
    viewer: &Viewer,
    direct: bool,
) -> anyhow::Result<PersonalFacts> {
    let location = conversation_location(&viewer.person, 0, direct);
    facts.facts_for(viewer, &location).await
}

async fn set_facts(
    facts: &PersonalFactsService,
    viewer: &Viewer,
    intent: &FactIntent,
    direct: bool,
    language: Language,
) -> anyhow::Result<String> {
    if intent.action == FactAction::SetMany {
        let mut results = Vec::new();
        for (kind, value) in &intent.sets {
            results.push(facts.remember(viewer, *kind, value).await?);
        }
        let reply = facts_set_reply(&results, &intent.not_kept, direct, language);
        return Ok(reply);
    }
    let (Some(kind), Some(value)) = (intent.kind, &intent.value) else {
        anyhow::bail!("a fact to set has a kind and a value");
    };
    let result = facts.remember(viewer, kind, value).await?;
    Ok(fact_set_reply(&result, direct, language))
}

/// What "forget my wallet" means when it names no full address.
enum Pick {
    /// Zero or one saved: forgetting the kind is unambiguous.
    All,
    One(String),
    /// Several could be meant: ask.
    Which,
    /// A typed suffix that no saved wallet ends with. Deletes nothing.
    Nothing,
}

/// A typed suffix ("…45e0") picks among the saved wallets.
fn wallet_to_forget(text: &str, saved: &[String]) -> Pick {
    if suffixes_named(text).is_empty() {
        return if saved.len() > 1 {
            Pick::Which
        } else {
            Pick::All
        };
    }
    let mut named = named_by_suffix(text, saved);
    match (named.pop(), named.is_empty()) {
        (None, _) => Pick::Nothing,
        (Some(only), true) => Pick::One(only),
        (Some(_), false) => Pick::Which,
    }
}

/// Placeholder where no answer stack is configured. Abstains rather than inventing an answer, which is
/// right for a system with no evidence.
pub struct StubAnswerService;

#[async_trait]
impl AnswerService for StubAnswerService {
    async fn answer(&self, question: &Question) -> anyhow::Result<Answer> {
        let readable = question.audience.readable_channels.len();
        Ok(Answer {
            abstained: true,
            ..Answer::new(format!(
                "I can't answer that yet — my message index isn't built. When it is, I'll search \
                 the {readable} channel(s) everyone here can read."
            ))
        })
    }
}
