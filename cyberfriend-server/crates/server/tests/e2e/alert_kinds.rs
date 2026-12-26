//! Alerts about a price, and warnings near the edge of a range: asked for in words, fired by the sweep.
//!
//! A request about a price reads one constant request of CoinGecko and no wallet, or, when CoinGecko
//! refuses, one constant read of the Chainlink feeds. The sweep reads it again, once for all alerts,
//! and messages on the crossing in the language the alert was asked in. A warning near the edge is a
//! range alert with a distance: the confirmation shows how far the nearer edge is now, and the sweep
//! warns once when the position comes that close.
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use cyberfriend_adapters::http::Response;
use cyberfriend_core::pydecimal::dec;
use serde_json::json;
use sqlx::types::Decimal;

use crate::{
    chain::{client, lock},
    discord_wire::Via,
    harness::{
        Deployment, E2EBot,
        holdings::{
            COINGECKO_KEY, MAINNET, POOL, TOKEN_ID, WATCHED, coingecko, coingecko_refused, feeds,
            position_chain,
        },
        web::PRICE_HOST,
    },
};

const QUOTED_AT: i64 = 1_788_264_000; // 2026-09-01 12:00 UTC

/// Alerts on and a CoinGecko key, so CoinGecko is asked first. The market tools stay off.
async fn alerts_bot() -> E2EBot {
    let changes = [
        ("ALERTS_ENABLED", "true"),
        ("COINGECKO_API_KEY", COINGECKO_KEY),
    ];
    Deployment::with(&changes).start().await
}

fn hosts(hosts: &[&str]) -> BTreeSet<String> {
    hosts.iter().map(|host| (*host).to_owned()).collect()
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    id: i64,
    kind: String,
    chain: Option<String>,
    address: Option<String>,
    address_source: Option<String>,
    asset: Option<String>,
    direction: Option<String>,
    price_level: Option<Decimal>,
    edge_percent: Option<Decimal>,
    language: String,
    state: String,
    token_id: Option<Decimal>,
}

/// The one alert there is.
async fn row(bot: &E2EBot) -> Row {
    let rows = sqlx::query_as(
        "SELECT id, kind, chain, address, address_source, asset, direction, price_level, \
         edge_percent, language, state, token_id FROM position_alert ORDER BY id",
    );
    let mut rows: Vec<Row> = rows.fetch_all(bot.pool()).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:#?}");
    rows.remove(0)
}

async fn alerts(bot: &E2EBot) -> i64 {
    bot.database()
        .value("SELECT count(*) FROM position_alert")
        .await
}

#[tokio::test]
async fn a_price_alert_is_asked_confirmed_and_fires_once_in_portuguese() {
    let bot = alerts_bot().await;
    let btc = Arc::new(Mutex::new(97_412.35));
    let quoted = btc.clone();
    let market = client(move |_| {
        Ok(Response::json(
            200,
            &coingecko(*lock(&quoted), 2480.50, QUOTED_AT),
        ))
    });
    bot.web.script(PRICE_HOST, market);
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    // Known to the bot, as anybody who has spoken to it is. No wallet has a part in this.
    bot.save_wallet(&leo, WATCHED).await;

    let asked = dm.say("avisa quando o BTC passar de 100k").await;

    asked.assert_no_reasoning();
    assert_eq!(
        asked.hosts,
        hosts(&[PRICE_HOST]),
        "the price is read, and never a chain"
    );
    let offer = asked.with_buttons();
    let price = "• **BTC** acima de **US$ 100.000** · agora **US$ 97.412,35** (CoinGecko,";
    asked.assert_says(&[price]);
    asked.assert_hides(&[WATCHED]);
    asked.assert_portuguese();
    assert_eq!(alerts(&bot).await, 0);

    let confirmed = dm.press(offer, "Confirmar").await;
    let done = confirmed.only();
    assert!(done.content.starts_with("Pronto. Estou acompanhando:"));
    let stored = row(&bot).await;
    assert_eq!(stored.kind, "price");
    assert_eq!(
        (stored.chain, stored.address, stored.address_source),
        (None, None, None)
    );
    assert_eq!(stored.asset.as_deref(), Some("BTC"));
    assert_eq!(stored.direction.as_deref(), Some("above"));
    assert_eq!(stored.price_level, Some(Decimal::from(100_000)));
    assert_eq!((&*stored.language, &*stored.state), ("pt", "below"));
    confirmed.assert_says(&[&format!("**{}** — BTC acima de US$ 100.000", stored.id)]);

    let before = bot.web.sent_to(PRICE_HOST).len();
    *lock(&btc) = 100_412.35;
    let crossed = bot.sweep_alerts().await;

    let told = crossed.only();
    assert_eq!(told.via, Via::Dm);
    let news = "🔔 **Alerta** — o BTC **passou de US$ 100.000**: agora US$ 100.412,35 \
                (CoinGecko, 2026-09-01 12:00 UTC).";
    assert!(told.content.starts_with(news), "{}", told.content);
    crossed.assert_says(&[&format!("`/alert delete {}`", stored.id)]);
    crossed.assert_portuguese();
    assert_eq!(crossed.hosts, hosts(&[PRICE_HOST]));
    assert_eq!(bot.web.sent_to(PRICE_HOST).len(), before + 1);

    assert!(
        bot.sweep_alerts().await.sent.is_empty(),
        "still above is not news"
    );
    assert_eq!(row(&bot).await.state, "above");

    bot.discord.speaks(leo.id, "pt-BR");
    let listed = dm.slash("alert list", json!({})).await;
    let above = format!(
        "**{}** - BTC acima de US$ 100.000 - acima do nível",
        stored.id
    );
    listed.assert_says(&[&above]);
}

