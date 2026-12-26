//! The answer service: one contract, two ways of producing it.
//!
//! It routes, runs, and records, and does nothing else. Both paths derive their viewer from the
//! question's audience through [`retrieval_viewer`](super::scope::retrieval_viewer), and neither
//! accepts one from outside.
//!
//! A question asked mid-conversation goes to the loop: "and last month?" reads like a single lookup,
//! and only the loop has a planner that can spell its subject out.
//!
//! Some questions never reach the corpus:
//!
//! - a request to add or change an MCP server is refused and pointed at the admin console;
//! - a current price goes to the market tools only, because a message quoting a price is not one;
//! - the time is read from the clock, and a wallet from the chain;
//! - an explicit "search the web for" goes to external sources only.
//!
//! Everything else is corpus first. External sources are consulted only when the critic did not find
//! the corpus evidence sufficient, so a question the team's own conversations answer never leaves
//! the server.
use std::{collections::BTreeSet, num::NonZeroU32, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::{
    agent_loop::ReasoningLoop,
    budgets::Budget,
    contract::{
        AnswerPath, Decision, LoggingRunRecorder, RunAnswerService, RunOutcome, RunRecord,
        RunRecorder, RunStatus, TerminalCause,
    },
    features,
    fixed::{CorrectiveDriver, FixedPath},
    ports::{ChatModel, ExternalTool, Planner, RetrievalTool, Synthesizer, ToolSurface},
    stages::{ModelCritic, ModelPlanner, ModelSynthesizer},
};
use crate::{
    app::{
        clock::{Clock, system_clock},
        egress::{
            CHAIN_BALANCES_PROVIDER, DEFI_POSITIONS_PROVIDER, ISO_4217_CODES,
            MARKET_CRYPTO_PROVIDER, MARKET_FX_PROVIDER, MARKET_INDEX_PROVIDER,
        },
        language::{Language, detect},
        routing::{
            MarketKind, MarketQuestion, Route, RoutingDecision, asker_typed_address, classify,
            explicit_web_search, market_follow_up, market_question, mcp_change_request,
            time_question,
        },
        routing_crypto::{CryptoQuery, CryptoRoute, crypto_route},
    },
    domain::{
        chain::{is_address, named_by_suffix, suffix_list},
        identity::Channels,
    },
    ports::answers::{Answer, Question},
};

/// Decision name recorded when earlier turns send a question to the loop. Separate from the
/// classifier's own `route`, so a record still says what the words alone would have chosen.
pub const CONVERSATION_ROUTE: &str = "conversation_route";

/// Decision name for a question sent past the corpus before any retrieval.
pub const EXTERNAL_ROUTE: &str = "external_route";

pub const ESCALATION: &str = "escalation";

pub const MARKET_SERVERS: [&str; 3] = [
    MARKET_CRYPTO_PROVIDER,
    MARKET_FX_PROVIDER,
    MARKET_INDEX_PROVIDER,
];
pub const CHAIN_SERVERS: [&str; 1] = [CHAIN_BALANCES_PROVIDER];
pub const DEFI_SERVERS: [&str; 1] = [DEFI_POSITIONS_PROVIDER];

pub const MCP_CHANGE_REFUSAL: &str = "I can't add, remove or change MCP servers from chat. \
     Connecting a server widens what I can reach, so it's done by an operator in the admin \
     console, where the change is authenticated and recorded.";

pub const MARKET_UNAVAILABLE: &str = "I couldn't get a current figure from market data just now, \
     and I won't give an older one or a price quoted in a channel instead. Try again in a moment.";

/// Put in front of the figure when a price question asks what to do. The market answer is the
/// adapter's own figure lines, so this is the whole of what is said about the "should I".
pub const NO_ADVICE: &str = "I don't give buy, sell or hold recommendations. Here is the current \
     figure, for you to decide with:";

/// Said when somebody asks about a wallet without naming one. An answer, not a search: no channel
/// holds a live balance.
pub const WALLET_ADDRESS_MISSING: &str = "Which wallet? Give me the address (it starts with `0x`) \
     and I'll check Ethereum, Base and Arbitrum.\nI can only look up an address you type here - \
     not one I found in a channel.";

/// Followed by the saved wallets' last characters. Asked rather than guessed: a balance read from
/// the wrong wallet is a confident wrong answer about somebody's money.
pub const WHICH_SAVED_WALLET: &str = "You have several wallets saved, and this reads one. Which? \
     Ask again with its last four characters (like `what's my wallet balance …1a2b?`), or with the \
     address:";

/// Distinct from "holds nothing", deliberately: an unreachable endpoint reported as an empty wallet
/// is the one wrong answer somebody would act on.
pub const WALLET_UNAVAILABLE: &str = "I couldn't read that address just now - the chain endpoints \
     didn't answer. Try again in a moment.";

/// A whole-run allowance, not a per-sub-question one: a plan with more steps than attempts stops
/// early and says so.
pub const LOOP_BUDGET: Budget = Budget {
    max_attempts: NonZeroU32::new(6).expect("not zero"),
    max_model_calls: 16,
    max_tool_calls: 24,
    ..Budget::DEFAULT
};

/// Which of the offered tools a question sent past the corpus may use, and how it is answered.
#[derive(Clone, Copy, Debug, Default)]
pub struct ExternalScope<'a> {
    /// Narrows the offer to these servers' tools.
    pub servers: Option<&'a [&'a str]>,
    /// Narrows it to one server-qualified tool, when the route knows which the question is for.
    pub tool: Option<&'a str>,
    /// Answers with the result's own figure lines instead of a model's paraphrase of them.
    pub verbatim: bool,
}

