//! A preferred currency: said once, then beside every figure in dollars.
//!
//! The introduction is recognised and saved, the price goes through the market route to CoinGecko, the
//! portfolio through the provider of positions to the nodes, and the rate to Frankfurter, the only
//! other host a second figure may reach. When the host of the rate fails, the answer is in dollars.
use std::collections::BTreeSet;

use regex::Regex;
use serde_json::json;

use crate::{
    chain::V3Position,
    harness::{
        Deployment, E2EBot, Edge,
        holdings::{
            AAVE_NET_USD, COINGECKO_KEY, FX_HOST, MAINNET, TOTAL_USD, WALLET, base_chain, bitcoin,
            coingecko_refused, fails_with, feeds, fx, pt, serve_feeds,
        },
        web::PRICE_HOST,
    },
};

const RATE: &str = "BRL pela taxa de referência diária: 1 USD = 5,4600 BRL";
/// The totals of `holdings` and 63,210 dollars, at 5.46.
const TOTAL_BRL: &str = "R$ 68.567,44";
const AAVE_NET_BRL: &str = "R$ 68.130,83";
const BITCOIN: &str = "Bitcoin (BTC): 63,210 USD";
const BITCOIN_BRL: &str = "Bitcoin (BTC): 63,210 USD (R$ 345.126,60)";

/// The market tools on and a CoinGecko key, so CoinGecko is asked first. Without one Chainlink answers.
async fn market_bot() -> E2EBot {
    let changes = [
        ("MARKET_TOOLS_ENABLED", "true"),
        ("COINGECKO_API_KEY", COINGECKO_KEY),
    ];
    Deployment::with(&changes).start().await
}

#[tokio::test]
async fn an_introduction_with_a_currency_saves_it_and_confirms_in_portuguese() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);

    let turn = dm.say("Oi, me chamo Leo, moro no Brasil e uso reais").await;

    assert_eq!(turn.edge(), Edge::None);
    turn.assert_says(&["✓ Moeda preferida: **real brasileiro (BRL)**"]);
    assert_eq!(bot.facts_of(&leo).await["preferred_currency"], "BRL");
    turn.assert_portuguese();

    let shown = dm.say("o que você sabe sobre mim?").await;
    shown.assert_says(&["• Moeda preferida: **real brasileiro (BRL)**"]);
}

#[tokio::test]
async fn an_unsupported_currency_is_refused_with_the_supported_ones() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;

    let turn = bot.dm(&leo).say("minha moeda é o peso argentino").await;

    turn.assert_says(&["Não salvei isso como sua moeda preferida", "BRL"]);
    assert!(!bot.facts_of(&leo).await.contains_key("preferred_currency"));
}

#[tokio::test]
async fn the_bitcoin_price_is_shown_in_dollars_and_reais() {
    let bot = market_bot().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.say("prefiro ver em reais").await;
    bot.web.script(PRICE_HOST, bitcoin());
    bot.web.script(FX_HOST, fx());

    let turn = dm.say("qual o preço do bitcoin?").await;

    assert_eq!(turn.edge(), Edge::Market);
    assert!(!turn.searched);
    turn.assert_says(&[BITCOIN_BRL, RATE]);
    assert_eq!(bot.web.sent_to(FX_HOST).len(), 1);
}

/// The outage of production: CoinGecko answers 403, and the price still comes, in Portuguese, from
/// Chainlink's feed.
#[tokio::test]
async fn with_coingecko_refusing_the_bitcoin_price_comes_from_chainlink() {
    let bot = market_bot().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.say("prefiro ver em reais").await;
    bot.web.script(PRICE_HOST, coingecko_refused());
    bot.web
        .script(MAINNET, serve_feeds(feeds("63210.12", "2672.57")));
    bot.web.script(FX_HOST, fx());

    let turn = dm.say("qual o preço do bitcoin?").await;

    let asked: BTreeSet<String> = [PRICE_HOST, MAINNET, FX_HOST].map(str::to_owned).into();
    assert_eq!(turn.hosts, asked);
    assert!(!turn.searched);
    turn.assert_says(&[
        "Bitcoin (BTC): 63,210.12 USD (R$ 345.127,26)",
        RATE,
        "time: 2026-09-01 11:59 UTC -- quote time reported by Chainlink",
        "https://data.chain.link/feeds/ethereum/mainnet/btc-usd",
    ]);
    turn.assert_hides(&["stale"]);
    assert_eq!(bot.web.sent_to(MAINNET).len(), 1);
    turn.assert_portuguese();
}

/// The second question reads no new price, and still gets the figure its own asker wants: reais for
/// Leo and dollars for Ana.
#[tokio::test]
async fn a_cached_price_is_converted_again_for_each_asker() {
    let bot = market_bot().await;
    let (leo, ana) = (bot.person("Leo").await, bot.person("Ana").await);
    let dm = bot.dm(&leo);
    dm.say("prefiro ver em reais").await;
    bot.web.script(PRICE_HOST, bitcoin());
    bot.web.script(FX_HOST, fx());

    let first = dm.say("qual o preço do bitcoin?").await;
    let again = dm.say("e o preço do bitcoin agora?").await;
    let other = bot.dm(&ana).say("qual o preço do bitcoin?").await;

    first.assert_says(&[BITCOIN_BRL]);
    again.assert_says(&[BITCOIN_BRL]);
    other.assert_says(&[BITCOIN]);
    other.assert_hides(&["R$"]); // One asker's currency never reaches another.
    assert_eq!(bot.web.sent_to(PRICE_HOST).len(), 1, "read once");
}

