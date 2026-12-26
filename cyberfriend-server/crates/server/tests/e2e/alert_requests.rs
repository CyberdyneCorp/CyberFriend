//! Asking for an alert in words, confirming it with a button, and managing it.
//!
//! A request is recognised before retrieval, the chain is read once for what it would watch, and the
//! reply lists that with Confirm and Cancel. Only the asker's Confirm creates anything, and what it
//! creates is what the sweep then checks and messages about. No step searches the archive or calls a
//! model.
use cyberfriend_adapters::chain::deployments::DEPLOYMENTS;
use cyberfriend_core::pydecimal::dec;
use serde_json::json;
use sqlx::types::Decimal;

use crate::{
    chain::{FakeChain, SharedChain, lock, serve_chain},
    discord_wire::Via,
    harness::{
        Deployment, E2EBot, GENERAL,
        holdings::{POOL, TOKEN_ID, WATCHED, indebted_chain},
        web::INFURA_HOSTS,
    },
};

const OTHER_WALLET: &str = "0xb26b933a075fbb3d4e8b0925cad4f2bc345475e0";

/// The production process with alerts on.
async fn alerts_bot() -> E2EBot {
    Deployment::with(&[("ALERTS_ENABLED", "true")])
        .start()
        .await
}

/// A debt at a health factor of 1.43 and one range on Base, and nothing on the other chains. Returns
/// the node of Base.
fn chains(bot: &E2EBot) -> SharedChain {
    for (host, deployment) in INFURA_HOSTS.into_iter().zip(DEPLOYMENTS) {
        bot.web
            .script(host, serve_chain(&FakeChain::new(deployment).shared()));
    }
    bot.serve_base(indebted_chain())
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    id: i64,
    kind: String,
    chain: Option<String>,
    address: Option<String>,
    address_source: Option<String>,
    threshold: Option<Decimal>,
    language: String,
    state: String,
    token_id: Option<Decimal>,
    pool_ref: Option<String>,
}

async fn rows(bot: &E2EBot) -> Vec<Row> {
    let rows = sqlx::query_as(
        "SELECT id, kind, chain, address, address_source, threshold, language, state, token_id, \
         pool_ref FROM position_alert ORDER BY id",
    );
    rows.fetch_all(bot.pool()).await.unwrap()
}

async fn row(bot: &E2EBot) -> Row {
    let mut rows = rows(bot).await;
    assert_eq!(rows.len(), 1, "{rows:#?}");
    rows.remove(0)
}

#[tokio::test]
async fn a_portuguese_request_is_confirmed_created_and_later_messaged() {
    let bot = alerts_bot().await;
    let base = chains(&bot);
    let leo = bot.person("Leo").await;
    bot.save_wallet(&leo, WATCHED).await;
    let dm = bot.dm(&leo);

    let asked = dm
        .say("me avisa se o health factor cair abaixo de 1.3")
        .await;

    asked.assert_no_reasoning();
    let offer = asked.with_buttons();
    assert_eq!(offer.via, Via::Reply);
    assert_eq!(offer.labels(), ["Confirmar", "Cancelar"]);
    // A direct message may name the saved wallet. A chain with no debt is not offered.
    let watched = "**Base** — health factor no Aave abaixo de **1,30** · agora **1,43**";
    asked.assert_says(&[watched, WATCHED]);
    asked.assert_hides(&["Ethereum"]);
    asked.assert_portuguese();
    assert!(
        rows(&bot).await.is_empty(),
        "nothing is stored before Confirm"
    );

    let confirmed = dm.press(offer, "Confirmar").await;

    confirmed.assert_no_reasoning();
    let done = confirmed.only();
    assert_eq!(done.via, Via::Edit);
    assert!(done.content.starts_with("Pronto. Estou acompanhando:"));
    assert_eq!(
        done.disabled,
        ["Confirmar".to_owned(), "Cancelar".to_owned()].into()
    );
    confirmed.assert_portuguese();
    let stored = row(&bot).await;
    assert_eq!(
        (&*stored.kind, stored.chain.as_deref()),
        ("aave_health", Some("base"))
    );
    assert_eq!(stored.address.as_deref(), Some(WATCHED));
    assert_eq!(stored.address_source.as_deref(), Some("saved"));
    assert_eq!(stored.threshold, Some(Decimal::new(13, 1)));
    assert_eq!((&*stored.language, &*stored.state), ("pt", "ok"));
    let listed = format!(
        "**{}** — health factor no Aave na Base abaixo de 1,30",
        stored.id
    );
    confirmed.assert_says(&[&listed]);

    lock(&base).aave.get_mut(WATCHED).unwrap().health_factor = Some(dec("1.28"));
    let swept = bot.sweep_alerts().await;
    assert_eq!(swept.only().via, Via::Dm);
    swept.assert_says(&["caiu para **1,28** (seu limite 1,30)"]);
    swept.assert_portuguese();
}

