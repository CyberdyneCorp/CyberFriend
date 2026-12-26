//! Model price definitions in Langfuse, from a checked-in table.
//!
//! Langfuse prices a generation from its model and token counts using its own price table. The
//! models that table does not know are upserted here through `/api/public/models`.
//!
//! The configured models are checked too ([`plan_prices`]): each must be priced by the table, by a
//! price given on the command line, by a definition Langfuse manages itself, or by one of ours
//! already in Langfuse. One that is none of those is reported as missing and nothing is written: a
//! price is never guessed.
//!
//! An operations step, run by hand and never at startup. It is idempotent. Langfuse has no update
//! for a model definition, so a changed price replaces ours: our definitions with that name are
//! deleted and one is created. Definitions Langfuse manages itself are never touched.
use std::{collections::HashMap, fs, path::Path, time::Duration};

use anyhow::Context;
use cyberfriend_core::{pynumber, pytext};
use indexmap::{IndexMap, IndexSet};
use serde::Deserialize;
use serde_json::{Value, json};

use super::project::{LangfuseProject, Row, listed, number, text};
use crate::http::{HttpError, Method, Request};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const PAGE_SIZE: u32 = 100;
const PER_MILLION: f64 = 1_000_000.0;

/// One row of the price table: USD per token, as Langfuse stores it.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelPrice {
    pub model_name: String,
    pub match_pattern: String,
    pub input_price: f64,
    pub output_price: f64,
}

/// The settings that name a model whose calls are traced. Not `MEDIA_AUDIO_MODEL`: no transcription
/// reaches Langfuse, and its model is priced per minute, which a table of token prices cannot say.
pub const MODEL_SETTINGS: [&str; 3] = ["CHAT_MODEL", "EXTRACTION_MODEL", "EMBEDDING_MODEL"];

/// The model each setting names in `environ`, else its default; each name once.
pub fn configured_models<'a>(
    environ: &'a HashMap<String, String>,
    default: impl Fn(&str) -> &'a str,
) -> Vec<String> {
    let names = MODEL_SETTINGS.map(|setting| {
        let set = environ.get(setting).map(|name| pytext::strip(name));
        let set = set.filter(|name| !name.is_empty());
        set.unwrap_or_else(|| default(setting)).to_owned()
    });
    IndexSet::from(names).into_iter().collect()
}

/// Langfuse's usual shape: the name, an optional `openai/` prefix and date suffix.
pub fn match_pattern_for(model_name: &str) -> String {
    let name = regex::escape(model_name);
    format!(r"(?i)^(openai/)?({name})(-\d{{4}}-\d{{2}}-\d{{2}})?$")
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidPrice(pub String);

/// `NAME=INPUT,OUTPUT`, in USD per million tokens, as given on the command line.
pub fn price_from_flag(raw: &str) -> Result<ModelPrice, InvalidPrice> {
    let (name, prices) = raw.split_once('=').unwrap_or((raw, ""));
    let name = pytext::strip(name);
    let parts: Vec<_> = prices.split(',').collect();
    let ([input, output], false) = (parts.as_slice(), name.is_empty()) else {
        return Err(InvalidPrice(format!(
            "expected NAME=INPUT,OUTPUT (USD per 1M tokens), got '{raw}'"
        )));
    };
    let price = |text: &str| {
        let unreadable = || InvalidPrice(format!("could not convert string to float: '{text}'"));
        pynumber::float(text).ok_or_else(unreadable)
    };
    let (input, output) = (price(input)?, price(output)?);
    if input < 0.0 || output < 0.0 {
        return Err(InvalidPrice(format!("a price cannot be negative: '{raw}'")));
    }
    Ok(ModelPrice {
        model_name: name.into(),
        match_pattern: match_pattern_for(name),
        input_price: input / PER_MILLION,
        output_price: output / PER_MILLION,
    })
}

/// The match patterns of the definitions already in Langfuse, by owner.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownPatterns {
    /// Langfuse's own, which it prices itself.
    pub managed: Vec<String>,
    /// User-defined: from the table or an earlier price given by hand.
    pub ours: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PricePlan {
    /// What to upsert: the table's rows, a given price replacing a row of that name.
    pub prices: Vec<ModelPrice>,
    /// Configured models nothing prices: the run must stop.
    pub missing: Vec<String>,
    /// Configured models priced only by a definition of ours already in Langfuse, which this run
    /// leaves as it is.
    pub earlier: Vec<String>,
}

/// What to upsert, and how each configured model is priced, if at all.
pub fn plan_prices(
    configured: &[String],
    table: &[ModelPrice],
    flags: &[ModelPrice],
    known: &KnownPatterns,
) -> PricePlan {
    let prices = table.iter().chain(flags);
    let prices: IndexMap<_, _> = prices.map(|price| (&price.model_name, price)).collect();
    let prices: Vec<_> = prices.into_values().cloned().collect();
    let is_priced_now = |name: &String| {
        let upserted = prices.iter().map(|price| &price.match_pattern);
        any_matches(upserted.chain(&known.managed), name)
    };
    let unpriced = configured.iter().filter(|name| !is_priced_now(name));
    let (earlier, missing) = unpriced
        .cloned()
        .partition(|name| any_matches(&known.ours, name));
    PricePlan {
        prices,
        missing,
        earlier,
    }
}

/// A pattern that cannot be read matches nothing.
fn any_matches<'a>(patterns: impl IntoIterator<Item = &'a String>, model_name: &str) -> bool {
    let matches = |pattern: &String| {
        let pattern = fancy_regex::Regex::new(pattern).ok()?;
        pattern.is_match(model_name).ok()
    };
    patterns
        .into_iter()
        .any(|pattern| matches(pattern) == Some(true))
}

