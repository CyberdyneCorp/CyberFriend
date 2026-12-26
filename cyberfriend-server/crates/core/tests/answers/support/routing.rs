//! The answer service behind the front door, over a scripted tool surface and a corpus that would
//! answer wrongly.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        authorization::InvocationRequest,
        reasoning::{
            budgets::Budget,
            contract::{Decision, RunAnswerService, RunOutcome},
            evidence::{Evidence, SOURCE_WEB},
            fixed::CorrectiveDriver,
            ports::{
                ExternalTool, Synthesizer, ToolCall, ToolCompletion, ToolOutcome, ToolSurface,
            },
            service::{AnswerServiceParts, ReasoningAnswerService, build_answer_service},
            verdicts::Verdict,
        },
    },
    domain::identity::Channels,
    ports::{
        answers::Question,
        memory::{Recollection, RememberedTurn},
    },
    testing::{
        reasoning::{FakePlanner, FakeRetrieval, RecordingModel, ScriptedCritic, question},
        tool_surface::{ScriptedSurface, object},
    },
};
use serde_json::{Value, json};

use super::{
    corpus::{Writer, window},
    utc,
};

pub const WEB: &str = "serpapi:search";
pub const WALLET: &str = "chain_balances:wallet_balances";
pub const LIQUIDITY: &str = "defi_positions:liquidity_positions";
pub const LENDING: &str = "defi_positions:lending_positions";
pub const BOTH: &str = "defi_positions:defi_positions";
/// Every chain tool that takes one address, and the web.
pub const ALL: [&str; 5] = [WALLET, LIQUIDITY, LENDING, BOTH, WEB];

pub const ADDRESS: &str = "0xB26B933a075fBB3D4E8b0925CAd4f2bc345475e0";
pub const SAVED: &str = "0xdd8ac30cb0a219af4963eab5e30ed065b5e63d68";

/// A tool by its server-qualified name. What it describes is not read here.
fn tool(name: &&str) -> ExternalTool {
    let (server, tool) = name.split_once(':').unwrap();
    ExternalTool {
        description: tool.into(),
        input_schema: object(json!({"type": "object"})),
        ..ExternalTool::new(*name, server)
    }
}

/// `tools`, whose model wants nothing.
pub fn idle(tools: &[&str]) -> ScriptedSurface {
    ScriptedSurface {
        tools: tools.iter().map(tool).collect(),
        completion: Ok(ToolCompletion::default()),
        ..ScriptedSurface::default()
    }
}

/// `tools`, whose model calls `name` and is told `text`.
pub fn calling(tools: &[&str], name: &str, arguments: Value, text: &str) -> ScriptedSurface {
    let (server, _) = name.split_once(':').unwrap();
    let call = ToolCall {
        name: name.into(),
        arguments: object(arguments),
        call_id: "c1".into(),
    };
    ScriptedSurface {
        completion: Ok(ToolCompletion {
            call: Some(call),
            prompt_tokens: 20,
            ..ToolCompletion::default()
        }),
        outcome: Ok(ToolOutcome {
            invoked: true,
            source_system: if name == WEB { SOURCE_WEB } else { server }.into(),
            text: text.into(),
            attribution: "the source".into(),
            ..ToolOutcome::default()
        }),
        ..idle(tools)
    }
}

/// As [`calling`], but the provider could not be read.
pub fn failing(tools: &[&str], name: &str, detail: &str) -> ScriptedSurface {
    ScriptedSurface {
        outcome: Ok(ToolOutcome {
            detail: detail.into(),
            ..ToolOutcome::default()
        }),
        ..calling(tools, name, json!({}), "")
    }
}

/// The message that actually answered a wallet question in production, in substance.
pub fn somebody_elses_project() -> Evidence {
    let text = "Coisas que voces podem fazer nele: 1. Calcular precos das Cryptos 2. Saber \
                informacoes do balanco da sua carteira";
    window(100, 21, text)
}