impl ExternalScope<'_> {
    pub fn admits(&self, tool: &ExternalTool) -> bool {
        let server = self
            .servers
            .is_none_or(|servers| servers.contains(&tool.server.as_str()));
        server && self.tool.is_none_or(|name| name == tool.qualified_name)
    }
}

/// The path that answers from the corpus without planning.
#[async_trait]
pub trait CorpusPath: Send + Sync {
    async fn run(&self, question: &Question) -> anyhow::Result<RunOutcome>;
}

/// The path that plans, and the only one with a way outside.
#[async_trait]
pub trait LoopPath: Send + Sync {
    /// Whether this loop has any external tool to try.
    fn can_reach_outside(&self) -> bool;

    /// Plans, gathers and answers; with `consult_outside`, tries one tool first.
    ///
    /// Without it this is the corpus-first pass. A tool chosen before retrieval cannot know whether
    /// the corpus will answer, so the service comes back with tools only when the critic finds the
    /// evidence wanting.
    async fn run(&self, question: &Question, consult_outside: bool) -> anyhow::Result<RunOutcome>;

    /// Answers from outside sources only; the corpus is not searched, so no window can be cited.
    ///
    /// Every guard of the ordinary call still applies, and the call is held to the narrowed offer.
    async fn run_external(
        &self,
        question: &Question,
        scope: &ExternalScope<'_>,
    ) -> anyhow::Result<RunOutcome>;
}

/// What one chain label may reach, and the decision and feature it is recorded as.
///
/// Narrowed to these servers, and to one tool where the label names one, so a wallet question cannot
/// end up searching the web instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainHandler {
    pub servers: &'static [&'static str],
    pub tool: Option<&'static str>,
    pub decision: &'static str,
    pub feature: &'static str,
}

/// One row per chain label. The route decides what is read; the model only copies the address into
/// the call.
pub fn chain_handler(route: CryptoRoute) -> ChainHandler {
    let defi = |tool, decision, feature| ChainHandler {
        servers: &DEFI_SERVERS,
        tool: Some(tool),
        decision,
        feature,
    };
    match route {
        CryptoRoute::WalletActivity => defi(
            "defi_positions:wallet_activity",
            "wallet_activity",
            features::WALLET_ACTIVITY,
        ),
        CryptoRoute::Portfolio => defi(
            "defi_positions:portfolio_summary",
            "portfolio",
            features::PORTFOLIO,
        ),
        CryptoRoute::DefiLiquidity => defi(
            "defi_positions:liquidity_positions",
            "defi_liquidity",
            features::DEFI_POSITIONS,
        ),
        CryptoRoute::DefiLending => defi(
            "defi_positions:lending_positions",
            "defi_lending",
            features::DEFI_POSITIONS,
        ),
        CryptoRoute::DefiBoth => defi(
            "defi_positions:defi_positions",
            "defi_both",
            features::DEFI_POSITIONS,
        ),
        CryptoRoute::WalletBalance => ChainHandler {
            servers: &CHAIN_SERVERS,
            tool: None,
            decision: "wallet",
            feature: features::WALLET_BALANCE,
        },
    }
}

