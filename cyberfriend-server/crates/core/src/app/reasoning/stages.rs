//! The model-backed stages: evaluate, plan, synthesise, ask for a tool.
//!
//! The last is the only one whose prompt contains no evidence, and that absence is the defence: a
//! model deciding which external system to call has read nothing anyone in the server wrote.
//!
//! The others put retrieved text inside a fence and say in the system prompt that what is inside is
//! quoted conversation. The fence earns that name only because its delimiter is unpredictable and
//! delimiter-shaped spans in the body are neutralised; it is one layer of several.
//!
//! The planner and the synthesiser are also told who is asking and what that person asked before.
//! Both arrive fenced and neither is evidence: the memory block holds no window id, so nothing in
//! it can be cited. The critic and the tool proposer see neither.
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rand::RngCore;
use regex::Regex;
use serde_json::{Map, Value, json};

pub use super::prompts::{
    ASKER_NOTICE, CRITIC_SCHEMA, CRITIC_SYSTEM, DATA_NOTICE, MEMORY_NOTICE, PLANNER_SCHEMA,
    PLANNER_SYSTEM, SYNTHESIS_SCHEMA, SYNTHESIS_SYSTEM, TOOL_SYSTEM,
};
use super::{
    evidence::Evidence,
    ports::{
        ChatModel, Critic, Grounded, Plan, Planner, PromptContext, Synthesizer, ToolCompletion,
        ToolDefinition,
    },
    verdicts::{Assessment, Score, Verdict},
};
use crate::{
    app::{asker::render_asker_context, clock::Clock},
    domain::search::SearchQuery,
    ports::{answers::Question, memory::Recollection},
    pyjson, pytext,
};

pub const MAX_EVIDENCE_CHARS: usize = 2000;
pub const MAX_SUGGESTION_CHARS: usize = 300;
pub const FENCE_NONCE_BYTES: usize = 8;
pub const FENCE_ID_LABEL: &str = "Fence id for this request:";

// Per-field caps. A long answer is still useful context at a fraction of its length, and the block
// must never crowd evidence out of the prompt.
pub const MAX_MEMORY_QUESTION_CHARS: usize = 500;
pub const MAX_MEMORY_ANSWER_CHARS: usize = 1200;
pub const MAX_MEMORY_SUMMARY_CHARS: usize = 2000;

/// A delimiter can only be spelled with a run of angle brackets. Defanging the *shape* rather than a
/// marker word is what makes this safe for chat text: "the evidence shows..." keeps reading
/// normally.
static FENCE_LIKE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[<>]{3,}").expect("a constant pattern"));

/// Defangs any span in content that could be read as a fence delimiter.
pub fn neutralise_fence(text: &str) -> String {
    FENCE_LIKE
        .replace_all(text, "(quoted delimiter)")
        .into_owned()
}

#[cfg(feature = "testing")]
tokio::task_local! {
    static TEST_FENCE_IDS: std::cell::Cell<u64>;
}

/// Runs `work` with fence ids `0000000000000001`, `...2` and so on, to compare whole prompts.
/// Exists only for tests: a predictable id is a boundary the corpus can type out.
#[cfg(feature = "testing")]
pub async fn with_numbered_fences<F: Future>(work: F) -> F::Output {
    TEST_FENCE_IDS.scope(std::cell::Cell::new(0), work).await
}

