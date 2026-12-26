//! Liquidity and Aave positions of a public wallet that holds both, read from three chains.
use cyberfriend_adapters::{
    chain::registration::{ChainToolsConfig, build_chain_tools},
    mcp_client::invoker::InvocationOutcome,
};
use serde_json::json;

use crate::support::{Governed, http, key, text_of};

const WALLET: &str = "0xDD8aC30cb0a219AF4963eAB5e30ED065b5E63d68";
const OTHER: &str = "0xa11Ce5d0C4F27B9E6308d1f5a2E4B7C96D0875e0";

async fn ask(key: String, question: &str, tool: &str, address: &str) -> InvocationOutcome {
    let config = ChainToolsConfig {
        infura_key: Some(key),
        ..ChainToolsConfig::default()
    };
    let tools = build_chain_tools(&config, &http(), None, None).unwrap();
    Governed::over(&tools)
        .await
        .ask(question, tool, json!({"address": address}))
        .await
}

#[tokio::test]
async fn live_liquidity_and_aave_positions() {
    let Some(key) = key("INFURA_KEY") else { return };
    let question = format!("defi positions of {WALLET}");
    let outcome = ask(key, &question, "defi_positions:defi_positions", WALLET).await;
    let text = text_of(&outcome);
    let everything = [
        "**Ethereum**",
        "**Base**",
        "**Arbitrum**",
        "Uniswap v3 #",
        "per WETH",
        " · now ",
        "Uncollected:",
        "≈ $",
        "Aave v3",
        "Health factor",
        "Supplied:",
    ];
    for part in everything {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(
        text.contains("in range") || text.contains("out of range"),
        "{text}"
    );
    assert!(!text.contains("could not be read"), "{text}");
}

/// What is cleared is the address in the question, whatever address the model puts in the argument.
#[tokio::test]
async fn live_an_address_the_asker_did_not_write_is_not_looked_up() {
    let Some(key) = key("INFURA_KEY") else { return };
    let question = format!("liquidity positions of {WALLET}");
    let outcome = ask(key, &question, "defi_positions:liquidity_positions", OTHER).await;
    if let Some(result) = &outcome.result {
        assert!(!result.text.to_lowercase().contains(&OTHER.to_lowercase()));
    }
}
