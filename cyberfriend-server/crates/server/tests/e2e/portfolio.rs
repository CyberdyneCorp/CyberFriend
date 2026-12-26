//! "Quanto eu tenho no total?", answered from the chain.
//!
//! The question names no wallet and no position, so it once went to the archive and was answered from a
//! colleague's message about their project's treasury. Here the whole process runs: routing, the
//! proposal of a tool, the egress guard that admits the saved wallet, the real provider over the fake
//! nodes, and the reply. Base holds the figures; Ethereum and Arbitrum hold nothing.
use cyberfriend_adapters::chain::abi;

use crate::{
    chain::{client, lock},
    harness::{
        COLLEAGUE_CRYPTO, E2EBot, Edge, GENERAL, Turn,
        holdings::{
            AAVE_NET_USD, BASE_HOST, MAINNET, TOTAL_USD, WALLET, WALLET_USD, base_chain, feeds, pt,
            serve_feeds,
        },
        web::PRICE_HOST,
    },
};

const TYPED: &str = "0xb26b9a0d4fa4f2a1b7f6dd1c3b9a1e2f5c3d75e0";
const ACCOUNT_DATA: &str = "0xbf92857c";

fn assert_from_the_chain(turn: &Turn) {
    assert_eq!(turn.edge(), Edge::Chain, "{}", turn.text());
    assert!(
        !turn.searched,
        "a question about a portfolio must never search the archive"
    );
}

#[tokio::test]
async fn quanto_eu_tenho_no_total_sums_every_chain_and_never_searches() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    bot.save_wallet(&leo, WALLET).await;
    bot.serve_base(base_chain());

    let turn = bot.dm(&leo).say("quanto eu tenho no total?").await;

    assert_from_the_chain(&turn);
    assert_eq!(
        turn.schemas,
        ["tools"],
        "one proposal of a tool, and no model writes the figures"
    );
    let (total, aave) = (pt(TOTAL_USD), pt(AAVE_NET_USD));
    assert_eq!(turn.sent.len(), 1);
    turn.assert_says(&[
        &format!("**Base** — US$ {total}"),
        // Only Aave's list of reserves finds it.
        "0,00012054 cbBTC",
        &format!("Aave líquido US$ {aave}"),
        "**Ethereum**, **Arbitrum** — nada",
        &format!("**Total ≈ US$ {total}**"),
        "Não incluído:",
    ]);
    turn.assert_hides(&[COLLEAGUE_CRYPTO]);
    turn.assert_portuguese();
}

#[tokio::test]
async fn a_chain_that_cannot_be_read_makes_the_total_a_lower_bound() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    bot.save_wallet(&leo, WALLET).await;
    let mut chain = base_chain();
    chain.reverting.insert(ACCOUNT_DATA); // On both attempts.
    bot.serve_base(chain);

    let turn = bot.dm(&leo).say("what is my portfolio worth?").await;

    assert_from_the_chain(&turn);
    turn.assert_says(&[&format!(
        "**At least ${WALLET_USD}** — not read: Base (Aave)"
    )]);
    turn.assert_hides(&["Total ≈"]);
    let sent = bot.web.sent_to(BASE_HOST);
    let bodies = sent
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body));
    let reads = bodies.filter(|body| body.contains(ACCOUNT_DATA)).count();
    assert_eq!(reads, 2, "what failed is tried once more, and only once");
}

#[tokio::test]
async fn without_a_saved_wallet_the_address_is_asked_for() {
    let bot = E2EBot::start().await;
    let ana = bot.person("Ana").await;

    let turn = bot.dm(&ana).say("quanto eu tenho no total?").await;

    assert_eq!(turn.edge(), Edge::None);
    assert!(turn.text().starts_with("Qual carteira?"), "{}", turn.text());
    turn.assert_portuguese();
}

#[tokio::test]
async fn e_no_total_after_a_balance_question_sums_that_wallet() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    bot.serve_base(base_chain());

    let first = dm.say(&format!("qual o saldo da carteira {WALLET}?")).await;
    assert_eq!(first.edge(), Edge::Chain);

    let follow_up = dm.say("e no total?").await;

    assert_from_the_chain(&follow_up);
    follow_up.assert_says(&[&format!("**Total ≈ US$ {}**", pt(TOTAL_USD))]);
}

/// The footer quotes the header of the tool, which once named every wallet in full to the whole
/// channel, the saved one too.
#[tokio::test]
async fn in_a_channel_no_full_address_is_posted() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    bot.save_wallet(&leo, WALLET).await;
    bot.serve_base(base_chain());

    let question = format!("what is my portfolio worth with {TYPED}?");
    let turn = bot.channel(GENERAL, &leo).say(&question).await;

    assert_from_the_chain(&turn);
    turn.assert_says(&["…3d68", "…75e0"]);
    let posted = turn.text().to_lowercase();
    for address in [WALLET, TYPED] {
        assert!(!posted.contains(&address[2..]), "{address}: {posted}");
    }
}

/// The provider of positions is given a lookup of prices. Without it, ether goes without a price
/// whenever Aave's oracle fails. With no CoinGecko key the lookup is Chainlink's ETH/USD feed, and
/// CoinGecko, which refuses everybody who has no key, is never asked.
#[tokio::test]
async fn ether_is_priced_by_chainlink_when_the_oracle_is_down() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    bot.save_wallet(&leo, WALLET).await;
    let chain = base_chain().shared();
    let oracle = abi::AAVE_ASSET_PRICE.trim_start_matches("0x");
    let oracle_down = client(move |request| {
        let mut chain = lock(&chain);
        let asked = String::from_utf8_lossy(&request.body).contains(oracle);
        chain.reverting = asked.then_some(abi::AGGREGATE3).into_iter().collect();
        Ok(chain.handle(request))
    });
    bot.web.script(BASE_HOST, oracle_down);
    bot.web
        .script(MAINNET, serve_feeds(feeds("63210", "2672.57")));

    let turn = bot.dm(&leo).say("what is my portfolio worth?").await;

    assert_from_the_chain(&turn);
    turn.assert_says(&["ETH from Chainlink"]);
    assert!(
        !bot.web.sent_to(MAINNET).is_empty(),
        "the ETH/USD feed was never read"
    );
    assert!(bot.web.sent_to(PRICE_HOST).is_empty());
}