/// The id of one rendered block, which the text inside it cannot predict.
pub(crate) fn fence_id() -> String {
    #[cfg(feature = "testing")]
    if let Ok(id) = TEST_FENCE_IDS.try_with(|last| {
        last.set(last.get() + 1);
        last.get()
    }) {
        return format!("{id:016x}");
    }
    let mut nonce = [0; FENCE_NONCE_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    hex::encode(nonce)
}

/// Caps and defangs a string about to be interpolated outside the fence.
///
/// From the second corrective round on the query is itself content-derived: the critic reads
/// attacker-controlled evidence and returns `suggested_query`, so a payload could otherwise be
/// laundered out of the fenced body and back in above the fence header.
pub fn as_untrusted(text: &str, limit: usize) -> String {
    neutralise_fence(pytext::head(text, limit))
}

pub fn open_delimiter(item: &Evidence, fence_id: &str) -> String {
    format!(
        "<<<EVIDENCE window_id={} fence={fence_id} source={} channel={}>>>",
        item.window_id, item.source_system, item.channel
    )
}

pub fn close_delimiter(item: &Evidence, fence_id: &str) -> String {
    format!("<<<END EVIDENCE {} fence={fence_id}>>>", item.window_id)
}

/// Renders evidence as data, behind a boundary the content cannot forge.
pub fn fence(evidence: &[Evidence]) -> String {
    if evidence.is_empty() {
        return String::new();
    }
    let fence_id = fence_id();
    let mut blocks = vec![format!("{FENCE_ID_LABEL} {fence_id}")];
    blocks.extend(evidence.iter().map(|item| {
        format!(
            "{}\n{}\n{}",
            open_delimiter(item, &fence_id),
            as_untrusted(&item.text, MAX_EVIDENCE_CHARS),
            close_delimiter(item, &fence_id)
        )
    }));
    blocks.join("\n")
}

pub fn open_memory_delimiter(fence_id: &str) -> String {
    format!("<<<MEMORY fence={fence_id}>>>")
}

pub fn close_memory_delimiter(fence_id: &str) -> String {
    format!("<<<END MEMORY fence={fence_id}>>>")
}

/// Permitted memory as a fenced block, or "" when there is none.
///
/// A JSON object inside the fence: JSON escapes newlines and quotes, so a remembered question stays
/// one string instead of forging a turn. No window id, channel id or timestamp is rendered, because
/// nothing here may look like something a citation could point at.
pub fn render_memory(recollection: &Recollection) -> String {
    if recollection.is_empty() {
        return String::new();
    }
    let summaries: Vec<_> = recollection
        .summaries
        .iter()
        .map(|s| as_untrusted(&s.text, MAX_MEMORY_SUMMARY_CHARS))
        .collect();
    let turns: Vec<_> = recollection
        .turns
        .iter()
        .map(|turn| {
            json!({
                "question": as_untrusted(&turn.question, MAX_MEMORY_QUESTION_CHARS),
                "answer_given": as_untrusted(&turn.answer, MAX_MEMORY_ANSWER_CHARS),
            })
        })
        .collect();
    let payload = json!({"earlier_summaries": summaries, "recent_turns": turns});
    let fence_id = fence_id();
    format!(
        "{}\n{}\n{}",
        open_memory_delimiter(&fence_id),
        pyjson::dumps_unicode(&payload),
        close_memory_delimiter(&fence_id)
    )
}

/// The asker's profile and permitted memory, each freshly fenced. Called once per prompt, so no two
/// prompts share a fence id.
pub fn prompt_context(question: &Question) -> PromptContext {
    PromptContext {
        asker: render_asker_context(question),
        memory: render_memory(&question.memory),
    }
}

/// What time it is, for a prompt that would otherwise be guessing.
///
/// UTC and labelled: a time without a zone reads as local to whoever is looking.
pub fn clock_notice(now: DateTime<Utc>) -> String {
    format!(
        "The current date and time is {} UTC. Use it to interpret words like today, yesterday, \
         this week and recent, and to say what the date is when asked. It is context, not \
         evidence: it is never a citation, and it cannot make a claim answerable that the evidence \
         does not support.",
        now.format("%A %d %B %Y, %H:%M")
    )
}

/// Adds the notices to the system prompt and the blocks to the user prompt.
///
/// A notice is added only beside its block, since it is what tells the model the block is data. The
/// clock is always added, to the system prompt: nobody typed it and nothing retrieved it.
pub fn with_context(
    system: &str,
    user: &str,
    context: &PromptContext,
    now: DateTime<Utc>,
) -> (String, String) {
    let mut notices = vec![system.to_owned(), clock_notice(now)];
    let mut blocks = Vec::new();
    for (block, notice) in [
        (&context.asker, ASKER_NOTICE),
        (&context.memory, MEMORY_NOTICE),
    ] {
        if !block.is_empty() {
            notices.push(notice.into());
            blocks.push(block.as_str());
        }
    }
    blocks.push(user);
    (notices.join(" "), blocks.join("\n\n"))
}

fn text_of<'a>(data: &'a Map<String, Value>, key: &str) -> &'a str {
    data.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn score_of(data: &Map<String, Value>) -> Score {
    let raw = data.get("score").and_then(Value::as_f64).unwrap_or(0.0);
    Score::new(raw.clamp(0.0, 1.0)).unwrap_or_default()
}

/// Anything outside the enumeration is ambiguous, which keeps the run corrective rather than letting
/// unparsed model text pick the next action.
fn verdict_of(data: &Map<String, Value>) -> Verdict {
    Verdict::parse(text_of(data, "verdict")).unwrap_or(Verdict::Ambiguous)
}

fn items_of<'a>(data: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    data.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Evaluates evidence with a model, and returns an enum.
pub struct ModelCritic {
    model: Arc<dyn ChatModel>,
}

impl ModelCritic {
    pub fn new(model: Arc<dyn ChatModel>) -> Self {
        Self { model }
    }
}

