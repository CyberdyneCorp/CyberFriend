//! What a model is offered and what it is answered, against what the Python release recorded.
//!
//! `parity/export_tool_fixtures.py` ran its providers over one invented world and stored every
//! request with its response. A request Python did not send gets no answer here, so these replays
//! also hold the bytes that leave the machine to Python's.
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use chrono::{DateTime, Utc};
use cyberfriend_adapters::{
    chain::{
        deployments::DEPLOYMENTS,
        positions_provider::PositionsProvider,
        registration::{ChainToolsConfig, build_chain_tools},
    },
    http::Response,
    market::{
        google_finance::GoogleFinanceProvider,
        provider::MarketTool,
        registration::{MarketToolsConfig, build_market_tools},
    },
    mcp_client::session::ToolSession,
    web::{
        limits::CallBudget,
        registration::{WebToolsConfig, build_web_tools},
    },
};
use cyberfriend_core::{
    app::{
        asker::{AskerFacts, answering_with_facts},
        clock::fixed_clock,
        egress::{DEFI_POSITIONS_PROVIDER, MARKET_INDEX_PROVIDER},
    },
    domain::identity::PersonRef,
};
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::support::{Client, authorize, call, client, unlimited};

const KEY: &str = "k";

#[derive(Deserialize)]
struct Recorded {
    now: DateTime<Utc>,
    tools: Vec<Tool>,
    exchanges: Vec<Exchange>,
    answers: Vec<Answer>,
}

#[derive(Deserialize)]
struct Tool {
    server: String,
    name: String,
    description: String,
    input_schema: Map<String, Value>,
}

#[derive(Deserialize)]
struct Exchange {
    method: String,
    url: String,
    body: String,
    status: u16,
    response: String,
}

#[derive(Deserialize)]
struct Answer {
    server: String,
    tool: String,
    arguments: Value,
    text: String,
    question: String,
    private: bool,
    currency: Option<String>,
    is_error: bool,
    answer: String,
}

static RECORDED: LazyLock<Recorded> =
    LazyLock::new(|| serde_json::from_str(include_str!("../fixtures/tools.json")).unwrap());

type Sessions = IndexMap<String, Arc<dyn ToolSession>>;

/// Every provider as the registration builds it, with the clock pinned.
fn sessions(client: &Client) -> Sessions {
    let key = || Some(KEY.to_owned());
    let clock = fixed_clock(RECORDED.now);
    let web = WebToolsConfig {
        serpapi_key: key(),
        min_interval: Duration::ZERO,
        ..WebToolsConfig::default()
    };
    let market = MarketToolsConfig {
        serpapi_key: key(),
        coingecko_api_key: key(),
        infura_key: key(),
        min_interval: Duration::ZERO,
        clock: clock.clone(),
        ..MarketToolsConfig::default()
    };
    let chain = ChainToolsConfig {
        infura_key: key(),
        coingecko_api_key: key(),
        min_interval: Duration::ZERO,
        clock: clock.clone(),
        ..ChainToolsConfig::default()
    };
    let web = build_web_tools(&web, client).unwrap();
    let market = build_market_tools(&market, client).unwrap();
    let rates = Some(market.rates);
    let chain = build_chain_tools(&chain, client, None, rates.clone().map(|r| r as _)).unwrap();
    let every = [web, market.tools, chain];
    let mut sessions: Sessions = every
        .into_iter()
        .flat_map(|tools| tools.providers)
        .collect();

    // The registrations do not pass a clock to these two.
    let budget = || CallBudget::new(5).unwrap();
    let index = GoogleFinanceProvider::new(client.clone(), KEY)
        .unwrap()
        .with_limiter(unlimited())
        .with_clock(clock.clone());
    let index = MarketTool::new(Arc::new(index), Arc::new(budget())).unwrap();
    sessions.insert(MARKET_INDEX_PROVIDER.into(), Arc::new(index));
    let positions = PositionsProvider::new(&DEPLOYMENTS, KEY, client.clone(), budget())
        .unwrap()
        .with_limiter(unlimited())
        .with_clock(clock)
        .with_rates(rates.map(|r| r as _));
    sessions.insert(DEFI_POSITIONS_PROVIDER.into(), Arc::new(positions));
    sessions
}

/// The recorded world, and the requests it had no answer for.
fn replay() -> (Client, Arc<Mutex<Vec<String>>>) {
    let known: HashMap<_, _> = RECORDED
        .exchanges
        .iter()
        .map(|e| ((e.method.as_str(), e.url.as_str(), e.body.as_str()), e))
        .collect();
    let unknown = Arc::new(Mutex::new(Vec::new()));
    let seen = unknown.clone();
    let client = client(move |request| {
        let body = String::from_utf8_lossy(&request.body);
        let method = request.method.to_string();
        let Some(exchange) = known.get(&(&*method, request.url.as_str(), &*body)) else {
            let sent = format!("{method} {} {body}", request.url);
            seen.lock().unwrap().push(sent);
            return Ok(Response::new(500, ""));
        };
        Ok(Response::new(exchange.status, exchange.response.as_str()))
    });
    (client, unknown)
}

/// Compared as text, so that the order of a schema's keys counts too.
#[tokio::test]
async fn every_tool_is_offered_in_the_words_python_offers_it_in() {
    let (client, _) = replay();
    let mut offered = Vec::new();
    for (server, session) in sessions(&client) {
        for tool in session.list_tools().await.unwrap() {
            assert!(!tool.effect.mutates(), "{}", tool.name);
            let schema = json!(tool.input_schema).to_string();
            offered.push((server.clone(), tool.name, tool.description, schema));
        }
    }
    let described = |tool: &Tool| {
        (
            tool.server.clone(),
            tool.name.clone(),
            tool.description.clone(),
            json!(tool.input_schema).to_string(),
        )
    };
    let mut recorded: Vec<_> = RECORDED.tools.iter().map(described).collect();
    // The order of the servers says nothing; a server's own order is kept.
    offered.sort_by(|a, b| a.0.cmp(&b.0));
    recorded.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(offered.len(), recorded.len());
    for (offered, recorded) in offered.iter().zip(&recorded) {
        assert_eq!(offered, recorded);
    }
}

#[tokio::test]
async fn every_answer_is_the_one_python_gives_from_the_same_requests() {
    for expected in &RECORDED.answers {
        let (client, unknown) = replay();
        // Fresh providers: a cache or a spent budget from the last scenario would hide a request.
        let session = &sessions(&client)[&expected.server];
        let Answer {
            tool,
            question,
            text,
            private,
            ..
        } = expected;
        let cleared = authorize(&expected.server, text, question, *private).unwrap();
        let facts = AskerFacts {
            preferred_currency: expected.currency.clone(),
            ..AskerFacts::new(PersonRef::new("discord", 7))
        };
        let answered = call(session.as_ref(), cleared, tool, expected.arguments.clone());

        let result = answering_with_facts(Some(facts), answered).await;

        assert_eq!(*unknown.lock().unwrap(), [""; 0], "{tool}: {question}");
        assert_eq!(result.text, expected.answer, "{tool}: {question}");
        assert_eq!(result.is_error, expected.is_error, "{tool}: {question}");
    }
}
