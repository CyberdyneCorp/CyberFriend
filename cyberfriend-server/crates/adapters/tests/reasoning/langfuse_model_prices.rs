//! Model prices for the configured models: from the table, a flag or Langfuse, never guessed.
//!
//! The Python file runs `scripts/langfuse_models.py`. Its command line is not ported here, so those
//! tests take the same steps through the library: read what is known, plan, and sync only when no
//! configured model is missing a price.
use std::{collections::HashMap, sync::Arc};

use cyberfriend_adapters::tracing::langfuse_models::{
    KnownPatterns, MODEL_SETTINGS, ModelPrice, PricePlan, configured_models, match_pattern_for,
    plan_prices, price_from_flag,
};
use fancy_regex::Regex;
use serde_json::{Value, json};

use super::trace_usage::{FakeModels, checked_in_table};

const EMBEDDING_PATTERN: &str = "(?i)^(openai/)?(text-embedding-3-small)$";
const FLAG: &str = "gpt-5.4-mini=0.25,2";

/// Langfuse's own definition, as the models API lists it.
fn embedding_managed() -> Value {
    json!({
        "id": "managed-embed",
        "modelName": "text-embedding-3-small",
        "matchPattern": EMBEDDING_PATTERN,
        "inputPrice": 2e-8,
        "isLangfuseManaged": true,
    })
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

/// Whether two prices are the same number.
fn same(price: f64, expected: f64) -> bool {
    price.to_bits() == expected.to_bits()
}

#[test]
fn the_configured_models_are_the_environment_else_the_defaults() {
    let set = [
        ("CHAT_MODEL", "gpt-5.4-mini"),
        ("EXTRACTION_MODEL", "gpt-5.4-mini"),
        ("EMBEDDING_MODEL", " "),
    ];
    let environment = set.map(|(name, value)| (name.to_owned(), value.to_owned()));
    let default = |name: &str| match name {
        "CHAT_MODEL" => "default-CHAT_MODEL",
        "EXTRACTION_MODEL" => "default-EXTRACTION_MODEL",
        "EMBEDDING_MODEL" => "default-EMBEDDING_MODEL",
        "MEDIA_AUDIO_MODEL" => "default-MEDIA_AUDIO_MODEL",
        other => panic!("no such setting: {other}"),
    };
    let expected = [
        "gpt-5.4-mini",
        "default-EMBEDDING_MODEL",
        "default-MEDIA_AUDIO_MODEL",
    ];
    let configured = configured_models(&HashMap::from(environment), default);
    assert_eq!(configured, expected);
    assert_eq!(MODEL_SETTINGS.len(), 4);
}

#[test]
fn a_flag_price_matches_the_name_and_its_dated_forms() {
    let pattern = Regex::new(&match_pattern_for("gpt-5.4-mini")).unwrap();
    for (name, matches) in [
        ("gpt-5.4-mini", true),
        ("openai/gpt-5.4-mini", true),
        ("gpt-5.4-mini-2026-03-17", true),
        ("gpt-5x4-mini", false),
        ("gpt-5.4-mini-high", false),
    ] {
        assert_eq!(pattern.is_match(name).unwrap(), matches, "{name}");
    }
}

#[test]
fn a_flag_price_is_per_million_tokens() {
    let price = price_from_flag(FLAG).unwrap();
    assert_eq!(price.model_name, "gpt-5.4-mini");
    assert!(same(price.input_price, 0.25 / 1e6) && same(price.output_price, 2.0 / 1e6));
}

#[test]
fn a_malformed_flag_is_refused() {
    for raw in ["gpt-5.4-mini", "=1,2", "m=1", "m=a,b", "m=-1,2"] {
        assert!(price_from_flag(raw).is_err(), "{raw}");
    }
}

fn model_names(prices: &[ModelPrice]) -> Vec<&str> {
    let mut names: Vec<_> = prices.iter().map(|p| p.model_name.as_str()).collect();
    names.sort_unstable();
    names
}

#[test]
fn an_unknown_configured_model_is_missing_not_guessed() {
    let table = checked_in_table();
    let configured = names(&[
        "gpt-5.4-mini",
        "text-embedding-3-small",
        "gpt-4o-mini-transcribe",
    ]);
    let known = KnownPatterns {
        managed: vec![EMBEDDING_PATTERN.into()],
        ours: Vec::new(),
    };
    let plan = plan_prices(&configured, &table, &[], &known);
    assert_eq!(plan.missing, ["gpt-5.4-mini"]);
    assert!(plan.earlier.is_empty());
    assert_eq!(model_names(&plan.prices), model_names(&table));
}

#[test]
fn a_flag_prices_it_and_replaces_a_table_row_of_that_name() {
    let table = [ModelPrice {
        model_name: "chat-v1".into(),
        match_pattern: "(?i)^(chat-v1)$".into(),
        input_price: 0.0,
        output_price: 0.0,
    }];
    let flags = [FLAG, "chat-v1=1,1"].map(|raw| price_from_flag(raw).unwrap());
    let configured = names(&["gpt-5.4-mini", "chat-v1"]);
    let plan = plan_prices(&configured, &table, &flags, &KnownPatterns::default());
    assert!(plan.missing.is_empty());
    assert_eq!(model_names(&plan.prices), ["chat-v1", "gpt-5.4-mini"]);
    for (name, expected) in [("chat-v1", 1.0 / 1e6), ("gpt-5.4-mini", 0.25 / 1e6)] {
        let price = plan.prices.iter().find(|p| p.model_name == name).unwrap();
        assert!(same(price.input_price, expected), "{name}");
    }
}

#[test]
fn a_managed_pattern_langfuse_cannot_parse_prices_nothing() {
    let broken = vec!["(?i)^(m".to_owned()];
    let known = KnownPatterns {
        managed: broken.clone(),
        ours: broken,
    };
    let plan = plan_prices(&names(&["m"]), &[], &[], &known);
    assert_eq!(plan.missing, ["m"]);
}

#[test]
fn a_definition_an_earlier_flag_left_prices_the_model() {
    let known = KnownPatterns {
        managed: Vec::new(),
        ours: vec![match_pattern_for("gpt-5.4-mini")],
    };
    let plan = plan_prices(&names(&["gpt-5.4-mini"]), &[], &[], &known);
    assert!(plan.missing.is_empty());
    assert_eq!(plan.earlier, ["gpt-5.4-mini"]);
}

// --- the whole run ---------------------------------------------------------

/// One run over the production settings. Syncs only when nothing is missing.
async fn run(fake: &Arc<FakeModels>, flags: &[&str], dry_run: bool) -> PricePlan {
    let sync = fake.sync();
    let configured = names(&[
        "gpt-5.4-mini",
        "text-embedding-3-small",
        "gpt-4o-mini-transcribe",
    ]);
    let flags: Vec<_> = flags.iter().map(|f| price_from_flag(f).unwrap()).collect();
    let known = sync.known_patterns().await.unwrap();
    let plan = plan_prices(&configured, &checked_in_table(), &flags, &known);
    if plan.missing.is_empty() {
        sync.sync(&plan.prices, dry_run).await.unwrap();
    }
    plan
}

#[tokio::test]
async fn the_script_writes_nothing_while_a_configured_model_has_no_price() {
    let fake = FakeModels::holding([embedding_managed()]);
    assert_eq!(run(&fake, &[], false).await.missing, ["gpt-5.4-mini"]);
    assert!(fake.created.lock().is_empty() && fake.deleted.lock().is_empty());
}

#[tokio::test]
async fn the_script_registers_the_configured_model_given_by_flag() {
    let fake = FakeModels::holding([embedding_managed()]);
    assert!(run(&fake, &[FLAG], false).await.missing.is_empty());
    let created = fake.created.get();
    let named = |name: &str| created.iter().find(|row| row["modelName"] == name);
    let priced = named("gpt-5.4-mini").unwrap()["inputPrice"].as_f64();
    assert!(same(priced.unwrap(), 0.25 / 1e6));
    // Langfuse prices the embedding model itself: no definition of ours shadows it.
    assert!(named("text-embedding-3-small").is_none());
    assert!(named("gpt-4o-mini-transcribe").is_some());
}

/// Regression: after a price given by flag, every later run without the flag stopped with "no price
/// for".
#[tokio::test]
async fn a_later_run_without_the_flag_keeps_the_earlier_price() {
    let fake = FakeModels::holding([embedding_managed()]);
    run(&fake, &[FLAG], false).await;
    let created = fake.created.get();
    let plan = run(&fake, &[], false).await;
    assert!(plan.missing.is_empty());
    assert_eq!(plan.earlier, ["gpt-5.4-mini"]);
    assert_eq!(fake.created.get(), created);
    assert!(fake.deleted.lock().is_empty());
}

#[tokio::test]
async fn a_dry_run_of_the_script_changes_nothing() {
    let fake = FakeModels::holding([embedding_managed()]);
    assert!(run(&fake, &[FLAG], true).await.missing.is_empty());
    assert!(fake.created.lock().is_empty());
}
