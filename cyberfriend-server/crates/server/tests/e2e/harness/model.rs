//! The model and the embedding endpoint, scripted.
//!
//! The script is dumb on purpose: it recognises each stage by the schema it asks for, and grounds an
//! answer in whatever evidence the prompt carried. So a window that should never have reached the
//! model shows up in the reply, and a leak cannot hide behind a fake that ignores its input.
//!
//! What this cannot tell is whether a real model follows the language rule or picks the right tool.
//! The live tests check that.
use std::{collections::BTreeSet, sync::Arc, sync::LazyLock};

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        asks::{
            model::{AskCandidate, Extraction},
            ports::AskExtractor,
            prompt::{SYSTEM_PROMPT, output_schema, parse_extraction, render_candidate},
        },
        reasoning::{
            capabilities::MissingCapabilityError,
            ports::{
                ChatModel, JsonCompletion, TextCompletion, ToolCall, ToolCapableChat,
                ToolCompletion, ToolDefinition,
            },
        },
    },
    ports::sources::EmbeddingClient,
    testing::Shared,
};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// The model name the scripted chat answers as.
pub const MODEL: &str = "e2e-chat";
/// The schema the ask extractor of ingest asks for.
pub const ASK_EXTRACTION: &str = "ask_extraction";
const ANALYSED: &str = "Message to analyse:\n";

/// Words too common to make a window relevant, so relevance means a topic.
const STOPWORDS: [&str; 18] = [
    "what", "when", "where", "which", "will", "with", "from", "that", "this", "have", "about",
    "there", "their", "they", "your", "does", "show", "details",
];
/// What the crypto price tool's `asset` is, from the word the question used.
const ASSETS: [(&str, &str); 5] = [
    ("bitcoin", "BTC"),
    ("btc", "BTC"),
    ("ether", "ETH"),
    ("ethereum", "ETH"),
    ("eth", "ETH"),
];

fn pattern(text: &str) -> Regex {
    Regex::new(text).unwrap()
}

static ADDRESS: LazyLock<Regex> = LazyLock::new(|| pattern("0x[0-9a-fA-F]{40}"));
static WORD: LazyLock<Regex> = LazyLock::new(|| pattern(r"[^\W_]{4,}"));
static LATIN: LazyLock<Regex> = LazyLock::new(|| pattern("[a-z]+"));
static QUESTION: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?m)^Question: (.*)$"));
static EVIDENCE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?s)<<<EVIDENCE window_id=(\d+) [^>]*>>>\n(.*?)\n<<<END EVIDENCE"));

fn words(text: &str) -> BTreeSet<String> {
    let found = WORD
        .find_iter(text)
        .map(|word| word.as_str().to_lowercase());
    found
        .filter(|word| !STOPWORDS.contains(&word.as_str()))
        .collect()
}

/// The last question before the evidence. Memory and facts come first in a prompt and quote earlier
/// questions, so the first would be the wrong one.
fn question(prompt: &str) -> &str {
    let head = prompt.split("<<<EVIDENCE").next().unwrap();
    let last = QUESTION.captures_iter(head).last();
    last.map_or(prompt, |found| found.get(1).unwrap().as_str())
}

/// The windows a prompt shows that share a word with its question.
fn relevant(prompt: &str) -> Vec<(i64, &str)> {
    let asked = words(question(prompt));
    let shown = EVIDENCE.captures_iter(prompt).map(|window| {
        let id = window[1].parse().unwrap();
        (id, window.get(2).unwrap().as_str())
    });
    shown
        .filter(|(_, text)| !asked.is_disjoint(&words(text)))
        .collect()
}

/// The first and the most relevant window quoted, every relevant one cited.
fn grounded(prompt: &str) -> Value {
    let relevant = relevant(prompt);
    let Some((_, quoted)) = relevant.first() else {
        return json!({"text": "", "cited_window_ids": []});
    };
    let cited: Vec<i64> = relevant.iter().map(|(id, _)| *id).collect();
    json!({"text": format!("From what was said: {quoted}"), "cited_window_ids": cited})
}

/// One request: the schema asked for, or "text" or "tools", and the user prompt.
#[derive(Clone, Debug)]
pub struct Call {
    pub stage: String,
    pub prompt: String,
}

