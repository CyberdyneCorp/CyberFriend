//! Which wallet's activity is read, for which span, and by which tool. The questions that lead here
//! are tested in the core crate.
use cyberfriend_adapters::{
    chain::{
        clearance::{BudgetPer, Gate},
        deployments::DEPLOYMENTS,
        positions_provider::{ACTIVITY_TOOL, PositionsProvider},
        registration::{ChainToolsConfig, build_chain_tools},
    },
    http::Response,
    market::registration::{MarketToolsConfig, build_market_tools},
    mcp_client::{
        config::{FederationConfig, FederationLimits},
        registry::{ServerDiscovery, register},
        routing::ToolRouter,
    },
    web::{
        limits::CallBudget,
        registration::{WebToolsConfig, build_web_tools},
    },
};
use cyberfriend_core::app::{
    clock::fixed_clock,
    egress::{DEFI_POSITIONS_PROVIDER, authorized},
};
use serde_json::json;

use crate::support::{Sent, authorize, call, client, unlimited};

const ADDRESS: &str = "0xB26B933a075fBB3D4E8b0925CAd4f2bc345475e0";

#[tokio::test]
async fn the_guard_carries_the_audience_to_the_clearance() {
    for private in [true, false] {
        let question = format!("what did {ADDRESS} do?");
        let clearance = authorize(DEFI_POSITIONS_PROVIDER, ADDRESS, &question, private).unwrap();
        let (budget, limiter) = (CallBudget::new(1).unwrap(), unlimited());
        let gate = Gate {
            server: DEFI_POSITIONS_PROVIDER,
            tool: ACTIVITY_TOOL,
            budget: &budget,
            limiter: &limiter,
        };
        let cleared = authorized(clearance, gate.clear_address(BudgetPer::Address)).await;
        assert_eq!(cleared.unwrap().private, private);
    }
}

/// The model may add any argument it likes; the explorer is asked for the span the asker named, and
/// only the address from the clearance.
#[tokio::test]
async fn the_window_is_the_questions_and_never_the_models() {
    let sent = Sent::default();
    let empty = client(|request| {
        if request.host().contains("blockscout") {
            let nothing = json!({"items": [], "next_page_params": null});
            return Ok(Response::json(200, &nothing));
        }
        Ok(Response::new(500, ""))
    });
    let budget = CallBudget::new(2).unwrap();
    let provider = PositionsProvider::new(&DEPLOYMENTS, "key", sent.recording(empty), budget)
        .unwrap()
        .with_limiter(unlimited())
        .with_clock(fixed_clock("2026-09-24T14:05:00Z".parse().unwrap()));
    let question = format!("what did {ADDRESS} do yesterday?");
    let cleared = authorize(DEFI_POSITIONS_PROVIDER, ADDRESS, &question, true).unwrap();
    let models = json!({"address": ADDRESS, "days": 365, "from": "2020-01-01"});

    let result = call(&provider, cleared, ACTIVITY_TOOL, models).await;

    assert!(!result.is_error);
    // The freshness read (/api/v2/blocks) carries no window.
    let asked = sent.all().into_iter();
    let asked: Vec<_> = asked
        .filter(|r| r.url.path().ends_with("/advanced-filters"))
        .collect();
    assert_eq!(asked.len(), DEPLOYMENTS.len());
    let address = ADDRESS.to_lowercase();
    for request in asked {
        for (name, value) in [
            ("age_from", "2026-09-23T00:00:00Z"),
            ("age_to", "2026-09-24T00:00:00Z"),
            ("from_address_hashes_to_include", &address),
        ] {
            assert_eq!(request.param(name).as_deref(), Some(value), "{name}");
        }
    }
    let nothing = "**Ethereum**, **Base**, **Arbitrum** — no activity";
    assert!(result.text.contains(nothing), "{}", result.text);
}

/// Regression: with more read-only tools than a run may see, the router ranks by shared words, and
/// "what did my wallet do this week?" tied with every wallet tool and lost.
#[tokio::test]
async fn the_tool_router_offers_activity_among_every_registered_tool() {
    let client = client(|_| Ok(Response::new(500, "")));
    let key = || Some("k".to_owned());
    let chain = ChainToolsConfig {
        infura_key: key(),
        ..ChainToolsConfig::default()
    };
    let market = MarketToolsConfig {
        serpapi_key: key(),
        ..MarketToolsConfig::default()
    };
    let web = WebToolsConfig {
        serpapi_key: key(),
        ..WebToolsConfig::default()
    };
    let every = [
        build_chain_tools(&chain, &client, None, None).unwrap(),
        build_market_tools(&market, &client).unwrap().tools,
        build_web_tools(&web, &client).unwrap(),
    ];
    let mut config = FederationConfig::new(vec![], vec![], FederationLimits::default()).unwrap();
    let mut discoveries = Vec::new();
    for tools in every {
        config = tools.merge_into(&config).unwrap();
        for (name, provider) in &tools.providers {
            discoveries.push(ServerDiscovery {
                name: name.clone(),
                outcome: Ok(provider.list_tools().await.unwrap()),
            });
        }
    }
    let registration = register(&config, &discoveries).unwrap();
    let limit = FederationLimits::default().max_tools_per_run;
    assert!(
        registration.tools.len() > limit,
        "the ranking is what this test is about"
    );

    let router = ToolRouter::new(limit).unwrap();
    for question in [
        "what did my wallet do this week?",
        "what did this wallet do this week?",
        "show my wallet activity",
        "what has my wallet done this month?",
        "o que essa carteira fez essa semana?",
        "o que minha carteira fez nos últimos 30 dias?",
        "minhas transações de ontem",
    ] {
        let routed = router.route(question, &registration);
        assert!(
            routed.offers("defi_positions:wallet_activity"),
            "{question}"
        );
    }
}