/// The feature each kind of market figure is counted as.
pub fn market_feature(kind: MarketKind) -> &'static str {
    match kind {
        MarketKind::Crypto | MarketKind::Index => features::MARKET_PRICE,
        MarketKind::Conversion => features::MARKET_OTHER,
    }
}

/// The feature a corpus run is counted as, by the route it finally took.
pub fn corpus_feature(route: Route) -> &'static str {
    match route {
        Route::Fixed => features::CORPUS_FIXED,
        Route::Loop => features::CORPUS_LOOP,
    }
}

pub type Classifier = Arc<dyn Fn(&str) -> RoutingDecision + Send + Sync>;

/// Classify, answer by the chosen path, record what happened.
pub struct ReasoningAnswerService {
    fixed: Arc<dyn CorpusPath>,
    loop_: Arc<dyn LoopPath>,
    recorder: Arc<dyn RunRecorder>,
    classify: Classifier,
    clock: Clock,
}

impl ReasoningAnswerService {
    /// Routes lexically, records to the log and reads the wall clock.
    pub fn new(fixed: Arc<dyn CorpusPath>, loop_: Arc<dyn LoopPath>) -> Self {
        Self {
            fixed,
            loop_,
            recorder: Arc::new(LoggingRunRecorder),
            classify: Arc::new(classify),
            clock: system_clock(),
        }
    }

    #[must_use]
    pub fn with_recorder(mut self, recorder: Arc<dyn RunRecorder>) -> Self {
        self.recorder = recorder;
        self
    }

    #[must_use]
    pub fn with_classifier(mut self, classifier: Classifier) -> Self {
        self.classify = classifier;
        self
    }

    #[must_use]
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    fn recorded(&self, mut outcome: RunOutcome, mut decisions: Vec<Decision>) -> RunOutcome {
        decisions.append(&mut outcome.record.decisions);
        outcome.record.decisions = decisions;
        self.recorder.record(&outcome.record);
        outcome
    }

    /// Corpus first, whichever path; the tools come after, if the evidence falls short.
    async fn answer_from_corpus(
        &self,
        question: &Question,
        mut route: Route,
        decisions: &mut Vec<Decision>,
    ) -> anyhow::Result<RunOutcome> {
        if route == Route::Fixed && !question.memory.is_empty() {
            route = Route::Loop;
            decisions.push(
                Decision::driver(CONVERSATION_ROUTE, route.as_str())
                    .with_detail("permitted_memory_present"),
            );
        }
        let outcome = match route {
            Route::Loop => self.loop_.run(question, false).await?,
            Route::Fixed => self.fixed.run(question).await?,
        };
        let outcome = outcome.named(corpus_feature(route));
        // On the critic's judgement, not only on abstention: from loosely related messages the fixed
        // path answers in part, and a general question would get a colleague's tangent.
        let Some(shortfall) = shortfall(&outcome) else {
            return Ok(outcome);
        };
        if !self.loop_.can_reach_outside() {
            return Ok(outcome);
        }
        let reason = format!("{}_{shortfall}_trying_external_tools", route.as_str());
        decisions.push(Decision::driver(ESCALATION, reason));
        let escalated = self.loop_.run(question, true).await?;
        if improves_on(&outcome, &escalated) {
            return Ok(escalated.named(features::FEDERATION));
        }
        Ok(outcome)
    }

    /// The questions the corpus must not answer, answered without it.
    ///
    /// Checked in order of what is at stake: a request to widen the agent's reach is refused before
    /// anything else could act on it, and a price question outranks a web request because "search
    /// the web for the BTC price" is still a price question with a better source.
    async fn answer_outside_corpus(
        &self,
        question: &Question,
    ) -> anyhow::Result<Option<(Decision, RunOutcome)>> {
        let text = &question.text;
        if mcp_change_request(text) {
            tracing::info!(route = "mcp_change_refused", "reasoning.external_route");
            let refused = refusal(MCP_CHANGE_REFUSAL, features::FEDERATION);
            return Ok(Some((external("mcp_change_refused"), refused)));
        }
        if let Some((market, asked)) = market_request(question) {
            return self.market_route(market, &asked).await.map(Some);
        }
        if time_question(text) {
            // Answered from the clock with no model call: a model asked to repeat the date could
            // only get it wrong.
            tracing::info!(route = "time", "reasoning.external_route");
            let now = current_time_answer(detect(text), (self.clock)());
            return Ok(Some((external("time"), refusal(now, features::TIME))));
        }
        if let Some(chain) = crypto_route(text, &earlier_questions(question)) {
            return self.chain_route(question, chain).await.map(Some);
        }
        if explicit_web_search(text) {
            tracing::info!(route = "explicit_web_search", "reasoning.external_route");
            let scope = ExternalScope::default();
            let outcome = self.loop_.run_external(question, &scope).await?;
            let route = external("explicit_web_search");
            return Ok(Some((route, outcome.named(features::WEB_SEARCH))));
        }
        Ok(None)
    }