#[tokio::test]
async fn cancel_creates_nothing_and_nobody_else_can_press() {
    let bot = alerts_bot().await;
    chains(&bot);
    let (leo, ana) = (bot.person("Leo").await, bot.person("Ana").await);
    bot.save_wallet(&leo, WATCHED).await;
    let here = bot.channel(GENERAL, &leo);

    let asked = here
        .say("alert me if my health factor drops below 1.25 on base")
        .await;

    asked.assert_no_reasoning();
    let offer = asked.with_buttons();
    assert!(offer.via == Via::Reply && !offer.ephemeral);
    assert!(
        !asked.text().to_lowercase().contains(WATCHED),
        "a channel never sees the wallet"
    );
    asked.assert_says(&["Aave health factor below **1.25** · now **1.43**"]);

    let intruder = bot.channel(GENERAL, &ana).press(offer, "Confirm").await;
    let refusal = intruder.only();
    assert!(refusal.ephemeral);
    assert_eq!(
        refusal.content,
        "Only the person who asked can confirm this."
    );
    assert!(rows(&bot).await.is_empty());

    let cancelled = here.press(offer, "Cancel").await;
    let note = cancelled.only();
    assert_eq!(note.content, "Cancelled. Nothing was created.");
    assert_eq!(
        note.disabled,
        ["Confirm".to_owned(), "Cancel".to_owned()].into()
    );
    let late = here.press(offer, "Confirm").await;
    assert!(late.sent.is_empty(), "a settled prompt takes no press");
    assert!(rows(&bot).await.is_empty());
}

#[tokio::test]
async fn list_and_delete_from_a_dm_and_ask_from_a_slash_command() {
    let bot = alerts_bot().await;
    chains(&bot);
    let (leo, ana) = (bot.person("Leo").await, bot.person("Ana").await);
    bot.save_wallet(&leo, WATCHED).await;
    let here = bot.channel(GENERAL, &leo);

    let before = bot.discord.requests().len();
    let question = json!({"question": "tell me when my LP goes out of range"});
    let asked = here.slash("ask", question).await;

    asked.assert_no_reasoning();
    let offer = asked.with_buttons();
    assert!(offer.via == Via::FollowUp && offer.ephemeral);
    let requests = bot.discord.requests().split_off(before);
    let mut answers: Vec<&str> = requests
        .iter()
        .filter(|request| {
            let route = request.path.trim_start_matches('/');
            route.starts_with("interactions") || route.starts_with("webhooks")
        })
        .map(|request| request.method.as_str())
        .collect();
    // The public "thinking…" is removed before the private answer.
    assert_eq!(
        answers.split_off(answers.len() - 3),
        ["POST", "DELETE", "POST"]
    );
    asked.assert_says(&[
        "Uniswap v3 WETH/USDC 0.05% #4558452, range",
        "now in range",
        "Positions you open later aren't covered",
    ]);
    here.press(offer, "Confirm").await;
    let stored = row(&bot).await;
    assert_eq!((&*stored.kind, &*stored.state), ("lp_range", "in_range"));
    assert_eq!(stored.token_id, Some(Decimal::from(TOKEN_ID)));
    assert_eq!(stored.pool_ref.as_deref(), Some(POOL));

    let dm = bot.dm(&leo);
    let listed = dm.slash("alert list", json!({})).await;
    assert!(listed.only().ephemeral);
    let position = "Uniswap v3 WETH/USDC 0.05% #4558452 on Base - in range";
    listed.assert_says(&[&format!("**{}** - {position}", stored.id)]);
    bot.discord.speaks(leo.id, "pt-BR");
    dm.slash("alert list", json!({}))
        .await
        .assert_says(&["**Seus alertas (1):**"]);
    bot.discord.speaks(leo.id, "en-US");

    let hers = bot.dm(&ana);
    let not_hers = hers
        .slash("alert delete", json!({"alert": stored.id}))
        .await;
    let no_such = hers
        .slash("alert delete", json!({"alert": stored.id + 1000}))
        .await;
    assert_eq!(
        not_hers.text(),
        no_such.text(),
        "not yours and no such alert read the same"
    );
    assert_eq!(rows(&bot).await.len(), 1);

    let deleted = dm.slash("alert delete", json!({"alert": stored.id})).await;
    assert_eq!(deleted.text(), "Deleted. I won't watch that any more.");
    assert!(rows(&bot).await.is_empty());
    dm.slash("alert list", json!({}))
        .await
        .assert_says(&["You have no alerts."]);
}