#[derive(Deserialize)]
struct PriceTable {
    models: Vec<PriceRow>,
}

#[derive(Deserialize)]
struct PriceRow {
    model_name: String,
    match_pattern: String,
    input_per_million: f64,
    output_per_million: f64,
}

/// The checked-in table, whose prices are written per million tokens.
pub fn load_price_table(path: &Path) -> anyhow::Result<Vec<ModelPrice>> {
    let raw = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let table: PriceTable = serde_json::from_slice(&raw)?;
    let per_token = |row: PriceRow| ModelPrice {
        model_name: row.model_name,
        match_pattern: row.match_pattern,
        input_price: row.input_per_million / PER_MILLION,
        output_price: row.output_per_million / PER_MILLION,
    };
    Ok(table.models.into_iter().map(per_token).collect())
}

/// What became of one price.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Synced {
    Created,
    Updated,
    Unchanged,
}

impl Synced {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Updated => "updated",
            Self::Unchanged => "unchanged",
        }
    }
}

/// Brings Langfuse's user-defined model prices in line with a table.
#[derive(Debug)]
pub struct LangfuseModelSync {
    project: LangfuseProject,
}

impl LangfuseModelSync {
    pub fn new(project: LangfuseProject) -> Self {
        Self { project }
    }

    /// Upserts each price, and says what that took. A dry run writes nothing.
    pub async fn sync(
        &self,
        prices: &[ModelPrice],
        is_dry_run: bool,
    ) -> Result<IndexMap<String, Synced>, HttpError> {
        let mut definitions = self.definitions().await?;
        definitions.retain(|row| !is_managed(row));
        let mut results = IndexMap::new();
        for price in prices {
            let named = definitions.iter();
            let ours: Vec<_> = named
                .filter(|row| text(row, "modelName") == price.model_name)
                .collect();
            let result = self.upsert(price, &ours, is_dry_run).await?;
            results.insert(price.model_name.clone(), result);
        }
        Ok(results)
    }

    async fn upsert(
        &self,
        price: &ModelPrice,
        current: &[&Row],
        is_dry_run: bool,
    ) -> Result<Synced, HttpError> {
        if matches!(current, [only] if is_same(only, price)) {
            return Ok(Synced::Unchanged);
        }
        if !is_dry_run {
            for row in current {
                let url = self.project.url(&format!("/models/{}", text(row, "id")));
                self.send(Request::new(Method::DELETE, &url)?).await?;
            }
            let url = self.project.url("/models");
            self.send(Request::post_json(&url, &definition(price))?)
                .await?;
        }
        Ok(if current.is_empty() {
            Synced::Created
        } else {
            Synced::Updated
        })
    }

    /// The match patterns of every definition in Langfuse, its own and ours.
    pub async fn known_patterns(&self) -> Result<KnownPatterns, HttpError> {
        let mut known = KnownPatterns::default();
        for row in self.definitions().await? {
            let pattern = text(&row, "matchPattern");
            if pattern.is_empty() {
                continue;
            }
            if is_managed(&row) {
                known.managed.push(pattern);
            } else {
                known.ours.push(pattern);
            }
        }
        Ok(known)
    }

    /// Every model definition, across every page.
    async fn definitions(&self) -> Result<Vec<Row>, HttpError> {
        let mut found = Vec::new();
        for page in 1.. {
            let request = Request::get(&self.project.url("/models"))?
                .query([("page", page.to_string()), ("limit", PAGE_SIZE.to_string())]);
            let (rows, total_pages) = listed(&self.send(request).await?)?;
            let is_last = rows.is_empty() || page >= total_pages;
            found.extend(rows);
            if is_last {
                break;
            }
        }
        Ok(found)
    }

    async fn send(&self, request: Request) -> Result<Row, HttpError> {
        let is_read = request.method == Method::GET;
        let answer = self.project.send(request, DEFAULT_TIMEOUT).await?;
        if is_read {
            answer.parse()
        } else {
            Ok(Row::new())
        }
    }
}

fn is_managed(row: &Row) -> bool {
    row.get("isLangfuseManaged").and_then(Value::as_bool) == Some(true)
}

fn definition(price: &ModelPrice) -> Value {
    json!({
        "modelName": price.model_name,
        "matchPattern": price.match_pattern,
        "unit": "TOKENS",
        "inputPrice": price.input_price,
        "outputPrice": price.output_price,
    })
}

#[allow(clippy::float_cmp)]
fn is_same(row: &Row, price: &ModelPrice) -> bool {
    text(row, "matchPattern") == price.match_pattern
        && number(row.get("inputPrice")) == Some(price.input_price)
        && number(row.get("outputPrice")) == Some(price.output_price)
}
