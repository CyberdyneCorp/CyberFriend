//! Wallet balances: whose address may leave, and what a failure looks like.
//!
//! Rooting means the assistant can look up an address *the asker typed* and not one it read in a
//! channel. Otherwise anyone able to ask it a question could sweep every address mentioned across the
//! channels it can read.
use std::sync::Arc;

use cyberfriend_adapters::{
    chain::{
        provider::{PriceLookup, PricedAsset, WALLET_TOOL, WalletProvider},
        registration::{ChainToolsConfig, build_chain_tools},
        rpc::ChainReader,
        tokens::{BASE, ETHEREUM, tokens_for},
    },
    http::{HttpError, Response},
    mcp_client::session::{ToolResult, ToolSession},
    web::{limits::CallBudget, local::LocalTools},
};
use cyberfriend_core::{
    app::{
        egress::{
            CHAIN_BALANCES_PROVIDER, EgressGuard, EgressRequest, ProvenancedQuery, QueryOrigin,
            authorized, closed_vocabulary_for, keep_asker_words,
        },
        routing::wallet_question,
    },
    domain::{
        chain::{find_addresses, is_address, normalise},
        identity::PersonRef,
    },
    pydecimal::dec,
};
use serde_json::{Value, json};

use crate::support::{Client, Sent, arguments, body, call, clearance, client};

const ADDRESS: &str = "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045";
const OTHER: &str = "0x00000000219ab540356cBB839Cbe05303d7705Fa";

// --- the rule about whose words an address may be ------------------------------------

#[test]
fn an_address_the_asker_typed_survives_rooting() {
    let question = format!("what does {ADDRESS} hold on base?");
    assert_eq!(keep_asker_words(ADDRESS, &question), ADDRESS);
}

/// An address that appears in a message rather than in the question must not become a lookup.
#[test]
fn an_address_the_asker_did_not_type_is_stripped_to_nothing() {
    let question = format!("what does {ADDRESS} hold on base?");
    assert_eq!(keep_asker_words(OTHER, &question), "");
}

#[test]
fn the_guard_refuses_an_address_from_retrieved_content() {
    let query = ProvenancedQuery::from_asker(&format!("what does {ADDRESS} hold?"));
    let query = query.derived(OTHER, QueryOrigin::RetrievedContent);
    let asker = PersonRef::new("discord", 7);
    let request = EgressRequest::new(asker, query, CHAIN_BALANCES_PROVIDER);
    assert!(EgressGuard::default().authorize(&request).is_err());
}

/// Were the server name ever added to that table, every real lookup would be refused as a non-member
/// and the tool would simply never seem to work.
#[test]
fn the_wallet_provider_is_not_held_to_a_closed_vocabulary() {
    assert!(closed_vocabulary_for(CHAIN_BALANCES_PROVIDER).is_none());
}

// --- the structural gate --------------------------------------------------------

#[test]
fn well_formed_addresses_are_accepted() {
    for text in [ADDRESS, &ADDRESS.to_lowercase(), &format!("  {ADDRESS}  ")] {
        assert!(is_address(text), "{text:?}");
    }
}

#[test]
fn anything_that_is_not_an_address_is_rejected() {
    for text in [
        "balance",
        "base",
        "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA960", // one short
        "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045ff", // one long
        &format!("{ADDRESS}extra"),
        &format!("prefix{ADDRESS}"),
        "0xZZZZ6BF26964aF9D7eEd9e03E53415D37aA96045",
        "",
    ] {
        assert!(!is_address(text), "{text:?}");
    }
}

/// EIP-55 mixes case as a checksum and rooting compares case-folded, so a model may echo a
/// different case than the asker typed.
#[test]
fn an_address_is_lowercased_before_it_is_sent() {
    assert_eq!(normalise(ADDRESS), ADDRESS.to_lowercase());
}

#[test]
fn addresses_are_found_in_order_without_duplicates() {
    let text = format!("{ADDRESS} then {OTHER} then {}", ADDRESS.to_lowercase());
    let expected = [ADDRESS.to_lowercase(), OTHER.to_lowercase()];
    assert_eq!(find_addresses(&text), expected);
}

// --- reading a chain ---------------------------------------------------------------

/// A node answering a batch with these results in order, and zero past them.
pub fn rpc(results: &'static [&'static str]) -> Client {
    client(move |request| {
        let Value::Array(batch) = body(request) else {
            panic!("balances are read in one batch");
        };
        let answer = |call: &Value| {
            let index = usize::try_from(call["id"].as_u64().unwrap()).unwrap();
            let result = results.get(index).unwrap_or(&"0x0");
            json!({"jsonrpc": "2.0", "id": call["id"], "result": result})
        };
        Ok(Response::json(200, &batch.iter().map(answer).collect()))
    })
}

pub const ONE_ETHER: &str = "0xde0b6b3a7640000";
pub const FIVE_USDC: &str = "0x4c4b40";

