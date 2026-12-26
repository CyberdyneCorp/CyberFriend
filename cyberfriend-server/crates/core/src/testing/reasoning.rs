//! Retrieval, critic, planner and synthesiser without a model, and the questions put to them.
//!
//! [`FakeRetrieval`] filters by the viewer it is handed, as the store's SQL does. That is what lets
//! a test assert that a restricted viewer's run never sees restricted content at any step, the ones
//! the driver chose on its own included.
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Map, Value};

use super::Shared;
use crate::{
    app::reasoning::{
        contract::{RunRecord, RunRecorder},
        errors::RetrievalUnavailable,
        evidence::Evidence,
        ports::{
            ChatModel, Critic, Grounded, JsonCompletion, Plan, Planner, PromptContext,
            RetrievalResult, RetrievalTool, Synthesizer, TextCompletion, ToolCompletion,
            ToolDefinition,
        },
        verdicts::{Assessment, Verdict},
    },
    domain::{
        audience::Audience,
        identity::{ChannelRef, Channels, PersonRef, Viewer},
        search::{RelevanceSource, SearchQuery},
    },
    ports::answers::Question,
};

pub fn asker() -> PersonRef {
    PersonRef::new("discord", 1)
}

pub fn channel(id: i64) -> ChannelRef {
    ChannelRef::new("discord", id)
}

pub fn channels(ids: &[i64]) -> Channels {
    ids.iter().copied().map(channel).collect()
}

/// Asked in a direct message by somebody who can read channel 100.
pub fn question(text: &str) -> Question {
    question_seen_by(text, &[100], &[100])
}

/// The asker can read `visible`; everyone who receives the reply can read `audience`.
pub fn question_seen_by(text: &str, visible: &[i64], audience: &[i64]) -> Question {
    let viewer = Viewer {
        person: asker(),
        visible_channels: channels(visible),
    };
    Question::new(text, viewer, Audience::private(asker(), channels(audience)))
}

pub fn evidence(window_id: i64) -> Evidence {
    evidence_in(window_id, 100)
}

pub fn evidence_in(window_id: i64, channel_id: i64) -> Evidence {
    let text = format!("window {window_id}");
    let source = RelevanceSource::FusedRrf;
    Evidence {
        url: format!("https://discord.com/channels/1/{channel_id}/{window_id}"),
        author_display: "someone".into(),
        message_ids: vec![window_id * 10],
        ..Evidence::new(window_id, channel(channel_id), text, 0.016, source)
    }
}

/// Serves scripted batches in order, the last one repeating.
#[derive(Default)]
pub struct FakeRetrieval {
    pub batches: Vec<Vec<Evidence>>,
    pub access_blocked: bool,
    pub fail: bool,
    pub calls: Shared<Vec<(Viewer, SearchQuery)>>,
}

impl FakeRetrieval {
    pub fn serving(batches: impl IntoIterator<Item = Vec<Evidence>>) -> Arc<Self> {
        Arc::new(Self {
            batches: batches.into_iter().collect(),
            ..Self::default()
        })
    }

    pub fn failing() -> Arc<Self> {
        Arc::new(Self {
            fail: true,
            ..Self::default()
        })
    }

    pub fn count(&self) -> usize {
        self.calls.lock().len()
    }

    pub fn queries(&self) -> Vec<String> {
        let calls = self.calls.lock();
        calls.iter().map(|(_, query)| query.text.clone()).collect()
    }

    pub fn viewers(&self) -> Vec<Viewer> {
        let calls = self.calls.lock();
        calls.iter().map(|(viewer, _)| viewer.clone()).collect()
    }
}

#[async_trait]
impl RetrievalTool for FakeRetrieval {
    async fn retrieve(
        &self,
        viewer: &Viewer,
        query: &SearchQuery,
    ) -> Result<RetrievalResult, RetrievalUnavailable> {
        if self.fail {
            return Err(RetrievalUnavailable("the index did not answer".into()));
        }
        let mut calls = self.calls.lock();
        let batch = self.batches.get(calls.len()).or(self.batches.last());
        calls.push((viewer.clone(), query.clone()));
        let visible = batch.into_iter().flatten();
        let visible = visible.filter(|item| viewer.may_read(&item.channel));
        Ok(RetrievalResult {
            access_blocked: self.access_blocked,
            ..RetrievalResult::new(visible.cloned().collect())
        })
    }
}

/// Returns verdicts in order; the last one repeats.
pub struct ScriptedCritic {
    pub verdicts: Vec<Verdict>,
    /// Proposes a fresh query every round, as a model would. Without it the deterministic
    /// reformulation converges and the run stops for lack of progress before any budget is reached.
    pub suggest: bool,
    pub calls: Shared<usize>,
}

impl ScriptedCritic {
    pub fn saying(verdicts: &[Verdict]) -> Arc<Self> {
        Self::new(verdicts, false)
    }

    pub fn suggesting(verdict: Verdict) -> Arc<Self> {
        Self::new(&[verdict], true)
    }

