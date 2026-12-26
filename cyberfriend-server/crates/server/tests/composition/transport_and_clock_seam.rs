//! The HTTP client and the clock, as edges.
//!
//! An end-to-end test replaces both and nothing else, so each is shown to reach the code that uses
//! it: by a request arriving at the fake, or by a fixed time appearing in a prompt.
use std::{collections::BTreeSet, fs, path::Path, sync::Arc};

use chrono::{DateTime, TimeZone, Utc};
use cyberfriend_adapters::web::query::web_arguments;
use cyberfriend_core::{
    app::{catchup::catch_up_request, clock::fixed_clock, reasoning::stages::clock_notice},
    ports::{answers::AnswerService, store::SearchBackend},
    testing::reasoning::{FakeRetrieval, evidence, question},
};
use cyberfriend_server::composition::{
    Edges, build_answer_stack, build_answers, build_catch_up, build_federation,
};
use serde_json::{Value, json};

use crate::support::{
    ALICE, Chat, Corpus, GENERAL, Web, call, edges, edges_over, hit, reply, settings,
};

const ADDRESS: &str = "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045";

fn fixed() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2031, 3, 4, 5, 6, 0).unwrap()
}

/// One client opened past the edge is one request an end-to-end test sends to the real network while
/// believing it is sealed.
#[test]
fn every_http_client_the_adapters_open_takes_the_transport() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../adapters/src");
    for package in ["chain", "market", "web", "tracing"] {
        let mut read = 0;
        let mut directories = vec![source.join(package)];
        while let Some(directory) = directories.pop() {
            for entry in fs::read_dir(&directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    directories.push(path);
                    continue;
                }
                read += 1;
                let text = fs::read_to_string(&path).unwrap().to_lowercase();
                assert!(
                    !text.contains("reqwest"),
                    "{} opens a client",
                    path.display()
                );
            }
        }
        assert!(read > 0, "{package} moved");
    }
}

/// The balance batch and the USD price lookup both reach the client the edges hold.
#[tokio::test]
async fn a_wallet_lookup_goes_through_the_edges_transport() {
    let web = Web::new(|request| {
        if request.method != "POST" {
            // No price is fine.
            return reply(200, &json!({}));
        }
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let Value::Array(batch) = body else {
            // Chainlink's feeds, read when CoinGecko has no price: none here.
            return reply(200, &json!({"jsonrpc": "2.0", "id": 1, "error": {}}));
        };
        // One ether on every chain, so that the balance is worth pricing.
        let answers = batch.iter().map(|call| {
            let held = if call["method"] == "eth_getBalance" {
                "0xde0b6b3a7640000"
            } else {
                "0x0"
            };
            json!({"jsonrpc": "2.0", "id": call["id"], "result": held})
        });
        reply(200, &answers.collect())
    });
    let wallets = settings(&[
        ("WALLET_TOOLS_ENABLED", "true"),
        ("INFURA_KEY", "key"),
        ("COINGECKO_API_KEY", "cg-key"),
    ]);
    let tools = build_federation(&wallets, &edges_over(&web), None, None).await;
    let question = format!("what does {ADDRESS} hold?");
    let request = call(
        &ALICE,
        &question,
        "chain_balances:wallet_balances",
        json!({"address": ADDRESS}),
    );
    let outcome = tools
        .unwrap()
        .unwrap()
        .surface
        .invoke(request)
        .await
        .unwrap();
    assert!(outcome.invoked, "{}", outcome.detail);

    let mut asked_of = BTreeSet::new();
    let mut priced_by = BTreeSet::new();
    for request in web.requests.lock().iter() {
        let body = serde_json::from_slice::<Value>(&request.body).unwrap_or_default();
        let Some(batch) = body.as_array() else {
            priced_by.insert(request.host().to_owned());
            continue;
        };
        let balances = batch.iter().filter(|c| c["method"] == "eth_getBalance");
        asked_of.extend(balances.map(|c| c["params"][0].as_str().unwrap().to_owned()));
    }
    assert_eq!(asked_of, [ADDRESS.to_lowercase()].into());
    let hosts = ["api.coingecko.com", "mainnet.infura.io"].map(str::to_owned);
    assert_eq!(priced_by, hosts.into());
}