    async fn market_route(
        &self,
        market: MarketQuestion,
        asked: &Question,
    ) -> anyhow::Result<(Decision, RunOutcome)> {
        let scope = ExternalScope {
            servers: Some(&MARKET_SERVERS),
            verbatim: true,
            ..ExternalScope::default()
        };
        let mut outcome = self.loop_.run_external(asked, &scope).await?;
        let answer = &mut outcome.answer;
        if answer.abstained {
            answer.text = MARKET_UNAVAILABLE.into();
        }
        if market.advisory {
            answer.text = format!("{NO_ADVICE}\n{}", answer.text);
        }
        let kind = market.kind.as_str();
        tracing::info!(route = "market", kind, "reasoning.external_route");
        Ok((
            external(format!("market_{kind}")),
            outcome.named(market_feature(market.kind)),
        ))
    }

    /// A chain lookup, answered from the chain and never the corpus: a channel message about a
    /// wallet is a record of what somebody said.
    ///
    /// The addresses are the ones typed, carried from the asker's own earlier question, or their
    /// saved wallet; with none of those the answer is a request for one.
    async fn chain_route(
        &self,
        question: &Question,
        query: CryptoQuery,
    ) -> anyhow::Result<(Decision, RunOutcome)> {
        let handler = chain_handler(query.route);
        let label = query.route.as_str();
        let lookup = lookup_addresses(question, &query);
        if !lookup.choose_from.is_empty() {
            tracing::info!(route = "wallet_choose", label, "reasoning.external_route");
            let saved = suffix_list(&lookup.choose_from);
            let which = refusal(format!("{WHICH_SAVED_WALLET}\n{saved}"), handler.feature);
            return Ok((external("wallet_choose"), which));
        }
        if lookup.addresses.is_empty() {
            tracing::info!(
                route = "wallet_no_address",
                label,
                "reasoning.external_route"
            );
            let missing = refusal(WALLET_ADDRESS_MISSING, handler.feature);
            return Ok((external("wallet_address_missing"), missing));
        }
        // "A carteira que eu acabei de passar": the earlier question, which is the asker's own
        // words, is what is asked and rooted against.
        let text = query.asked.as_deref().unwrap_or(&question.text);
        let asked = Question {
            text: spelled_out(text, &lookup.addresses),
            ..question.clone()
        };
        let scope = ExternalScope {
            servers: Some(handler.servers),
            tool: handler.tool,
            verbatim: true,
        };
        let mut outcome = self.loop_.run_external(&asked, &scope).await?;
        if outcome.answer.abstained {
            outcome.answer.text = WALLET_UNAVAILABLE.into();
        }
        tracing::info!(
            route = handler.decision,
            label,
            carried = query.carried,
            address_source = lookup.source,
            wallets = lookup.addresses.len(),
            "reasoning.external_route"
        );
        Ok((external(handler.decision), outcome.named(handler.feature)))
    }
}

#[async_trait]
impl RunAnswerService for ReasoningAnswerService {
    /// Every record leaves here named by its feature. The trace is exported by the outermost answer
    /// service ([`TracedAnswerService`](super::tracing::TracedAnswerService)).
    async fn answer_run(&self, question: &Question) -> anyhow::Result<RunOutcome> {
        let routing = (self.classify)(&question.text);
        // Routing is lexical, so this records zero model calls.
        let route =
            Decision::classifier("route", routing.route.as_str()).with_detail(routing.reason());
        let mut decisions = vec![route];
        if let Some((decision, outcome)) = self.answer_outside_corpus(question).await? {
            decisions.push(decision);
            return Ok(self.recorded(outcome, decisions));
        }
        let outcome = self
            .answer_from_corpus(question, routing.route, &mut decisions)
            .await?;
        Ok(self.recorded(outcome, decisions))
    }
}

