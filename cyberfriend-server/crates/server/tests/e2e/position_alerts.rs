//! Alerts about positions: a stored alert, a moving chain, and the messages.
//!
//! The alert is written through the service that creation uses, over a saved wallet, so that each
//! scenario starts from a known state. Everything after that is the assembled process: the sweep that
//! `main` would start, the node, and the direct message. The clock moves one sweep at a time.
//!
//! What each scenario shows is the edge as a person meets it: one message when a position leaves its
//! range, silence while it stays out, one when it comes back, in the language the alert was made in.
use std::sync::Arc;

use cyberfriend_core::{
    app::alerts::AlertService,
    ports::alerts::{
        AddressSource, AlertKind, AlertLanguage, AlertState, LpProtocol, LpTarget, NewAlert,
    },
    pydecimal::dec,
};
use cyberfriend_postgres::alerts_postgres::PostgresAlertStore;
use sqlx::types::Decimal;

use crate::{
    chain::lock,
    discord_wire::Via,
    harness::{
        Deployment, E2EBot, Person,
        bot::person_ref,
        holdings::{BASE_HOST, POOL, TOKEN_ID, WATCHED, indebted_chain, position_chain},
    },
};

/// Of the settings, which these scenarios leave alone.
const SWEEP_SECONDS: f64 = 300.0;

async fn alerts_bot() -> E2EBot {
    Deployment::with(&[("ALERTS_ENABLED", "true")])
        .start()
        .await
}

/// An alert on Base over the saved wallet, still without what it watches.
fn alert(who: &Person, kind: AlertKind, language: AlertLanguage) -> NewAlert {
    NewAlert {
        chain: Some("base".to_owned()),
        address: Some(WATCHED.to_owned()),
        address_source: Some(AddressSource::Saved),
        ..NewAlert::new(person_ref(who.id), kind, language)
    }
}

async fn create(bot: &E2EBot, alert: NewAlert) {
    let store = Arc::new(PostgresAlertStore::new(bot.pool().clone()));
    let service = AlertService::new(store, SWEEP_SECONDS);
    service
        .create(alert, bot.clock.now())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_range_alert_messages_once_out_and_once_back_in_its_language() {
    let bot = alerts_bot().await;
    let leo = bot.person("Leo").await;
    let chain = bot.serve_base(position_chain());
    let in_range = lock(&chain).ticks[POOL];
    let moves_to = |tick| lock(&chain).ticks.insert(POOL.to_owned(), tick);
    bot.save_wallet(&leo, WATCHED).await;
    let position = LpTarget {
        protocol: LpProtocol::UniswapV3,
        token_id: TOKEN_ID.to_string(),
        pool_ref: POOL.to_owned(),
        token0_symbol: "WETH".to_owned(),
        token1_symbol: "USDC".to_owned(),
        token0_decimals: 18,
        token1_decimals: 6,
        fee: 500,
    };
    let range = NewAlert {
        lp: Some(position),
        state: AlertState::InRange,
        last_value: Some(Decimal::from(in_range)),
        ..alert(&leo, AlertKind::LpRange, AlertLanguage::Portuguese)
    };
    create(&bot, range).await;

    let steady = bot.sweep_alerts().await;
    assert!(steady.sent.is_empty());
    assert_eq!(steady.hosts, [BASE_HOST.to_owned()].into());
    assert_eq!(
        bot.web.sent_to(BASE_HOST).len(),
        1,
        "all alerts of a chain are one request"
    );

    moves_to(-195_000);
    let wick = bot.sweep_alerts().await;
    assert!(
        wick.sent.is_empty(),
        "one read out of range is not yet a change"
    );

    let out = bot.sweep_alerts().await;
    let told = out.only();
    assert_eq!(
        (told.via, told.channel_id),
        (Via::Dm, bot.discord.direct_channel(leo.id))
    );
    let left = "🔔 **Alerta** — sua posição Uniswap v3 WETH/USDC 0,05% #4558452";
    assert!(told.content.starts_with(left), "{}", told.content);
    out.assert_says(&["**saiu da faixa**"]);
    out.assert_portuguese();

    assert!(
        bot.sweep_alerts().await.sent.is_empty(),
        "still out of range is not news"
    );

    moves_to(in_range);
    assert!(bot.sweep_alerts().await.sent.is_empty());
    let back = bot.sweep_alerts().await;
    assert_eq!(back.sent.len(), 1);
    back.assert_says(&["**voltou para a faixa**"]);
    back.assert_portuguese();
}

#[tokio::test]
async fn a_health_alert_fires_on_the_first_read_below_and_rearms_past_the_band() {
    let bot = alerts_bot().await;
    let leo = bot.person("Leo").await;
    let chain = bot.serve_base(indebted_chain());
    bot.save_wallet(&leo, WATCHED).await;
    let health = NewAlert {
        threshold: Some(Decimal::new(130, 2)),
        state: AlertState::Ok,
        last_value: Some(Decimal::new(143, 2)),
        ..alert(&leo, AlertKind::AaveHealth, AlertLanguage::English)
    };
    create(&bot, health).await;
    let health = |value: &str| {
        lock(&chain).aave.get_mut(WATCHED).unwrap().health_factor = Some(dec(value));
    };

    health("1.28");
    let below = bot.sweep_alerts().await;
    assert_eq!(below.sent.len(), 1);
    below.assert_says(&["dropped to **1.28** (your limit 1.30)"]);

    assert!(bot.sweep_alerts().await.sent.is_empty());
    health("1.32");
    assert!(
        bot.sweep_alerts().await.sent.is_empty(),
        "too close to the limit to start over"
    );

    lock(&chain).failing = true;
    health("1.50");
    assert!(
        bot.sweep_alerts().await.sent.is_empty(),
        "a failed read never messages"
    );

    lock(&chain).failing = false;
    health("1.36");
    let recovered = bot.sweep_alerts().await;
    assert_eq!(recovered.sent.len(), 1);
    recovered.assert_says(&["is back to **1.36** (limit 1.30)"]);
}