/// One call per local provider besides the wallet: what it is switched on by, the tool, its arguments
/// and the host it must reach.
#[tokio::test]
async fn every_local_provider_sends_through_the_edges_transport() {
    let web = ("WEB_TOOLS_ENABLED", "true");
    let market = ("MARKET_TOOLS_ENABLED", "true");
    let serpapi = ("SERPAPI_KEY", "key");
    let infura = ("INFURA_KEY", "key");
    let herbert = || Value::Object(web_arguments("who was Frank Herbert", "Frank Herbert"));
    let ether = || json!({"asset": "ETH"});
    let convert = json!({"amount": 100, "from": "USD", "to": "BRL"});
    let question = "who was Frank Herbert, convert 100 USD to BRL, what is ETH and the S&P 500 \
                    (SPX) at?";
    for (enabled, tool, sent, host) in [
        (vec![web], "wikipedia:search", herbert(), "en.wikipedia.org"),
        (
            vec![web, serpapi],
            "serpapi:search",
            herbert(),
            "serpapi.com",
        ),
        (
            vec![market],
            "market_crypto:crypto_price",
            ether(),
            "api.coingecko.com",
        ),
        (
            vec![market, infura],
            "market_crypto:crypto_price",
            ether(),
            "mainnet.infura.io",
        ),
        (
            vec![market],
            "market_fx:convert",
            convert,
            "api.frankfurter.dev",
        ),
        (
            vec![market, serpapi],
            "market_index:index_level",
            json!({"index": "SPX"}),
            "serpapi.com",
        ),
    ] {
        let net = Web::answering(200, json!({}));
        let tools = build_federation(&settings(&enabled), &edges_over(&net), None, None).await;
        let request = call(&ALICE, question, tool, sent);
        tools
            .unwrap()
            .unwrap()
            .surface
            .invoke(request)
            .await
            .unwrap();
        assert!(
            net.hosts().contains(host),
            "{tool} reached {:?}",
            net.hosts()
        );
    }
}

// --- the clock ----------------------------------------------------------------------------------

#[tokio::test]
async fn a_fixed_clock_in_the_edges_is_the_time_the_route_answers() {
    let edges = Edges {
        clock: fixed_clock(fixed()),
        ..edges()
    };
    let stack = build_answer_stack(&settings(&[]), false, &edges)
        .await
        .unwrap();
    let answer = stack
        .answers
        .answer(&question("what's today's date ?"))
        .await;
    let text = answer.unwrap().text;
    assert!(text.contains("04 March 2031, 05:06 UTC"), "{text}");
}

#[tokio::test]
async fn the_planner_and_synthesiser_state_the_clock_they_are_given() {
    let chat = Arc::new(Chat::default());
    let retrieval = FakeRetrieval::serving([vec![evidence(1)]]);
    let answers = build_answers(retrieval, chat.clone(), None, fixed_clock(fixed()));
    let asked = question("what do I need to do today and what did I promise");
    answers.answer(&asked).await.unwrap();
    let prompts = chat.prompts();
    for stage in ["question_plan", "grounded_answer"] {
        let (_, system) = prompts.iter().find(|(name, _)| name == stage).expect(stage);
        assert!(system.contains(&clock_notice(fixed())), "{stage}: {system}");
    }
}

/// Where "since" ends and what the prompt says the time is, both.
#[tokio::test]
async fn catch_up_reads_the_clock_it_is_built_on() {
    let corpus = Corpus::holding([hit(42, GENERAL, "we shipped the new pricing page")]);
    let search: Arc<dyn SearchBackend> = corpus.clone();
    let chat = Arc::new(Chat::default());
    let clock = fixed_clock(fixed());
    let catchup = build_catch_up(&settings(&[]), &search, chat.clone(), clock);
    let text = "what did I miss in <#100> today";
    let request = catch_up_request(text).unwrap();
    catchup
        .summarise(&question(text), &request, None)
        .await
        .unwrap();

    let queries = corpus.queries.get();
    let midnight = Utc.with_ymd_and_hms(2031, 3, 4, 0, 0, 0).unwrap();
    let since: Vec<_> = queries.iter().map(|query| query.since).collect();
    assert_eq!(since, [Some(midnight)]);
    let prompts = chat.prompts();
    let [(_, system)] = &prompts[..] else {
        panic!("{prompts:?}")
    };
    assert!(system.contains(&clock_notice(fixed())), "{system}");
}