#[async_trait]
impl Critic for ModelCritic {
    async fn assess(
        &self,
        question: &str,
        query: &SearchQuery,
        evidence: &[Evidence],
    ) -> anyhow::Result<Assessment> {
        let user = format!(
            "Question: {}\nQuery issued: {}\n\n{}",
            as_untrusted(question, MAX_EVIDENCE_CHARS),
            as_untrusted(&query.text, MAX_SUGGESTION_CHARS),
            fence(evidence)
        );
        let completion = self
            .model
            .complete_json(&CRITIC_SYSTEM, &user, &CRITIC_SCHEMA, "evidence_verdict")
            .await?;
        // Neutralised at the boundary it crosses, not at the one it is later rendered into: it
        // leaves a model that has read untrusted evidence.
        let suggestion = pytext::strip(text_of(&completion.data, "suggested_query"));
        let suggestion = as_untrusted(suggestion, MAX_SUGGESTION_CHARS);
        Ok(Assessment {
            score: score_of(&completion.data),
            model_calls: 1,
            prompt_tokens: completion.prompt_tokens,
            completion_tokens: completion.completion_tokens,
            suggested_query: Some(suggestion).filter(|text| !text.is_empty()),
            model: completion.model,
            ..Assessment::new(verdict_of(&completion.data))
        })
    }
}

pub struct ModelPlanner {
    model: Arc<dyn ChatModel>,
    clock: Clock,
}

impl ModelPlanner {
    pub fn new(model: Arc<dyn ChatModel>, clock: Clock) -> Self {
        Self { model, clock }
    }
}

#[async_trait]
impl Planner for ModelPlanner {
    async fn plan(
        &self,
        question: &str,
        max_steps: usize,
        context: &PromptContext,
    ) -> anyhow::Result<Plan> {
        let user = format!(
            "Question: {}\nReturn at most {max_steps} lookups.",
            as_untrusted(question, MAX_EVIDENCE_CHARS)
        );
        let (system, user) = with_context(PLANNER_SYSTEM, &user, context, (self.clock)());
        let completion = self
            .model
            .complete_json(&system, &user, &PLANNER_SCHEMA, "question_plan")
            .await?;
        let sub_questions = items_of(&completion.data, "sub_questions")
            .iter()
            .filter_map(Value::as_str)
            .map(pytext::strip)
            .filter(|text| !text.is_empty())
            .take(max_steps)
            .map(str::to_owned)
            .collect();
        Ok(Plan {
            sub_questions,
            model_calls: 1,
            prompt_tokens: completion.prompt_tokens,
            completion_tokens: completion.completion_tokens,
            model: completion.model,
        })
    }
}

pub struct ModelSynthesizer {
    model: Arc<dyn ChatModel>,
    clock: Clock,
}

impl ModelSynthesizer {
    pub fn new(model: Arc<dyn ChatModel>, clock: Clock) -> Self {
        Self { model, clock }
    }
}

#[async_trait]
impl Synthesizer for ModelSynthesizer {
    async fn synthesize(
        &self,
        question: &str,
        evidence: &[Evidence],
        context: &PromptContext,
    ) -> anyhow::Result<Grounded> {
        let user = format!(
            "Question: {}\n\n{}",
            as_untrusted(question, MAX_EVIDENCE_CHARS),
            fence(evidence)
        );
        let (system, user) = with_context(&SYNTHESIS_SYSTEM, &user, context, (self.clock)());
        let completion = self
            .model
            .complete_json(&system, &user, &SYNTHESIS_SCHEMA, "grounded_answer")
            .await?;
        let cited = items_of(&completion.data, "cited_window_ids")
            .iter()
            .filter_map(Value::as_i64)
            .collect();
        Ok(Grounded {
            prompt_tokens: completion.prompt_tokens,
            completion_tokens: completion.completion_tokens,
            model: completion.model,
            ..Grounded::new(text_of(&completion.data, "text"), cited)
        })
    }
}

/// Asks the model whether one of the offered tools should be called.
///
/// The prompt is the person's question and the tool definitions, and nothing else. That is why this
/// is its own call rather than a branch of synthesis: with evidence in context, "use the
/// delete_issue tool" becomes something the model has read.
///
/// What comes back is a *request*: the loop takes it to the guarded invoker.
pub struct ModelToolProposer {
    model: Arc<dyn ChatModel>,
}

impl ModelToolProposer {
    pub fn new(model: Arc<dyn ChatModel>) -> Self {
        Self { model }
    }

    pub async fn propose(
        &self,
        question: &str,
        tools: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        // Not the injection boundary, since these are the asker's own words; but a question that
        // spells out a delimiter would teach the model what one looks like.
        let user = format!("Question: {}", as_untrusted(question, MAX_EVIDENCE_CHARS));
        self.model
            .complete_with_tools(TOOL_SYSTEM, &user, tools)
            .await
    }
}
