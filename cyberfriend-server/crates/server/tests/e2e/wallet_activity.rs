//! "O que minha carteira fez essa semana?", read from the explorer.
//!
//! The whole process runs: routing, the proposal of a tool, the egress guard that admits the saved
//! wallet, the real provider over Blockscout's advanced filters and the node of Base for Aave's tokens
//! and prices, and the reply. The explorer serves a real week, reduced: a wallet whose supply to Aave
//! and withdrawal of liquidity were relayed, so neither is in the address's list of transactions, and
//! both must be in the answer.
use cyberfriend_adapters::{chain::deployments::DEPLOYMENTS, http::Response};
use cyberfriend_core::pydecimal::dec;
use regex::Regex;
use serde_json::json;

use crate::{
    activity_rows::{RELAYER_FEES, WALLET, base_week, lp_sent_tx},
    chain::{FakeChain, USDC, WETH, client},
    harness::{COLLEAGUE_CRYPTO, E2EBot, Edge, GENERAL, holdings::fails_with, web::Handler},
};

const BASE_EXPLORER: &str = "base.blockscout.com";
const FILTERS: &str = "/api/v2/advanced-filters";

fn explorer() -> Handler {
    let transactions = format!("/api/v2/addresses/{WALLET}/transactions");
    client(move |request| {
        let items = match request.url.path() {
            FILTERS => json!(base_week()),
            path if path == transactions => {
                let calls = json!([{"name": "data", "value": ["0x0c49ccbe", "0xfc6f7865"]}]);
                let decoded = json!({"method_id": "ac9650d8", "parameters": calls});
                json!([{"hash": lp_sent_tx(), "decoded_input": decoded}])
            }
            _ => json!([]),
        };
        Ok(Response::json(
            200,
            &json!({"items": items, "next_page_params": null}),
        ))
    })
}

/// Leo's wallet is saved, and Base has its week.
async fn leos_week() -> (E2EBot, crate::harness::Person) {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    bot.save_wallet(&leo, WALLET).await;
    let mut chain = FakeChain::new(DEPLOYMENTS[1]);
    chain.prices.extend([(WETH, dec("4000")), (USDC, dec("1"))]);
    chain.wrappers.extend([
        (
            WETH,
            (
                "0xd4a0e0b9149bcee3c920d2e00b5de09138fd8bb7",
                "0x24e6e0795b3c7c71d965fcc4f371803d1c1dca1e",
            ),
        ),
        (
            USDC,
            (
                "0x4e65fe4dba92790696d040ac24aa414708f5c0ab",
                "0x59dca05b6c26dbd64b5381374aaac5cd05644c28",
            ),
        ),
    ]);
    bot.serve_base(chain);
    bot.web.script(BASE_EXPLORER, explorer());
    (bot, leo)
}

#[tokio::test]
async fn a_dm_with_a_saved_wallet_lists_the_relayed_week_per_chain() {
    let (bot, leo) = leos_week().await;

    let turn = bot
        .dm(&leo)
        .say("o que minha carteira fez essa semana?")
        .await;

    assert_eq!(turn.edge(), Edge::Chain);
    assert!(
        !turn.searched,
        "the history of a wallet must never search the archive"
    );
    assert_eq!(
        turn.schemas,
        ["tools"],
        "one proposal of a tool, and no model writes the figures"
    );
    turn.assert_says(&[
        "_Período: ",
        "**Base** — 6 ações",
        "trocou 0,00399697 ETH → 10,2804 USDC",
        // The relayed actions, which the list of the address leaves out.
        "Aave: depositou 0,0222090 ETH (≈ US$ 88,84)",
        "Uniswap: saque de LP (liquidez e/ou taxas) — +10,5027 USDC",
        // The wallet's own multicall, named by the calls in it.
        "Uniswap: removeu liquidez — +48,367 USDC",
        &format!("enviou 0,009589 USDC (≈ US$ 0,01) para `{RELAYER_FEES}`"),
        "Ocultos: 1 transferência(s) de token não solicitada(s)",
        "**Ethereum**, **Arbitrum** — nenhuma atividade",
    ]);
    turn.assert_hides(&[COLLEAGUE_CRYPTO]);
    let explored = bot
        .web
        .calls
        .lock()
        .iter()
        .any(|request| request.url.path() == FILTERS);
    assert!(explored);
    turn.assert_portuguese();
}

#[tokio::test]
async fn the_same_question_in_a_channel_redacts_every_counterparty() {
    let (bot, leo) = leos_week().await;

    let turn = bot
        .channel(GENERAL, &leo)
        .say("what did my wallet do this week?")
        .await;

    assert_eq!(turn.edge(), Edge::Chain);
    assert!(!turn.searched);
    turn.assert_says(&[
        "sent 0.009589 USDC (≈ $0.01) to an external address",
        "Aave: supplied 0.0222090 ETH",
    ]);
    let address = Regex::new("0x[0-9a-fA-F]{40}").unwrap();
    assert!(!address.is_match(&turn.text()), "{}", turn.text());
}

#[tokio::test]
async fn an_explorer_that_fails_is_said_and_never_read_as_no_activity() {
    let (bot, leo) = leos_week().await;
    bot.web.script("arbitrum.blockscout.com", fails_with(503));

    let turn = bot.dm(&leo).say("what did my wallet do this week?").await;

    assert_eq!(turn.edge(), Edge::Chain);
    turn.assert_says(&[
        "**Arbitrum** — could not be read (could not be reached)",
        "**Ethereum** — no activity",
    ]);
}