#[tokio::test]
async fn with_the_rate_host_failing_the_price_is_in_dollars_only() {
    let bot = market_bot().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.say("prefiro ver em reais").await;
    bot.web.script(PRICE_HOST, bitcoin());
    bot.web.script(FX_HOST, fails_with(503));

    let turn = dm.say("qual o preço do bitcoin?").await;

    assert_eq!(turn.edge(), Edge::Market);
    assert!(
        format!("{}\n", turn.text()).contains(&format!("{BITCOIN}\n")),
        "{}",
        turn.text()
    );
    turn.assert_hides(&["R$", "BRL"]);
}

#[tokio::test]
async fn the_portfolio_shows_both_until_the_preference_is_forgotten() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    bot.save_wallet(&leo, WALLET).await;
    dm.say("moeda preferida: BRL").await;
    bot.serve_base(base_chain());
    bot.web.script(FX_HOST, fx());
    let (total, aave) = (pt(TOTAL_USD), pt(AAVE_NET_USD));

    let turn = dm.say("quanto eu tenho no total?").await;

    assert_eq!(turn.edge(), Edge::Chain);
    assert!(!turn.searched);
    turn.assert_says(&[
        &format!("**Total ≈ US$ {total} ({TOTAL_BRL})**"),
        &format!("Aave líquido US$ {aave} ({AAVE_NET_BRL})"),
        RATE,
    ]);
    assert_eq!(
        bot.web.sent_to(FX_HOST).len(),
        1,
        "one rate for each answer"
    );
    turn.assert_portuguese();

    dm.slash("forget", json!({"scope": "everywhere"})).await;
    bot.save_wallet(&leo, WALLET).await;
    let after = dm.say("quanto eu tenho no total?").await;

    after.assert_says(&[&format!("**Total ≈ US$ {total}**")]);
    after.assert_hides(&["R$"]);
}

#[tokio::test]
async fn with_the_rate_host_failing_the_portfolio_is_in_dollars_only() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    bot.save_wallet(&leo, WALLET).await;
    dm.say("prefiro ver em reais").await;
    bot.serve_base(base_chain());
    bot.web.script(FX_HOST, fails_with(503));

    let turn = dm.say("quanto eu tenho no total?").await;

    turn.assert_says(&[&format!("**Total ≈ US$ {}**", pt(TOTAL_USD))]);
    turn.assert_hides(&["R$"]);
}

#[tokio::test]
async fn forgetting_the_currency_by_name_removes_only_it() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.say("Oi, me chamo Leo, moro no Brasil e uso reais").await;

    let turn = dm.say("esqueça minha moeda").await;

    assert_eq!(turn.text(), "Pronto. Não tenho mais sua moeda preferida.");
    let facts = bot.facts_of(&leo).await;
    assert!(!facts.contains_key("preferred_currency"));
    assert_eq!(facts["preferred_name"], "Leo");
}

/// The answer about positions, not only the portfolio: every value in dollars is followed by reais, and
/// the rate is read once.
#[tokio::test]
async fn liquidity_and_aave_positions_show_both_figures() {
    const POOL: &str = "0xdddddddddddddddddddddddddddddddddddddddd";
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.say("prefiro ver em reais").await;
    let mut chain = base_chain();
    let position = V3Position {
        owner: WALLET,
        pool: POOL,
        tick_lower: -199_560,
        tick_upper: -195_770,
        liquidity: 10_u128.pow(15),
    };
    chain.v3.insert(4242, position);
    chain.ticks.insert(POOL.to_owned(), -197_404);
    bot.serve_base(chain);
    bot.web.script(FX_HOST, fx());

    let question = format!("quais as posições de liquidez e no Aave da carteira {WALLET}?");
    let turn = dm.say(&question).await;

    assert_eq!(turn.edge(), Edge::Chain);
    assert!(!turn.searched);
    let account = "Collateral $16,974.73 (R$ 92.682,03) · Debt $15,221.12 (R$ 83.107,32)";
    turn.assert_says(&[account]);
    let text = turn.text();
    let both = r"≈ \$[\d,.]+ \(R\$ [\d.]+,\d\d\)";
    for line in ["Holds: .* ", "Uncollected: .* ", r"0\.8386 WETH "] {
        let shown = Regex::new(&format!("{line}{both}")).unwrap();
        assert!(shown.is_match(&text), "{line}: {text}");
    }
    let footnotes = text.matches("BRL pela taxa de referência diária").count();
    assert_eq!(footnotes, 1);
    assert_eq!(
        bot.web.sent_to(FX_HOST).len(),
        1,
        "one rate for each answer"
    );
}