/// What the date and time are, said in the asker's language. UTC and labelled.
pub fn current_time_answer(language: Language, now: DateTime<Utc>) -> String {
    let stamp = now.format("%A %d %B %Y, %H:%M");
    match language {
        Language::Portuguese => format!("Agora são **{stamp} UTC**."),
        _ => format!("It is **{stamp} UTC**."),
    }
}

/// The wallets to read, or, with several saved and none chosen, the saved ones to choose between.
#[derive(Debug, Default)]
struct Lookup {
    addresses: Vec<String>,
    choose_from: Vec<String>,
    /// For the log: "typed" in this question, "carried" from an earlier chain question,
    /// "asker_typed" earlier in this conversation, "saved", or "" for none.
    source: &'static str,
}

/// Whose wallets to read, or which saved one to choose.
///
/// With nothing typed, carried or saved, the latest address the asker typed in this conversation:
/// their own earlier words, recalled for them in this location only, so another person's message or
/// retrieved content is never a source.
fn lookup_addresses(question: &Question, query: &CryptoQuery) -> Lookup {
    let found = typed_or_saved(question, query);
    if !found.addresses.is_empty() || !found.choose_from.is_empty() {
        return found;
    }
    match asker_typed_address(&earlier_questions(question)) {
        Some(earlier) => Lookup {
            addresses: vec![earlier],
            source: "asker_typed",
            ..Lookup::default()
        },
        None => found,
    }
}

/// What was typed or carried, and the saved wallets.
///
/// Every saved wallet joins a portfolio question about the asker's own money, even beside a typed
/// address. Every other route reads one wallet, and uses a saved one only when nothing was written:
/// with several saved it reads the one named by its last characters, and otherwise asks which.
fn typed_or_saved(question: &Question, query: &CryptoQuery) -> Lookup {
    let typed = &query.addresses;
    let given = match (typed.is_empty(), query.carried) {
        (true, _) => "",
        (false, true) => "carried",
        (false, false) => "typed",
    };
    let portfolio = query.route == CryptoRoute::Portfolio;
    if !query.mine || (!typed.is_empty() && !portfolio) {
        return Lookup {
            addresses: typed.clone(),
            source: given,
            ..Lookup::default()
        };
    }
    let mut saved = saved_wallets(question);
    if !portfolio && saved.len() > 1 {
        let named = named_by_suffix(&question.text, &saved);
        if named.len() != 1 {
            return Lookup {
                choose_from: saved,
                ..Lookup::default()
            };
        }
        saved = named;
    }
    let source = if saved.is_empty() { given } else { "saved" };
    let lowered: BTreeSet<_> = typed.iter().map(|a| a.to_lowercase()).collect();
    saved.retain(|wallet| !lowered.contains(&wallet.to_lowercase()));
    saved.extend(typed.iter().cloned());
    Lookup {
        addresses: saved,
        source,
        ..Lookup::default()
    }
}

/// The asker's own Ethereum addresses. `asker_values` may hold a Bitcoin wallet too, and sending
/// that to an EVM node would return a confident zero.
fn saved_wallets(question: &Question) -> Vec<String> {
    let addresses = question.asker_values.iter().filter(|v| is_address(v));
    addresses.cloned().collect()
}

/// Remembered questions, which are the asker's own words as typed.
fn earlier_questions(question: &Question) -> Vec<String> {
    let turns = question.memory.turns.iter();
    turns.map(|turn| turn.question.clone()).collect()
}

/// The question with every address to read written into it.
///
/// For the tool proposal, which sees the question and nothing else. A hint, not the authorisation:
/// the guard admits an address because it is a saved value or the asker's own words.
fn spelled_out(text: &str, addresses: &[String]) -> String {
    let lowered = text.to_lowercase();
    let missing = addresses
        .iter()
        .filter(|address| !lowered.contains(&address.to_lowercase()));
    missing.fold(text.to_owned(), |text, address| format!("{text} {address}"))
}