    fn new(verdicts: &[Verdict], suggest: bool) -> Arc<Self> {
        Arc::new(Self {
            verdicts: verdicts.into(),
            suggest,
            calls: Shared::default(),
        })
    }
}

#[async_trait]
impl Critic for ScriptedCritic {
    async fn assess(
        &self,
        _question: &str,
        _query: &SearchQuery,
        _evidence: &[Evidence],
    ) -> anyhow::Result<Assessment> {
        let mut calls = self.calls.lock();
        let verdict = self.verdicts.get(*calls).or(self.verdicts.last());
        *calls += 1;
        Ok(Assessment {
            model_calls: 1,
            prompt_tokens: 100,
            suggested_query: self.suggest.then(|| format!("rephrased {calls}")),
            ..Assessment::new(verdict.copied().unwrap_or(Verdict::Sufficient))
        })
    }
}

/// Cites everything it was handed unless told what to cite, so citation filtering is the driver's.
pub struct CitingSynthesizer {
    pub cite: Option<Vec<i64>>,
    pub text: String,
    pub seen: Shared<Vec<Evidence>>,
    pub context: Shared<PromptContext>,
}

impl Default for CitingSynthesizer {
    fn default() -> Self {
        Self {
            cite: None,
            text: "here is what I found".into(),
            seen: Shared::default(),
            context: Shared::default(),
        }
    }
}

#[async_trait]
impl Synthesizer for CitingSynthesizer {
    async fn synthesize(
        &self,
        _question: &str,
        evidence: &[Evidence],
        context: &PromptContext,
    ) -> anyhow::Result<Grounded> {
        self.seen.set(evidence.to_vec());
        self.context.set(context.clone());
        let everything = || evidence.iter().map(|item| item.window_id).collect();
        Ok(Grounded {
            prompt_tokens: 200,
            ..Grounded::new(&self.text, self.cite.clone().unwrap_or_else(everything))
        })
    }
}

#[derive(Default)]
pub struct FakePlanner {
    pub sub_questions: Vec<String>,
    pub context: Shared<PromptContext>,
}

impl FakePlanner {
    pub fn planning(sub_questions: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            sub_questions: sub_questions.iter().map(|&text| text.into()).collect(),
            ..Self::default()
        })
    }
}

#[async_trait]
impl Planner for FakePlanner {
    async fn plan(
        &self,
        _question: &str,
        _max_steps: usize,
        context: &PromptContext,
    ) -> anyhow::Result<Plan> {
        self.context.set(context.clone());
        Ok(Plan {
            sub_questions: self.sub_questions.clone(),
            model_calls: 1,
            prompt_tokens: 50,
            ..Plan::default()
        })
    }
}

/// Keeps every record it is handed.
#[derive(Default)]
pub struct Records(pub Shared<Vec<RunRecord>>);

impl RunRecorder for Records {
    fn record(&self, run: &RunRecord) {
        self.0.lock().push(run.clone());
    }
}

/// One prompt a model was sent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prompt {
    pub system: String,
    pub user: String,
}

/// A chat model that always answers the same and keeps every prompt.
#[derive(Default)]
pub struct RecordingModel {
    pub data: Map<String, Value>,
    pub text: String,
    pub tools: ToolCompletion,
    pub prompts: Shared<Vec<Prompt>>,
}

impl RecordingModel {
    /// Answers in JSON with `data`, which must be an object.
    pub fn answering(data: Value) -> Arc<Self> {
        let Value::Object(data) = data else {
            panic!("not an object: {data}")
        };
        Arc::new(Self {
            data,
            ..Self::default()
        })
    }

    /// Asks for the call in `tools`, or for none.
    pub fn proposing(tools: ToolCompletion) -> Arc<Self> {
        Arc::new(Self {
            tools,
            ..Self::default()
        })
    }

    /// The last prompt sent.
    pub fn prompt(&self) -> Prompt {
        self.prompts.lock().last().cloned().unwrap_or_default()
    }

    fn keep(&self, system: &str, user: &str) {
        self.prompts.lock().push(Prompt {
            system: system.into(),
            user: user.into(),
        });
    }
}

#[async_trait]
impl ChatModel for RecordingModel {
    async fn complete_json(
        &self,
        system: &str,
        user: &str,
        _schema: &Value,
        _schema_name: &str,
    ) -> anyhow::Result<JsonCompletion> {
        self.keep(system, user);
        Ok(JsonCompletion {
            data: self.data.clone(),
            prompt_tokens: 300,
            ..JsonCompletion::default()
        })
    }

    async fn complete_text(&self, system: &str, user: &str) -> anyhow::Result<TextCompletion> {
        self.keep(system, user);
        Ok(TextCompletion {
            text: self.text.clone(),
            ..TextCompletion::default()
        })
    }

    async fn complete_with_tools(
        &self,
        system: &str,
        user: &str,
        _tools: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        self.keep(system, user);
        Ok(self.tools.clone())
    }
}