/// The answer service as composition builds it, over a corpus judged `verdict`.
pub fn service(
    tools: Option<Arc<ScriptedSurface>>,
    retrieval: &Arc<FakeRetrieval>,
    verdict: Verdict,
    writer: Arc<dyn Synthesizer>,
) -> ReasoningAnswerService {
    let driver = |attempts| {
        let critic = ScriptedCritic::saying(&[verdict]);
        let budget = Budget::with_attempts(attempts).unwrap();
        CorrectiveDriver::new(retrieval.clone(), critic).with_budget(budget)
    };
    let parts = AnswerServiceParts {
        planner: Some(FakePlanner::planning(&[])),
        synthesizer: Some(writer),
        fixed_driver: Some(driver(4)),
        loop_driver: Some(driver(6)),
        tools: tools.map(|tools| tools as Arc<dyn ToolSurface>),
        ..AnswerServiceParts::default()
    };
    let model = Arc::new(RecordingModel::default());
    build_answer_service(retrieval.clone(), model, parts)
}

/// What a model would write from the wrong corpus.
pub const PARAPHRASE: &str = "the project can know balance information about your wallet";

pub struct Stack {
    pub service: Arc<ReasoningAnswerService>,
    pub surface: Arc<ScriptedSurface>,
    pub retrieval: Arc<FakeRetrieval>,
}

impl Stack {
    pub fn new(
        surface: ScriptedSurface,
        found: Vec<Vec<Evidence>>,
        verdict: Verdict,
        writer: Arc<dyn Synthesizer>,
    ) -> Self {
        let (surface, retrieval) = (Arc::new(surface), FakeRetrieval::serving(found));
        let service = service(Some(surface.clone()), &retrieval, verdict, writer);
        Self {
            service: Arc::new(service),
            surface,
            retrieval,
        }
    }

    /// Over a corpus where a colleague describes a different project, and a model that would
    /// paraphrase it.
    pub fn over(surface: ScriptedSurface) -> Self {
        let found = vec![vec![somebody_elses_project()]];
        Self::new(surface, found, Verdict::Sufficient, Writer::new(PARAPHRASE))
    }

    pub async fn ask(&self, question: &Question) -> RunOutcome {
        self.service.answer_run(question).await.unwrap()
    }

    /// Whether the corpus was searched.
    pub fn searched(&self) -> bool {
        self.retrieval.count() > 0
    }

    pub fn invocations(&self) -> Vec<InvocationRequest> {
        self.surface.invocations.get()
    }

    /// The tools each proposal was offered.
    pub fn offered(&self) -> Vec<Vec<String>> {
        let proposed = self.surface.proposed.get().into_iter();
        proposed.map(|(_, names)| names).collect()
    }
}

/// `text`, asked in a direct message by somebody who saved these values.
pub fn asking(text: &str, saved: &[&str]) -> Question {
    Question {
        asker_values: saved.iter().map(|&value| value.into()).collect(),
        ..question(text)
    }
}

/// `text`, asked after `earlier`, the asker's own remembered turns.
pub fn remembering(text: &str, earlier: &[&str]) -> Question {
    let turn = |(id, question): (i64, &&str)| RememberedTurn {
        turn_id: id,
        question: (*question).into(),
        answer: "BTC: 97,000.00 USD".into(),
        asked_at: utc("2026-09-16T11:00:00Z"),
        source_channels: Channels::new(),
    };
    Question {
        memory: Recollection {
            turns: (1..).zip(earlier).map(turn).collect(),
            ..Recollection::default()
        },
        ..question(text)
    }
}

/// The outcomes of the decisions called `name`.
pub fn decided(outcome: &RunOutcome, name: &str) -> Vec<String> {
    let decisions = outcome.record.decisions_named(name).into_iter();
    decisions
        .map(Decision::outcome)
        .map(str::to_owned)
        .collect()
}