#[tokio::test]
async fn a_chain_reports_its_native_and_token_balances() {
    let reader = ChainReader::new(ETHEREUM, "key", rpc(&[ONE_ETHER, FIVE_USDC]));
    let found = reader.balances(ADDRESS, tokens_for(&ETHEREUM)).await;

    assert!(found.ok());
    assert_eq!(found.native, Some(dec("1")));
    let tokens = found.tokens.iter();
    let tokens: Vec<_> = tokens.map(|h| (&*h.symbol, h.amount.clone())).collect();
    assert_eq!(tokens, [("USDC", dec("5"))]);
}

#[tokio::test]
async fn a_zero_token_balance_is_not_listed() {
    let reader = ChainReader::new(ETHEREUM, "key", rpc(&[ONE_ETHER]));
    let found = reader.balances(ADDRESS, tokens_for(&ETHEREUM)).await;
    assert!(found.ok());
    assert!(found.tokens.is_empty());
}

/// "Could not be read" and "holds nothing" are indistinguishable once they are prose, and only one
/// of them is a reason to worry.
#[tokio::test]
async fn an_unreachable_chain_is_reported_not_rendered_as_empty() {
    let refuse = client(|_| Err(HttpError::Connection("refused".into())));
    let reader = ChainReader::new(ETHEREUM, "key", refuse);
    let found = reader.balances(ADDRESS, tokens_for(&ETHEREUM)).await;

    assert!(!found.ok());
    assert!(!found.unreachable.is_empty());
    assert_eq!(found.native, None);
}

#[test]
fn the_endpoint_key_never_reaches_a_log_message() {
    let reader = ChainReader::new(ETHEREUM, "s3cret-key", rpc(&[]));
    let shown = reader.redact("failed for https://x/v3/s3cret-key");
    assert!(!shown.contains("s3cret-key"));
}

// --- the guarded provider -------------------------------------------------------------

fn provider(client: &Client) -> WalletProvider {
    let reader = |chain| ChainReader::new(chain, "key", client.clone());
    let readers = [ETHEREUM, BASE].map(reader).into();
    WalletProvider::new(readers, CallBudget::new(3).unwrap()).unwrap()
}

/// What the wallet holds, asked by somebody who typed its address.
async fn look_up(provider: &WalletProvider) -> ToolResult {
    let question = format!("what does {ADDRESS} hold?");
    let cleared = clearance(CHAIN_BALANCES_PROVIDER, ADDRESS, &question);
    call(provider, cleared, WALLET_TOOL, json!({"address": ADDRESS})).await
}

#[tokio::test]
async fn a_cleared_address_is_looked_up() {
    let result = look_up(&provider(&rpc(&["0x1bc16d674ec80000"]))).await;

    assert!(!result.is_error);
    let text = result.text;
    assert!(text.contains("**Ethereum**\n- 2.000000 ETH"), "{text}");
    assert!(text.contains("**Base**\n- 2.000000 ETH"), "{text}");
}

/// Rooting admits any word the asker wrote; the gate stops the rest reaching an endpoint.
#[tokio::test]
async fn a_rooted_word_that_is_not_an_address_is_refused() {
    let sent = Sent::default();
    let provider = provider(&sent.recording(rpc(&[])));
    let cleared = clearance(CHAIN_BALANCES_PROVIDER, "balance", "what is my balance");
    let result = call(
        &provider,
        cleared,
        WALLET_TOOL,
        json!({"address": "balance"}),
    )
    .await;

    assert!(result.is_error);
    assert!(result.text.contains("not_an_address"));
    assert_eq!(sent.len(), 0);
}

#[tokio::test]
async fn without_a_clearance_nothing_is_looked_up() {
    let sent = Sent::default();
    let provider = provider(&sent.recording(rpc(&[ONE_ETHER])));
    let address = arguments(json!({"address": ADDRESS}));

    let result = provider.call_tool(WALLET_TOOL, &address).await.unwrap();

    assert!(result.is_error);
    assert!(result.text.contains("egress_refused"));
    assert_eq!(sent.len(), 0);
}

/// Why the chains are read with `join_all` and never `tokio::spawn`: a spawned task has no clearance.
#[tokio::test]
async fn a_spawned_lookup_has_no_clearance() {
    let sent = Sent::default();
    let provider = provider(&sent.recording(rpc(&[ONE_ETHER])));
    let cleared = clearance(CHAIN_BALANCES_PROVIDER, ADDRESS, ADDRESS);
    let spawned = authorized(cleared, async move {
        let address = arguments(json!({"address": ADDRESS}));
        let task = tokio::spawn(async move { provider.call_tool(WALLET_TOOL, &address).await });
        task.await.unwrap().unwrap()
    });

    assert!(spawned.await.text.contains("egress_refused"));
    assert_eq!(sent.len(), 0);
}

#[tokio::test]
async fn an_unknown_tool_is_refused() {
    let address = arguments(json!({"address": ADDRESS}));
    let refused = provider(&rpc(&[])).call_tool("transfer", &address).await;
    assert!(refused.unwrap().is_error);
}