/// The market figure asked for, and the question to put to the market tools.
///
/// A follow-up ("and now?") is put with its subject spelled out in closed-vocabulary terms, never
/// remembered text: the tool proposal sees the question and nothing else.
fn market_request(question: &Question) -> Option<(MarketQuestion, Question)> {
    let codes: Vec<_> = ISO_4217_CODES.iter().copied().collect();
    let text = &question.text;
    if let Some(direct) = market_question(text, &codes) {
        return Some((direct, question.clone()));
    }
    let follow_up = market_follow_up(text, &earlier_questions(question), &codes)?;
    let kind = follow_up.question.kind.as_str();
    tracing::info!(kind, "reasoning.market_follow_up");
    let asked = Question {
        text: follow_up.text_for(text),
        ..question.clone()
    };
    Some((follow_up.question, asked))
}

/// A lexical routing decision, costing no model call.
fn external(outcome: impl Into<String>) -> Decision {
    Decision::classifier(EXTERNAL_ROUTE, outcome)
}

/// Why a corpus run's evidence falls short, if it does.
///
/// A failed run is not a shortfall: an answer from the web would hide that retrieval was down.
fn shortfall(outcome: &RunOutcome) -> Option<&'static str> {
    let record = &outcome.record;
    match record.status {
        RunStatus::Abstained => Some("abstained"),
        RunStatus::Answered if record.cause != TerminalCause::EvidenceSufficient => {
            Some("evidence_insufficient")
        }
        _ => None,
    }
}

/// Whether the escalated run is worth answering with instead.
///
/// It must have answered. Over a partial corpus answer it must also hold something from outside, or
/// it is the same partial answer bought twice.
fn improves_on(original: &RunOutcome, escalated: &RunOutcome) -> bool {
    let record = &escalated.record;
    let outside = record.evidence_window_ids.iter().any(|id| *id < 0);
    let answered = record.status == RunStatus::Answered;
    answered && (original.record.status == RunStatus::Abstained || outside)
}

/// An answer that consulted nothing, recorded as blocked by configuration.
pub fn refusal(text: impl Into<String>, feature: &str) -> RunOutcome {
    let record = RunRecord::new(
        AnswerPath::Fixed,
        RunStatus::Answered,
        TerminalCause::ConfigurationBlocked,
    );
    let outcome = RunOutcome {
        // An empty set, not `None`: nothing was read, so the reply rests on no channel.
        answer: Answer {
            consulted_channels: Some(Channels::new()),
            ..Answer::new(text)
        },
        record,
        evidence: Vec::new(),
    };
    outcome.named(feature)
}

/// What [`build_answer_service`] uses instead of its defaults.
#[derive(Default)]
pub struct AnswerServiceParts {
    pub planner: Option<Arc<dyn Planner>>,
    pub synthesizer: Option<Arc<dyn Synthesizer>>,
    pub fixed_driver: Option<CorrectiveDriver>,
    pub loop_driver: Option<CorrectiveDriver>,
    pub recorder: Option<Arc<dyn RunRecorder>>,
    /// Reaches the loop only, which keeps the path that carries nearly all the traffic on one
    /// evidence kind.
    pub tools: Option<Arc<dyn ToolSurface>>,
    /// The one the time route answers from and the default planner and synthesizer state.
    pub clock: Option<Clock>,
}

/// Wires the default composition. The two paths get separate drivers because they get separate
/// budgets.
pub fn build_answer_service(
    retrieval: Arc<dyn RetrievalTool>,
    model: Arc<dyn ChatModel>,
    parts: AnswerServiceParts,
) -> ReasoningAnswerService {
    let clock = parts.clock.unwrap_or_else(system_clock);
    let critic = Arc::new(ModelCritic::new(model.clone()));
    let driver = || CorrectiveDriver::new(retrieval.clone(), critic.clone());
    let writer = parts
        .synthesizer
        .unwrap_or_else(|| Arc::new(ModelSynthesizer::new(model.clone(), clock.clone())));
    let planner = parts
        .planner
        .unwrap_or_else(|| Arc::new(ModelPlanner::new(model.clone(), clock.clone())));
    let fixed = FixedPath::new(parts.fixed_driver.unwrap_or_else(driver), writer.clone());
    let loop_driver = parts
        .loop_driver
        .unwrap_or_else(|| driver().with_budget(LOOP_BUDGET));
    let mut loop_ = ReasoningLoop::new(loop_driver, planner, writer);
    if let Some(tools) = parts.tools {
        loop_ = loop_.with_tools(tools);
    }
    let service = ReasoningAnswerService::new(Arc::new(fixed), Arc::new(loop_)).with_clock(clock);
    match parts.recorder {
        Some(recorder) => service.with_recorder(recorder),
        None => service,
    }
}
