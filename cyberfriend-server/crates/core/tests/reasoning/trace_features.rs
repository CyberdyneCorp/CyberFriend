//! Traces name their feature, and every answer service is traced once.
//!
//! The name is set where the route is decided and never inferred by an exporter. What the exported
//! batch carries is tested with the Langfuse adapter.
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        asks::{
            answering::ObligationAnswerService, model::AskPolicy, obligations::ObligationService,
        },
        decisions::{
            answering::DecisionAnswerService,
            model::{DecisionPolicy, DecisionRequest, ReportedDecision},
            ports::DecisionSearch,
        },
        reasoning::{
            contract::{
                AnswerPath, RunAnswerService, RunOutcome, RunRecord, RunStatus, RunTracer,
                TerminalCause,
            },
            features,
            service::{
                CorpusPath, ExternalScope, LoopPath, ReasoningAnswerService, chain_handler,
                corpus_feature, market_feature,
            },
            tracing::{OptOutAwareTracer, TracedAnswerService},
        },
        routing::{MarketKind, Route, RoutingDecision},
        routing_crypto::{CryptoRoute, crypto_route},
        self_description::{Capabilities, SelfDescriptionAnswerService},
    },
    domain::{
        audience::{Audience, DeliveryMode},
        identity::{Channels, Viewer},
    },
    ports::answers::{Answer, AnswerService, Question},
    testing::{
        ask_store::FakeAskStore,
        builders::{ask, bob, open_channel, t0, viewer},
        embeddings::FakeEmbeddings,
        optout_registry::FakeRegistry,
        reasoning::{asker, channel, question},
        traces::{CapturingTracer, ExplodingTracer},
    },
};

const ADDRESS: &str = "0xabababababababababababababababababababab";

/// An answer service nothing should reach.
pub struct Unreachable;

#[async_trait]
impl RunAnswerService for Unreachable {
    async fn answer_run(&self, question: &Question) -> anyhow::Result<RunOutcome> {
        panic!("passed on: {}", question.text)
    }
}

/// Both reasoning paths, answering from nowhere.
struct StubPath {
    status: RunStatus,
    outside: bool,
}

impl StubPath {
    fn outcome(&self, path: AnswerPath, window_id: i64) -> RunOutcome {
        RunOutcome {
            answer: Answer {
                consulted_channels: Some(Channels::new()),
                ..Answer::new("stub")
            },
            record: RunRecord {
                evidence_window_ids: vec![window_id],
                ..RunRecord::new(path, self.status, TerminalCause::EvidenceSufficient)
            },
            evidence: Vec::new(),
        }
    }
}

#[async_trait]
impl CorpusPath for StubPath {
    async fn run(&self, _: &Question) -> anyhow::Result<RunOutcome> {
        Ok(self.outcome(AnswerPath::Fixed, 1))
    }
}

#[async_trait]
impl LoopPath for StubPath {
    fn can_reach_outside(&self) -> bool {
        self.outside
    }

    async fn run(&self, _: &Question, consult_outside: bool) -> anyhow::Result<RunOutcome> {
        // An escalated run holds outside evidence, which has a negative window id.
        Ok(self.outcome(AnswerPath::Loop, if consult_outside { -1 } else { 1 }))
    }

    async fn run_external(
        &self,
        _: &Question,
        _: &ExternalScope<'_>,
    ) -> anyhow::Result<RunOutcome> {
        Ok(self.outcome(AnswerPath::Loop, -1))
    }
}

fn reasoning(route: Route, fixed: RunStatus, outside: bool) -> ReasoningAnswerService {
    let path = |status, outside| Arc::new(StubPath { status, outside });
    ReasoningAnswerService::new(path(fixed, false), path(RunStatus::Answered, outside))
        .with_classifier(Arc::new(move |_: &str| RoutingDecision::new(route)))
}

fn plain() -> ReasoningAnswerService {
    reasoning(Route::Fixed, RunStatus::Answered, false)
}

async fn feature_of(service: &ReasoningAnswerService, text: &str) -> String {
    let outcome = service.answer_run(&question(text)).await.unwrap();
    outcome.record.feature
}

// --- every route decision maps to a feature ------------------------------