#[tokio::test]
async fn the_provider_offers_exactly_one_read_only_tool() {
    let tools = provider(&rpc(&[])).list_tools().await.unwrap();
    let [tool] = <[_; 1]>::try_from(tools).unwrap();
    assert_eq!(tool.name, WALLET_TOOL);
    assert!(!tool.effect.mutates());
}

#[tokio::test]
async fn one_chain_failing_still_reports_the_other() {
    let ethereum = rpc(&[ONE_ETHER]);
    let flaky = client(|request| {
        assert!(request.host().contains("base-mainnet"));
        Err(HttpError::Connection("refused".into()))
    });
    let hosts = [
        ("mainnet.infura.io", ethereum),
        ("base-mainnet.infura.io", flaky),
    ];
    let result = look_up(&provider(&crate::support::by_host(hosts))).await;

    assert!(!result.is_error);
    assert!(result.text.contains("could not be read"));
    assert!(result.text.contains("1.000000 ETH"));
}

/// Two thousand dollars, whatever is asked.
pub struct Priced;

#[async_trait::async_trait]
impl PriceLookup for Priced {
    async fn usd_price(&self, symbol: &str) -> Option<PricedAsset> {
        Some(PricedAsset {
            symbol: symbol.into(),
            usd: dec("2000"),
            as_of: "2026-09-18T10:00Z".into(),
            source: "CoinGecko",
        })
    }
}

#[tokio::test]
async fn usd_values_use_the_market_price_and_state_its_age() {
    let provider = provider(&rpc(&[ONE_ETHER])).with_prices(Some(Arc::new(Priced)));
    let text = look_up(&provider).await.text;
    assert!(
        text.contains("1.000000 ETH (~$2,000.00 at 2026-09-18T10:00Z)"),
        "{text}"
    );
}

/// A token nobody listed is invisible to this lookup, not absent.
#[tokio::test]
async fn the_answer_names_the_limit_of_the_token_set() {
    let result = look_up(&provider(&rpc(&[ONE_ETHER]))).await;
    assert!(result.text.contains("not visible to this lookup"));
}

// --- registration -----------------------------------------------------------------------

fn built(key: Option<&str>) -> LocalTools {
    let config = ChainToolsConfig {
        infura_key: key.map(Into::into),
        ..ChainToolsConfig::default()
    };
    build_chain_tools(&config, &rpc(&[]), None, None).unwrap()
}

/// A tool the model can see but cannot use is one it will plan around and then fail on.
#[test]
fn no_key_registers_nothing() {
    for key in [None, Some(""), Some("  ")] {
        let tools = built(key);
        assert!(
            tools.servers.is_empty() && tools.allowlist.is_empty(),
            "{key:?}"
        );
    }
}

#[test]
fn a_key_registers_only_read_only_tools() {
    let tools = built(Some("k"));
    assert_eq!(
        tools.server_names(),
        [CHAIN_BALANCES_PROVIDER, "defi_positions"]
    );
    let names: Vec<_> = tools.allowlist.iter().map(|entry| &*entry.tool).collect();
    let expected = [
        "wallet_balances",
        "liquidity_positions",
        "lending_positions",
        "defi_positions",
        "portfolio_summary",
        "wallet_activity",
    ];
    assert_eq!(names, expected);
    for entry in &tools.allowlist {
        assert!(!entry.effect.unwrap().mutates());
        assert!(!entry.mutation_enabled);
    }
    for server in &tools.servers {
        assert!(!server.target.contains("/v3/"), "no key: {}", server.target);
    }
}

// --- the route that makes the tool reachable ---------------------------------------------

/// A balance is never in the corpus. The first question is verbatim from production, where it was
/// answered from a channel message about a colleague's crypto project.
#[test]
fn a_question_naming_an_address_goes_to_the_chain() {
    let asked = "0xD5C95aF87F6e1E83507AC96b2eE4484B9AFEbDd5";
    for question in [
        asked,
        &format!("qual o saldo da carteira {asked}?"),
        &format!("what does {asked} hold on base"),
        &format!("quanto tem na wallet {asked}"),
    ] {
        let found = wallet_question(question).unwrap_or_else(|| panic!("{question}"));
        assert_eq!(found.address, Some(asked.to_lowercase()), "{question}");
    }
}

#[test]
fn a_wallet_question_with_no_address_asks_for_one() {
    let found = wallet_question("qual o balanco da carteira?").unwrap();
    assert_eq!(found.address, None);
}

/// The bound in the other direction: an address can be what a question is *about*, and that question
/// belongs to the corpus.
#[test]
fn questions_about_the_conversation_still_reach_the_corpus() {
    for question in [
        "what did people say about 0xD5C95aF87F6e1E83507AC96b2eE4484B9AFEbDd5",
        "o que o pessoal falou sobre a carteira 0xD5C95aF87F6e1E83507AC96b2eE4484B9AFEbDd5",
        "quem mencionou 0xD5C95aF87F6e1E83507AC96b2eE4484B9AFEbDd5",
        "what was decided about the deploy last week",
        "what did people ask me to do today",
        "qual o valor do Ethereum ?",
    ] {
        assert!(wallet_question(question).is_none(), "{question}");
    }
}