/// What extraction reports for the message that holds a text.
type Scripted = Shared<Vec<(String, Value)>>;

/// Answers every stage from its prompt, except extraction, which a scenario scripts: whether a message
/// asks something of somebody is a judgement, not something to derive from its words.
#[derive(Default)]
pub struct ScriptedChat {
    pub calls: Shared<Vec<Call>>,
    /// Stages asked for that the script does not know.
    pub unscripted: Shared<Vec<String>>,
    asks: Scripted,
    decisions: Scripted,
    held: tokio::sync::RwLock<()>,
}

impl ScriptedChat {
    /// The model's own JSON for each ask (`kind`, `text`, `addressee`, `addressee_is_group`,
    /// `confidence`), so the real parser reads it. A message not scripted asks nothing.
    pub fn script_asks(&self, message: &str, asks: Value) {
        self.asks.lock().push((message.to_owned(), asks));
    }

    /// The same for decisions (`summary`, `topic`, `confidence`).
    pub fn script_decisions(&self, message: &str, decisions: Value) {
        self.decisions.lock().push((message.to_owned(), decisions));
    }

    /// Whether any prompt so far held `text`.
    pub fn saw(&self, text: &str) -> bool {
        self.calls
            .lock()
            .iter()
            .any(|call| call.prompt.contains(text))
    }

    /// The stages asked for since the first `count` calls.
    pub fn stages_since(&self, count: usize) -> Vec<String> {
        let calls = self.calls.lock();
        calls[count..]
            .iter()
            .map(|call| call.stage.clone())
            .collect()
    }

    /// Answers nothing while the guard is held.
    pub async fn hold(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        self.held.write().await
    }

    async fn called(&self, stage: &str, prompt: &str) {
        let (stage, prompt) = (stage.to_owned(), prompt.to_owned());
        self.calls.lock().push(Call { stage, prompt });
        drop(self.held.read().await);
    }

    fn json(&self, schema: &str, user: &str) -> anyhow::Result<Value> {
        Ok(match schema {
            "evidence_verdict" => {
                let nothing = relevant(user).is_empty();
                let verdict = if nothing { "irrelevant" } else { "sufficient" };
                json!({"verdict": verdict, "score": 0.9, "suggested_query": null})
            }
            "question_plan" => json!({"sub_questions": [question(user)]}),
            "grounded_answer" => grounded(user),
            ASK_EXTRACTION => json!({
                "asks": extracted(user, &self.asks),
                "decisions": extracted(user, &self.decisions),
            }),
            _ => {
                self.unscripted.lock().push(schema.to_owned());
                anyhow::bail!("no script for schema {schema:?}")
            }
        })
    }
}

/// What was scripted for the message under analysis, and only it: one quoted as context must not be
/// extracted a second time from the message after it.
fn extracted(prompt: &str, scripted: &Scripted) -> Value {
    let analysed = prompt.split_once(ANALYSED).map_or(prompt, |(_, rest)| rest);
    let analysed = analysed.lines().next().unwrap_or_default();
    let scripted = scripted.lock();
    let entry = scripted
        .iter()
        .find(|(message, _)| analysed.contains(message));
    entry.map_or_else(|| json!([]), |(_, entries)| entries.clone())
}

fn object(value: Value) -> Map<String, Value> {
    let Value::Object(object) = value else {
        panic!("not an object: {value}")
    };
    object
}

fn tokens(text: &str) -> u64 {
    text.chars().count() as u64 / 4
}

/// Fills in the arguments of a tool from the question, the way the prompt asks a model to: it copies an
/// address or a ticker. `None` where there is nothing to copy.
fn arguments(tool: &ToolDefinition, user: &str) -> Option<Value> {
    let properties = tool.input_schema.get("properties")?.as_object()?;
    let asked = question(user).to_lowercase();
    let mut named = LATIN.find_iter(&asked);
    let asset = named.find_map(|word| ASSETS.iter().find(|(name, _)| *name == word.as_str()));
    if let (true, Some((_, ticker))) = (properties.contains_key("asset"), asset) {
        return Some(json!({"asset": ticker}));
    }
    let mut found: Vec<&str> = Vec::new();
    for address in ADDRESS.find_iter(user).map(|found| found.as_str()) {
        if !found.contains(&address) {
            found.push(address);
        }
    }
    let first = found.first()?;
    if properties.contains_key("addresses") {
        // The portfolio takes every address there is; the other tools take one.
        return Some(json!({"addresses": found.join(" ")}));
    }
    properties
        .contains_key("address")
        .then(|| json!({"address": first}))
}