#[tokio::test]
async fn an_out_of_bounds_limit_is_refused_with_the_bounds() {
    let bot = alerts_bot().await;
    let leo = bot.person("Leo").await;
    bot.save_wallet(&leo, WATCHED).await;

    let refused = bot
        .dm(&leo)
        .say("me avisa se o health factor cair abaixo de 0,9")
        .await;

    assert!(!refused.searched && refused.hosts.is_empty());
    assert!(refused.only().buttons.is_empty());
    refused.assert_says(&["entre 1,05 e 5,00"]);
    refused.assert_portuguese();
}

#[tokio::test]
async fn with_alerts_off_a_request_is_told_so_and_never_searched() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);

    for (said, expected) in [
        (
            "tell me when my LP goes out of range",
            "Alerts aren't available",
        ),
        (
            "avise quando minha posição sair da faixa",
            "Alertas não estão disponíveis",
        ),
    ] {
        let turn = dm.say(said).await;
        assert!(!turn.searched && turn.hosts.is_empty(), "{said}");
        assert!(turn.text().starts_with(expected), "{}", turn.text());
    }

    let listed = dm.slash("alert list", json!({})).await;
    listed.assert_says(&["isn't switched on"]);
}

#[tokio::test]
async fn with_two_saved_wallets_the_request_asks_which_then_uses_the_one_named() {
    let bot = alerts_bot().await;
    chains(&bot);
    let leo = bot.person("Leo").await;
    bot.save_wallet(&leo, WATCHED).await;
    bot.save_wallet(&leo, OTHER_WALLET).await;
    let dm = bot.dm(&leo);

    let asked = dm.say("alert me if my health factor drops below 1.3").await;

    asked.assert_no_reasoning();
    let which = asked.only();
    assert!(
        which.buttons.is_empty(),
        "nothing is offered until the wallet is chosen"
    );
    let several = "You have several wallets saved (`…75e0`, `…63d6`)";
    assert!(which.content.starts_with(several), "{}", which.content);
    assert!(rows(&bot).await.is_empty());

    let named = dm
        .say("alert me if my health factor drops below 1.3 on …63d6")
        .await;

    named.assert_no_reasoning();
    let offer = named.with_buttons();
    assert!(offer.content.contains(WATCHED) && !offer.content.contains(OTHER_WALLET));
    dm.press(offer, "Confirm").await;
    let stored = row(&bot).await;
    assert_eq!(
        (&*stored.kind, stored.address.as_deref()),
        ("aave_health", Some(WATCHED))
    );
    assert_eq!(stored.address_source.as_deref(), Some("saved"));
}
