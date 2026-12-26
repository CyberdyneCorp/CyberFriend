//! Wallet balances, reached from the process that runs.
//!
//! A tool that is registered, offered and never called looks exactly like one nobody needed, so these
//! follow it from the settings to the node it asks.
use std::{sync::Arc, time::Duration};

use cyberfriend_adapters::{
    chain::{
        provider::WALLET_TOOL,
        registration::{ChainToolsConfig, build_chain_tools},
    },
    web::local::LocalTools,
};
use cyberfriend_core::app::{clock::fixed_clock, egress::CHAIN_BALANCES_PROVIDER};
use cyberfriend_server::composition::{
    FederatedTools, build_federation, chain_tools_config, federates_anything,
};
use serde_json::json;

use crate::support::{ALICE, Web, call, edges_over, now, sealed, settings};

const ENABLED: [(&str, &str); 2] = [("WALLET_TOOLS_ENABLED", "true"), ("INFURA_KEY", "k")];
const ADDRESS: &str = "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045";

fn config(changes: &[(&str, &str)]) -> ChainToolsConfig {
    chain_tools_config(&settings(changes), &fixed_clock(now())).unwrap()
}

fn built(config: &ChainToolsConfig) -> LocalTools {
    build_chain_tools(config, &sealed(), None, None).unwrap()
}

async fn federation(web: &Arc<Web>) -> FederatedTools {
    let tools = build_federation(&settings(&ENABLED), &edges_over(web), None, None).await;
    tools.unwrap().unwrap()
}

/// Otherwise the tool is never registered and the loop never sees it.
#[tokio::test]
async fn the_federation_builds_the_wallet_tools() {
    let tools = federation(&Web::answering(200, json!({}))).await;
    let names = tools.federation.registration().names();
    assert!(
        names.contains("chain_balances:wallet_balances"),
        "{names:?}"
    );
    assert!(names.contains("defi_positions:defi_positions"), "{names:?}");
}

/// Registered without its session it would be a tool nothing can open. The operator's key goes with
/// the request, and nowhere but to the node.
#[tokio::test]
async fn the_wallet_tools_are_merged_and_their_factory_chained() {
    let web = Web::answering(200, json!({}));
    let tools = federation(&web).await;
    let question = format!("what does {ADDRESS} hold?");
    let address = json!({"address": ADDRESS});
    let request = call(&ALICE, &question, "chain_balances:wallet_balances", address);

    let outcome = tools.surface.invoke(request).await.unwrap();

    assert!(outcome.invoked, "{}", outcome.detail);
    let requests = web.requests.lock();
    let (nodes, others): (Vec<_>, Vec<_>) = requests
        .iter()
        .partition(|r| r.host().ends_with(".infura.io"));
    assert!(!nodes.is_empty(), "no node was asked");
    for request in nodes {
        assert!(request.url.path().ends_with("/k"), "{}", request.url);
    }
    for request in others {
        assert!(!request.url.path().ends_with("/k"), "{}", request.url);
    }
}

/// The one predicate that both the configuration and the proposer use.
#[test]
fn enabling_wallets_alone_is_enough_to_turn_federation_on() {
    assert!(federates_anything(&settings(&ENABLED)));
    assert!(!federates_anything(&settings(&[])));
}

#[test]
fn the_operator_key_reaches_the_adapter() {
    assert_eq!(config(&ENABLED).infura_key.as_deref(), Some("k"));
}

#[test]
fn no_key_means_no_key_rather_than_an_empty_string() {
    for unset in [&[][..], &[("INFURA_KEY", "")]] {
        assert_eq!(config(unset).infura_key, None, "{unset:?}");
    }
}

/// The allowlist, the provider and the schema must agree, or the registry lists a tool the session
/// refuses as unknown.
#[tokio::test]
async fn the_tool_is_named_the_same_everywhere() {
    let tools = built(&config(&ENABLED));
    let entry = &tools.allowlist[0];
    assert_eq!(
        (&*entry.server, &*entry.tool),
        (CHAIN_BALANCES_PROVIDER, WALLET_TOOL)
    );
    assert_eq!(tools.servers[0].name, CHAIN_BALANCES_PROVIDER);
    let offered = tools.providers[CHAIN_BALANCES_PROVIDER].list_tools().await;
    let offered: Vec<_> = offered.unwrap().into_iter().map(|tool| tool.name).collect();
    assert_eq!(offered, [WALLET_TOOL]);
}

/// Liquidity and Aave positions ride on the same key and switch, with the operator's timeout.
#[test]
fn enabling_wallet_tools_also_registers_positions() {
    let changes = [&ENABLED[..], &[("POSITIONS_TIMEOUT_SECONDS", "30")]].concat();
    let tools = built(&config(&changes));
    let mut servers = tools.servers.iter();
    let positions = servers.find(|server| server.name == "defi_positions");
    // The portfolio reads three sections on each of three chains under one deadline, and the server
    // waits for all of it rather than cut a slow chain short.
    let slowest = Duration::from_secs(3 * 3 * 30);
    assert!(positions.unwrap().timeout > slowest);
    let mut offered: Vec<_> = tools
        .allowlist
        .iter()
        .filter(|entry| entry.server == "defi_positions")
        .map(|entry| &*entry.tool)
        .collect();
    offered.sort_unstable();
    let expected = [
        "defi_positions",
        "lending_positions",
        "liquidity_positions",
        "portfolio_summary",
        "wallet_activity",
    ];
    assert_eq!(offered, expected);
}
