//! Live scope and market data, from the functions the processes call.
use std::sync::Arc;

use cyberfriend_adapters::discord::{
    client::{Connection, permission_intents},
    gateway::build_acl,
};
use cyberfriend_core::{
    app::{
        authorization::ToolEffect,
        scope::{LiveScope, ScopeProvider},
    },
    ports::acl::AclResolver,
    testing::{configuration_store::FakeConfigurationStore, scope::FakeScope},
};
use cyberfriend_server::composition::{
    FederatedTools, build_federation, build_federation_config, federates_anything,
    starting_settings,
};
use serde_json::{Value, json};

use crate::support::{
    ALICE, GENERAL, Web, call, channel, edges_over, load, person, readers_within, settings,
    variables,
};

/// Also readable by everybody, and in scope only when a test says so.
const ADDED: i64 = 200;
const MARKET: (&str, &str) = ("MARKET_TOOLS_ENABLED", "true");

// --- live scope ---------------------------------------------------------------------------------

/// Both resolvers of the ask path read the one scope, whenever they are asked: also what
/// `both_bot_resolvers_are_built_over_the_one_scope` read out of the source.
#[tokio::test]
async fn a_channel_added_after_the_bot_is_built_is_readable() {
    let scope = Arc::new(FakeScope::new([GENERAL]));
    let readers = readers_within(scope.clone());
    let alice = person(1001);

    let before = readers.acl.resolve_viewer(&alice).await.unwrap();
    assert_eq!(before.visible_channels, [channel(GENERAL)].into());

    scope.become_only([GENERAL, ADDED]);
    let after = readers.acl.resolve_viewer(&alice).await.unwrap();
    assert!(after.visible_channels.contains(&channel(ADDED)));
    let private = readers.audiences.resolve_private(&alice).await.unwrap();
    assert!(private.readable_channels.contains(&channel(ADDED)));

    scope.become_only([ADDED]);
    let removed = readers.acl.resolve_viewer(&alice).await.unwrap();
    assert!(!removed.visible_channels.contains(&channel(GENERAL)));
}

#[tokio::test]
async fn the_live_scope_the_bot_builds_keeps_its_value_when_refresh_fails() {
    let store = FakeConfigurationStore::default();
    store.fail("database unavailable");
    let environ = variables(&[("INDEXED_CHANNEL_IDS", "100")]);
    let started = starting_settings(&settings(&[("INDEXED_CHANNEL_IDS", "100")]));
    let scope = LiveScope::from_settings(Arc::new(store), &started, &environ);
    assert!(!scope.refresh().await.applied);
    assert_eq!(scope.current(), [GENERAL].into());
}

/// A viewer cached under the old scope must not be served.
#[tokio::test]
async fn the_mcp_resolver_follows_the_scope_and_drops_stale_cache() {
    let scope = Arc::new(FakeScope::new([GENERAL]));
    let connection = Connection::new("t", permission_intents());
    let graph = build_acl(connection, crate::support::GUILD, scope.clone()).unwrap();
    graph
        .client
        .cache()
        .apply("GUILD_CREATE", &crate::support::guild_payload());
    graph.liveness.mark_live();
    let alice = person(1001);

    let first = graph.resolver.resolve_viewer(&alice).await.unwrap();
    assert_eq!(first.visible_channels, [channel(GENERAL)].into());
    scope.become_only([ADDED]);
    let second = graph.resolver.resolve_viewer(&alice).await.unwrap();
    assert_eq!(second.visible_channels, [channel(ADDED)].into());
}

// --- market data --------------------------------------------------------------------------------

#[test]
fn market_data_is_off_unless_enabled() {
    let plain = settings(&[]);
    assert!(!plain.market_tools_enabled);
    assert!(build_federation_config(&plain).unwrap().is_none());
    assert!(federates_anything(&settings(&[MARKET])));
}

#[test]
fn blank_market_settings_fall_back_to_their_defaults() {
    let loaded = settings(&[
        ("MARKET_TOOLS_ENABLED", ""),
        ("MARKET_MAX_CALLS_PER_RUN", " "),
        ("MARKET_TIMEOUT_SECONDS", ""),
    ]);
    assert!(!loaded.market_tools_enabled);
    assert_eq!(loaded.market_max_calls_per_run, 3);
    assert!((loaded.market_timeout_seconds - 8.0).abs() < f64::EPSILON);
}

