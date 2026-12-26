//! The prompts of every stage against the ones Python builds, byte for byte.
//!
//! `parity/export_reasoning.py` writes the fixture and holds the same inputs.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use cyberfriend_core::{
    app::{
        asker::{AskerFacts, answering_with_facts},
        clock::fixed_clock,
        conversation::{ConversationSummariser, MemoryPolicy},
        reasoning::{
            evidence::Evidence,
            ports::{
                ChatModel, Critic, JsonCompletion, Planner, Synthesizer, TextCompletion,
                ToolCompletion, ToolDefinition,
            },
            stages::{
                ModelCritic, ModelPlanner, ModelSynthesizer, ModelToolProposer, prompt_context,
                with_numbered_fences,
            },
        },
    },
    domain::{
        audience::Audience,
        identity::{ChannelRef, PersonRef, Viewer},
        search::{RelevanceSource, SearchQuery},
    },
    ports::{
        answers::{AskerProfile, Question},
        memory::{ConversationLocation, MemoryStore, RememberedSummary},
    },
    testing::{
        Shared,
        memory_store::{FakeMemoryStore, Kept},
        reasoning::channel,
        tool_surface::object,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Fixture {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    text: String,
    /// Whether there is memory, a profile and facts to put beside the question.
    is_known: bool,
    prompts: Vec<Sent>,
}

/// One prompt; the schema as the JSON text that goes over the wire.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct Sent {
    system: String,
    user: String,
    #[serde(default)]
    schema: String,
    #[serde(default)]
    schema_name: String,
}

#[derive(Default)]
struct Recorder(Shared<Vec<Sent>>);

impl Recorder {
    fn keep(&self, system: &str, user: &str) {
        self.0.lock().push(Sent {
            system: system.into(),
            user: user.into(),
            ..Sent::default()
        });
    }
}

#[async_trait]
impl ChatModel for Recorder {
    async fn complete_json(
        &self,
        system: &str,
        user: &str,
        schema: &Value,
        schema_name: &str,
    ) -> anyhow::Result<JsonCompletion> {
        self.0.lock().push(Sent {
            system: system.into(),
            user: user.into(),
            schema: schema.to_string(),
            schema_name: schema_name.into(),
        });
        Ok(JsonCompletion::default())
    }

    async fn complete_text(&self, system: &str, user: &str) -> anyhow::Result<TextCompletion> {
        self.keep(system, user);
        Ok(TextCompletion {
            text: "digest".into(),
            ..TextCompletion::default()
        })
    }

    async fn complete_with_tools(
        &self,
        system: &str,
        user: &str,
        _: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        self.keep(system, user);
        Ok(ToolCompletion::default())
    }
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 6, 9, 5, 0).unwrap()
}

fn asker() -> PersonRef {
    PersonRef::new("discord", 7)
}

fn here() -> ConversationLocation {
    ConversationLocation {
        platform: "discord".into(),
        platform_location_id: 100,
        direct: false,
    }
}

async fn remembering(text: &str) -> Arc<FakeMemoryStore> {
    let store = Arc::new(FakeMemoryStore::default());
    let (asker, here) = (asker(), here());
    let channels = [channel(100)].into();
    for (question, answer) in [
        (text, text),
        ("and then?", "nothing"),
        ("and now?", "still nothing"),
    ] {
        let recorded = store.record_turn(&asker, &here, question, answer, &channels);
        recorded.await.unwrap();
    }
    store.summaries.lock().push(Kept {
        person: asker,
        location: here,
        row: RememberedSummary {
            text: text.into(),
            through_turn_id: 0,
            created_at: now(),
            covered_channels: channels,
        },
    });
    store
}

fn evidence(text: &str) -> [Evidence; 2] {
    let outside = ChannelRef::new("web", 0);
    let ranked = RelevanceSource::Reranked;
    [
        Evidence::new(1, channel(100), text, 0.5, ranked),
        Evidence {
            source_system: "web".into(),
            ..Evidence::new(-2, outside, "outside", 0.5, ranked)
        },
    ]
}