const CHAIN_ROUTES: [(CryptoRoute, &str, &str); 6] = [
    // Stated literally: the ids are what Langfuse and the usage reports hold.
    (
        CryptoRoute::WalletActivity,
        "wallet.activity",
        "what were the last transactions of my wallet",
    ),
    (
        CryptoRoute::Portfolio,
        "portfolio",
        "what is the net worth of my wallet",
    ),
    (
        CryptoRoute::DefiLiquidity,
        "defi.positions",
        "what are the uniswap liquidity positions of my wallet",
    ),
    (
        CryptoRoute::DefiLending,
        "defi.positions",
        "what is the aave health factor of my wallet",
    ),
    (
        CryptoRoute::DefiBoth,
        "defi.positions",
        "what are the defi positions of my wallet",
    ),
    (
        CryptoRoute::WalletBalance,
        "wallet.balance",
        "what is the balance of my wallet",
    ),
];

/// The names are the ones that exist. That every kind has one is what the exhaustive `match` in each
/// function guarantees.
#[test]
fn every_route_kind_has_a_feature() {
    let market = [
        MarketKind::Crypto,
        MarketKind::Index,
        MarketKind::Conversion,
    ];
    let market = market.map(market_feature);
    let corpus = [Route::Fixed, Route::Loop].map(corpus_feature);
    let chain = CHAIN_ROUTES.map(|(route, ..)| chain_handler(route).feature);
    for named in market.into_iter().chain(corpus).chain(chain) {
        assert!(features::FEATURES.contains(&named), "{named}");
    }
}

#[tokio::test]
async fn each_route_names_its_feature() {
    let balance = format!("what is the balance of {ADDRESS}");
    for (text, expected) in [
        ("please add a new MCP server for jira", features::FEDERATION),
        ("what is BTC at", features::MARKET_PRICE),
        ("where is the S&P 500 today", features::MARKET_PRICE),
        ("how much is 100 USD in BRL", features::MARKET_OTHER),
        ("what time is it", features::TIME),
        (
            "search the web for the latest Python release",
            features::WEB_SEARCH,
        ),
        (&balance, features::WALLET_BALANCE),
        ("what's my wallet balance", features::WALLET_BALANCE),
        ("what happened in infra yesterday", features::CORPUS_FIXED),
    ] {
        assert_eq!(feature_of(&plain(), text).await, expected, "{text}");
    }
}

#[tokio::test]
async fn the_loop_route_is_named_corpus_loop() {
    let service = reasoning(Route::Loop, RunStatus::Answered, false);
    let feature = feature_of(&service, "what happened in infra").await;
    assert_eq!(feature, features::CORPUS_LOOP);
}

#[test]
fn every_chain_route_has_a_stated_feature() {
    let stated = CHAIN_ROUTES.map(|(route, ..)| route.as_str());
    assert_eq!(BTreeSet::from(stated).len(), 6);
    for (route, feature, _) in CHAIN_ROUTES {
        assert_eq!(chain_handler(route).feature, feature);
    }
}

/// With no address the reply asks for one, still counted as that feature.
#[tokio::test]
async fn every_chain_route_names_its_feature_with_or_without_an_address() {
    for (route, feature, asked) in CHAIN_ROUTES {
        for text in [asked.to_owned(), asked.replace("my wallet", ADDRESS)] {
            let query = crypto_route(&text, &[]).expect(&text);
            assert_eq!(query.route, route, "{text}");
            assert_eq!(feature_of(&plain(), &text).await, feature, "{text}");
        }
    }
}

#[tokio::test]
async fn an_escalated_answer_is_named_federation() {
    let service = reasoning(Route::Fixed, RunStatus::Abstained, true);
    let feature = feature_of(&service, "who wrote the novel Dune").await;
    assert_eq!(feature, features::FEDERATION);
}

#[tokio::test]
async fn an_escalation_that_is_not_used_keeps_the_corpus_feature() {
    let service = reasoning(Route::Fixed, RunStatus::Abstained, false);
    let feature = feature_of(&service, "who wrote the novel Dune").await;
    assert_eq!(feature, features::CORPUS_FIXED);
}

// --- the seam is the outermost answer service ----------------------------

struct Front {
    tracer: Arc<CapturingTracer>,
    service: TracedAnswerService,
}

impl Front {
    fn of(service: impl RunAnswerService + 'static) -> Self {
        let tracer = Arc::new(CapturingTracer::default());
        Self {
            service: TracedAnswerService::new(Arc::new(service), tracer.clone()),
            tracer,
        }
    }