#[tokio::test]
async fn with_coingecko_refusing_a_price_alert_is_offered_and_fires_from_chainlink() {
    let bot = alerts_bot().await;
    let feeds = Arc::new(Mutex::new(feeds("97412.35", "2480.50")));
    let served = feeds.clone();
    bot.web.script(PRICE_HOST, coingecko_refused());
    bot.web.script(
        MAINNET,
        client(move |request| Ok(lock(&served).handle(request))),
    );
    let leo = bot.person("Leo").await;
    bot.save_wallet(&leo, WATCHED).await; // Known to the bot.
    let dm = bot.dm(&leo);

    let asked = dm.say("avisa quando o BTC passar de 100k").await;

    assert_eq!(
        asked.hosts,
        hosts(&[PRICE_HOST, MAINNET]),
        "CoinGecko first, then the feed"
    );
    let price = "• **BTC** acima de **US$ 100.000** · agora **US$ 97.412,35** (Chainlink,";
    asked.assert_says(&[price]);
    asked.assert_portuguese();
    let confirmed = dm.press(asked.with_buttons(), "Confirmar").await;
    assert!(confirmed.text().starts_with("Pronto. Estou acompanhando:"));
    let stored = row(&bot).await;

    let reads = bot.web.sent_to(MAINNET).len();
    {
        let mut feeds = lock(&feeds);
        feeds.prices.insert("BTC", dec("100412.35"));
        // 12:04, a minute before the sweep.
        feeds.updated_at = [("BTC", QUOTED_AT + 240), ("ETH", QUOTED_AT + 240)].into();
    }
    let crossed = bot.sweep_alerts().await;

    let told = crossed.only();
    assert_eq!(told.via, Via::Dm);
    let news = "🔔 **Alerta** — o BTC **passou de US$ 100.000**: agora US$ 100.412,35 \
                (Chainlink, 2026-09-01 12:04 UTC).";
    assert!(told.content.starts_with(news), "{}", told.content);
    crossed.assert_says(&[&format!("`/alert delete {}`", stored.id)]);
    crossed.assert_portuguese();
    assert_eq!(crossed.hosts, hosts(&[PRICE_HOST, MAINNET]));
    assert_eq!(bot.web.sent_to(MAINNET).len(), reads + 1);
}

#[tokio::test]
async fn a_near_edge_warning_is_confirmed_and_fires_once() {
    let bot = alerts_bot().await;
    let chain = bot.serve_base(position_chain());
    let leo = bot.person("Leo").await;
    bot.save_wallet(&leo, WATCHED).await;
    let dm = bot.dm(&leo);

    let asked = dm
        .say("warn me when my LP on base is within 10% of the range edge")
        .await;

    // Tick -197404 in [-199560, -195770): 1634 ticks under the top.
    asked.assert_says(&[
        "Uniswap v3 WETH/USDC 0.05% #4558452",
        "**17.7% from the upper edge**; I'll warn you within 10%",
    ]);
    dm.press(asked.with_buttons(), "Confirm").await;
    let stored = row(&bot).await;
    assert_eq!((&*stored.kind, &*stored.state), ("lp_range", "in_range"));
    assert_eq!(stored.token_id, Some(Decimal::from(TOKEN_ID)));
    assert_eq!(stored.edge_percent, Some(Decimal::from(10)));

    assert!(bot.sweep_alerts().await.sent.is_empty());
    lock(&chain).ticks.insert(POOL.to_owned(), -196_270); // 500 ticks under the top, about 5.1%.
    let once = bot.sweep_alerts().await;
    assert!(
        once.sent.is_empty(),
        "one read near the edge is not yet a change"
    );
    let warned = bot.sweep_alerts().await;
    let warning = "🔔 **Alert** — your Uniswap v3 WETH/USDC 0.05% position #4558452 on Base is \
                   **5.1% from the upper edge** of its range";
    assert!(
        warned.only().content.starts_with(warning),
        "{}",
        warned.text()
    );
    assert!(
        bot.sweep_alerts().await.sent.is_empty(),
        "still near the edge is not news"
    );
    assert_eq!(row(&bot).await.state, "near_edge");
}