#[async_trait]
impl ChatModel for ScriptedChat {
    async fn complete_json(
        &self,
        system: &str,
        user: &str,
        _schema: &Value,
        schema_name: &str,
    ) -> anyhow::Result<JsonCompletion> {
        self.called(schema_name, user).await;
        let data = self.json(schema_name, user)?;
        // Named and metered like the real adapter, so a trace carries usage.
        Ok(JsonCompletion {
            prompt_tokens: tokens(&format!("{system}{user}")),
            completion_tokens: tokens(&data.to_string()),
            model: MODEL.to_owned(),
            data: object(data),
        })
    }

    async fn complete_text(&self, _system: &str, user: &str) -> anyhow::Result<TextCompletion> {
        self.called("text", user).await;
        // The summary of a conversation. No scenario reads it.
        Ok(TextCompletion {
            text: "summary".to_owned(),
            ..TextCompletion::default()
        })
    }

    /// Calls the first tool offered whose arguments the prompt can fill. The routes narrow the offer,
    /// so the script never chooses.
    async fn complete_with_tools(
        &self,
        _system: &str,
        user: &str,
        tools: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        self.called("tools", user).await;
        let call = tools.iter().find_map(|tool| {
            Some(ToolCall {
                name: tool.name.clone(),
                arguments: object(arguments(tool, user)?),
                call_id: "scripted".to_owned(),
            })
        });
        Ok(ToolCompletion {
            call,
            ..ToolCompletion::default()
        })
    }
}

/// The scripted chat as the bot holds it.
#[derive(Clone)]
pub struct Chat(pub Arc<ScriptedChat>);

#[async_trait]
impl ChatModel for Chat {
    async fn complete_json(
        &self,
        system: &str,
        user: &str,
        schema: &Value,
        schema_name: &str,
    ) -> anyhow::Result<JsonCompletion> {
        self.0
            .complete_json(system, user, schema, schema_name)
            .await
    }

    async fn complete_text(&self, system: &str, user: &str) -> anyhow::Result<TextCompletion> {
        self.0.complete_text(system, user).await
    }

    async fn complete_with_tools(
        &self,
        system: &str,
        user: &str,
        tools: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        self.0.complete_with_tools(system, user, tools).await
    }
}

impl ToolCapableChat for Chat {
    fn tool_caller(&self) -> Result<Arc<dyn ChatModel>, MissingCapabilityError> {
        Ok(self.0.clone())
    }
}

/// Extraction by the scripted chat, through the production prompt and parser.
#[async_trait]
impl AskExtractor for Chat {
    async fn extract(&self, candidate: &AskCandidate) -> anyhow::Result<Extraction> {
        let prompt = render_candidate(candidate, &Default::default());
        let reply = self
            .0
            .complete_json(SYSTEM_PROMPT, &prompt, &output_schema(), ASK_EXTRACTION)
            .await?;
        Ok(parse_extraction(&Value::Object(reply.data)))
    }
}

/// A bag of words, hashed into a vector as wide as the schema's column.
///
/// Every vector has a part in common, so none is all zeros: the distance to that is undefined.
pub struct HashEmbeddings(pub usize);

impl HashEmbeddings {
    fn vector(&self, text: &str) -> Vec<f32> {
        let mut values = vec![0.0_f64; self.0];
        values[0] = 1.0;
        for word in words(text) {
            let digest = Sha256::digest(word.as_bytes());
            let hash = u32::from_be_bytes(digest[..4].try_into().unwrap()) as usize;
            values[1 + hash % (self.0 - 1)] += 1.0;
        }
        let norm = values.iter().map(|value| value * value).sum::<f64>().sqrt();
        values.iter().map(|value| (value / norm) as f32).collect()
    }
}

#[async_trait]
impl EmbeddingClient for HashEmbeddings {
    fn dimensions(&self) -> usize {
        self.0
    }

    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|text| self.vector(text)).collect())
    }
}