#[test]
fn a_market_budget_that_refuses_everything_refuses_to_boot() {
    for name in ["MARKET_MAX_CALLS_PER_RUN", "MARKET_TIMEOUT_SECONDS"] {
        let refused = load(&[(name, "0")]).unwrap_err().to_string();
        assert!(
            refused.contains(&name.to_lowercase()) || refused.contains(name),
            "{refused}"
        );
    }
}

/// CoinGecko's answer for ether, and nothing for anybody else.
fn coingecko() -> Arc<Web> {
    let priced = json!({"ethereum": {"usd": 2388.82, "last_updated_at": 1_772_366_100}});
    Web::answering(200, priced)
}

async fn federation(changes: &[(&str, &str)], web: &Arc<Web>) -> FederatedTools {
    let tools = build_federation(&settings(changes), &edges_over(web), None, None).await;
    tools.unwrap().unwrap()
}

/// Also what `build_federation_merges_market_tools` read out of the source.
#[tokio::test]
async fn enabled_market_tools_register_read_only_without_web_or_mcp() {
    let web = coingecko();
    let tools = federation(&[MARKET], &web).await;
    let names = tools.federation.registration().names();
    for name in ["market_crypto:crypto_price", "market_fx:convert"] {
        assert!(names.contains(name), "{names:?}");
    }
    // No SerpApi key: no S&P 500 server, and nothing to route to.
    assert!(
        !names.iter().any(|name| name.starts_with("market_index:")),
        "{names:?}"
    );
    for permit in tools.federation.registration().permits() {
        assert_eq!(
            permit.effect,
            ToolEffect::ReadOnly,
            "{}",
            permit.qualified_name
        );
        assert!(!permit.mutation_enabled, "{}", permit.qualified_name);
    }
}

/// The third lookup of a run reaches nobody, whoever it was for.
#[tokio::test]
async fn the_operators_market_budget_is_the_one_in_force() {
    let web = Web::answering(200, json!({}));
    let tools = federation(&[MARKET, ("MARKET_MAX_CALLS_PER_RUN", "2")], &web).await;
    for currency in ["USD", "EUR", "GBP"] {
        let question = "convert 100 USD, 100 EUR and 100 GBP to BRL";
        let sent = json!({"amount": 100, "from": currency, "to": "BRL"});
        let request = call(&ALICE, question, "market_fx:convert", sent);
        tools.surface.invoke(request).await.unwrap();
    }
    assert_eq!(web.requests.lock().len(), 2);
}

async fn ether(
    tools: &FederatedTools,
    sent: Value,
) -> cyberfriend_core::app::reasoning::ports::ToolOutcome {
    let question = "what is the price of ether right now?";
    let request = call(&ALICE, question, "market_crypto:crypto_price", sent);
    tools.surface.invoke(request).await.unwrap()
}

#[tokio::test]
async fn the_serpapi_key_adds_the_index_alongside_the_web_tools() {
    let changes = [
        MARKET,
        ("WEB_TOOLS_ENABLED", "true"),
        ("SERPAPI_KEY", "key"),
    ];
    let tools = federation(&changes, &coingecko()).await;
    let permits = tools.federation.registration().permits();
    let servers: Vec<_> = permits.map(|permit| permit.server).collect();
    for server in ["market_index", "wikipedia"] {
        assert!(servers.iter().any(|name| name == server), "{servers:?}");
    }
}

/// The whole door: routing, authorization, the egress guard and the provider.
#[tokio::test]
async fn an_eth_lookup_runs_through_the_composed_surface() {
    let web = coingecko();
    let tools = federation(&[MARKET], &web).await;
    let outcome = ether(&tools, json!({"asset": "ETH"})).await;
    assert!(outcome.invoked, "{}", outcome.detail);
    assert!(outcome.text.contains("2,388.82 USD"), "{}", outcome.text);
    assert_eq!(web.requests.lock().len(), 1);
}

#[tokio::test]
async fn free_text_in_a_currency_never_leaves_the_composed_surface() {
    let web = Web::answering(200, json!({}));
    let tools = federation(&[MARKET], &web).await;
    let sent = json!({"amount": 100, "from": "USD", "to": "BRL secret plans"});
    let request = call(&ALICE, "convert 100 USD to BRL", "market_fx:convert", sent);
    let outcome = tools.surface.invoke(request).await.unwrap();
    assert!(!outcome.invoked);
    assert!(web.requests.lock().is_empty());
}