    fn features(&self) -> Vec<String> {
        let traces = self.tracer.0.lock();
        traces.iter().map(|t| t.record.feature.clone()).collect()
    }
}

fn self_describing() -> SelfDescriptionAnswerService {
    SelfDescriptionAnswerService::new(Arc::new(plain()), Capabilities::default())
}

#[tokio::test]
async fn a_capabilities_question_is_traced_as_capabilities() {
    let front = Front::of(self_describing());
    let asked = question("what can you do?");
    let answer = front.service.answer(&asked).await.unwrap();
    assert_eq!(front.features(), [features::CAPABILITIES]);
    assert_eq!(front.tracer.0.lock()[0].answer.text, answer.text);
}

#[tokio::test]
async fn an_obligation_question_is_traced_as_obligations() {
    let store = Arc::new(FakeAskStore::holding([ask(10)]));
    let obligations = ObligationService::new(store, AskPolicy::default());
    let service =
        ObligationAnswerService::new(obligations, Arc::new(Unreachable)).with_clock(Arc::new(t0));
    let front = Front::of(service);
    let audience = Audience {
        mode: DeliveryMode::PublicChannel,
        readable_channels: [open_channel()].into(),
        ..Audience::empty()
    };
    let asker = viewer(bob(), [open_channel()]);
    let asked = Question::new("what did people ask me today", asker, audience);
    front.service.answer(&asked).await.unwrap();

    assert_eq!(front.features(), [features::OBLIGATIONS]);
    let cited = front.tracer.0.get().remove(0).answer.citations;
    assert_eq!(cited.iter().map(|c| c.message_id).collect::<Vec<_>>(), [10]);
}

struct TwoDecisions;

#[async_trait]
impl DecisionSearch for TwoDecisions {
    async fn search(
        &self,
        _: &Viewer,
        _: &DecisionRequest,
        _: Option<&[f32]>,
    ) -> anyhow::Result<Vec<ReportedDecision>> {
        let decided = |id, summary: &str, at: DateTime<Utc>| ReportedDecision {
            source_message_id: id,
            channel: channel(100),
            summary: summary.into(),
            topic: "deploy".into(),
            decided_at: at,
            author_display: "Leo".into(),
            source_excerpt: format!("original words {id}"),
        };
        Ok(vec![
            decided(2, "O deploy volta para quinta", t0()),
            decided(1, "O deploy passa a ser na sexta", t0()),
        ])
    }
}

#[tokio::test]
async fn a_decision_question_is_traced_as_decisions() {
    let service = DecisionAnswerService::new(
        Arc::new(TwoDecisions),
        Arc::new(FakeEmbeddings::default()),
        Arc::new(Unreachable),
        chrono_tz::America::Sao_Paulo,
    )
    .with_policy(DecisionPolicy::default());
    let front = Front::of(service);
    let asked = question("o que decidimos sobre o deploy?");
    front.service.answer(&asked).await.unwrap();
    assert_eq!(front.features(), [features::DECISIONS]);
    assert_eq!(front.tracer.0.lock()[0].language, "pt");
}

/// One seam: a second one, in the reasoning service, would export every reasoning run twice.
#[tokio::test]
async fn a_question_the_wrappers_pass_on_is_traced_once_with_the_reasoning_feature() {
    let front = Front::of(self_describing());
    let asked = question("what time is it");
    front.service.answer(&asked).await.unwrap();
    assert_eq!(front.features(), [features::TIME]);
}

#[tokio::test]
async fn a_tracer_that_raises_at_the_seam_does_not_cost_the_answer() {
    let front = TracedAnswerService::new(Arc::new(self_describing()), Arc::new(ExplodingTracer));
    let answer = front.answer(&question("what can you do?")).await.unwrap();
    assert!(answer.text.contains("CyberFriend"));
}

#[tokio::test]
async fn an_opted_out_asker_is_still_not_exported_through_the_seam() {
    let registry = FakeRegistry::default();
    registry.excluded.lock().insert(asker());
    let inner = Arc::new(CapturingTracer::default());
    let tracer: Arc<dyn RunTracer> =
        Arc::new(OptOutAwareTracer::new(inner.clone(), Arc::new(registry)));
    let front = TracedAnswerService::new(Arc::new(self_describing()), tracer);
    let answer = front.answer(&question("what can you do?")).await.unwrap();
    assert!(!answer.text.is_empty());
    assert!(inner.0.lock().is_empty());
}