fn facts(text: &str) -> AskerFacts {
    let some = |text: &str| Some(text.to_owned());
    AskerFacts {
        preferred_name: some(text),
        preferred_language: some("pt"),
        preferred_currency: some("BRL"),
        full_name: some(text),
        email: some("ana@example.com"),
        phone: some("+55 11 90000-0000"),
        home_address: some(text),
        birth_date: some("1990-01-02"),
        eth_wallets: vec!["0xab".into(), text.into()],
        btc_wallets: vec!["bc1q".into()],
        ..AskerFacts::new(asker())
    }
}

/// Every stage once, in the order the fixture has them.
async fn say(model: Arc<Recorder>, question: &Question, store: Arc<FakeMemoryStore>) {
    let (text, found) = (question.text.as_str(), evidence(&question.text));
    let clock = fixed_clock(now());
    let planner = ModelPlanner::new(model.clone(), clock.clone());
    let context = prompt_context(question);
    planner.plan(text, 3, &context).await.unwrap();
    let (critic, query) = (ModelCritic::new(model.clone()), SearchQuery::new(text));
    critic.assess(text, &query, &found).await.unwrap();
    let writer = ModelSynthesizer::new(model.clone(), clock);
    let context = prompt_context(question);
    writer.synthesize(text, &found, &context).await.unwrap();
    let proposer = ModelToolProposer::new(model.clone());
    proposer.propose(text, &[]).await.unwrap();
    let policy = MemoryPolicy::new(1, 2).unwrap();
    let summariser = ConversationSummariser::new(store, model, policy);
    let summarised = summariser.summarise(&question.asker, &here()).await;
    assert!(summarised.unwrap());
}

async fn said(case: &Case) -> Vec<Sent> {
    let text = case.text.as_str();
    let store = remembering(text).await;
    let viewer = Viewer {
        person: asker(),
        visible_channels: [channel(100)].into(),
    };
    let mut question = Question::new(text, viewer, Audience::empty());
    if case.is_known {
        let memory = store.recall(&question.asker, &here(), 10).await;
        question.memory = memory.unwrap();
        question.asker_profile = Some(AskerProfile {
            person: asker(),
            display_name: text.into(),
            nickname: Some(text.into()),
            role_names: vec![text.into(), "SRE".into()],
        });
    }
    let model = Arc::new(Recorder::default());
    let facts = case.is_known.then(|| facts(text));
    let saying = answering_with_facts(facts, say(model.clone(), &question, store));
    with_numbered_fences(saying).await;
    model.0.get()
}

#[tokio::test]
async fn every_stage_says_what_python_says() {
    let fixture = include_str!("../fixtures/reasoning_prompts.json");
    let fixture: Fixture = serde_json::from_str(fixture).unwrap();
    assert_eq!(fixture.cases.len(), 14);
    for case in fixture.cases {
        let said = said(&case).await;
        assert_eq!(said.len(), case.prompts.len(), "{:?}", case.text);
        for (said, expected) in said.iter().zip(&case.prompts) {
            assert_eq!(said, expected, "{:?} known={}", case.text, case.is_known);
        }
    }
}

/// The id is numbered only inside [`with_numbered_fences`].
#[tokio::test]
async fn a_numbered_fence_does_not_outlive_the_comparison() {
    let numbered = with_numbered_fences(async { fence_of("q") }).await;
    assert!(numbered.contains("fence=0000000000000001"));
    assert!(!fence_of("q").contains("fence=0000000000000001"));
}

fn fence_of(text: &str) -> String {
    cyberfriend_core::app::reasoning::stages::fence(&evidence(text))
}

#[test]
fn a_tool_definition_keeps_the_key_order_of_its_schema() {
    let schema = object(json!({"type": "object", "properties": {"q": {}, "a": {}}}));
    let written = serde_json::to_string(&schema).unwrap();
    assert_eq!(written, r#"{"type":"object","properties":{"q":{},"a":{}}}"#);
}
