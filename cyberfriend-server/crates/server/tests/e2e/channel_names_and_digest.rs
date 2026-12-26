//! A channel typed by name works like one picked from Discord's list.
//!
//! From production: "resuma o que aconteceu no #general" scheduled with `/schedule create`, and "Oque
//! eu perdi no #general ?" in a DM, both arrived as text, because Discord makes a link only of a channel
//! that is picked, and cannot make one in a DM at all. Catch-up refused, every day, as a scheduled DM.
//! The confirmation was English for a Portuguese question, too.
use serde_json::json;

use crate::harness::{Deployment, E2EBot, GENERAL};

const NAME_THE_CHANNEL: &str = "Tell me which channel to catch up on";
const NAME_THE_CHANNEL_PT: &str = "Me diga qual canal resumir, e escolha-o na lista de canais do \
                                   Discord para ele chegar como link — como `o que perdi no #general`.";
const DIGEST: &str = "resuma o que aconteceu no #general";

async fn schedule_bot() -> E2EBot {
    Deployment::with(&[("SCHEDULED_TASKS_ENABLED", "true")])
        .start()
        .await
}

#[tokio::test]
async fn a_typed_channel_name_in_a_dm_is_caught_up_on() {
    let bot = E2EBot::start().await;
    let ana = bot.person("Ana").await;

    let turn = bot
        .dm(&ana)
        .say("Oque eu perdi no #general nos últimos 3 dias?")
        .await;

    turn.assert_hides(&[NAME_THE_CHANNEL, NAME_THE_CHANNEL_PT]);
    assert!(turn.searched, "catch-up did not search the channel");
}

#[tokio::test]
async fn an_unknown_channel_name_is_still_refused() {
    let bot = E2EBot::start().await;
    let ana = bot.person("Ana").await;

    let turn = bot.dm(&ana).say("o que eu perdi no #inexistente?").await;

    assert_eq!(turn.text().trim(), NAME_THE_CHANNEL_PT);
}

#[tokio::test]
async fn a_scheduled_question_is_stored_with_the_channel_linked() {
    let bot = schedule_bot().await;
    let ana = bot.person("Ana").await;
    let dm = bot.dm(&ana);
    dm.say("oi").await; // The bot keeps nothing for somebody it never talked to.

    let options = json!({"question": DIGEST, "every_hours": 24});
    let turn = dm.slash("schedule create", options).await;

    assert!(turn.text().starts_with("Pronto."), "{}", turn.text());
    let stored: String = bot
        .database()
        .value("SELECT question FROM scheduled_task")
        .await;
    assert_eq!(stored, format!("resuma o que aconteceu no <#{GENERAL}>"));
}

#[tokio::test]
async fn schedule_replies_follow_the_client_language() {
    let bot = schedule_bot().await;
    let ana = bot.person("Ana").await;
    bot.discord.speaks(ana.id, "pt-BR");

    let turn = bot.dm(&ana).slash("schedule list", json!({})).await;

    assert!(
        turn.text().starts_with("Você não tem perguntas agendadas."),
        "{}",
        turn.text()
    );
}

/// Regression: somebody with none was told that they had reached the number of scheduled questions the
/// bot can keep.
#[tokio::test]
async fn a_stranger_is_told_to_talk_first_not_that_they_hit_the_cap() {
    let bot = schedule_bot().await;
    let ana = bot.person("Ana").await;

    let options = json!({"question": DIGEST, "every_hours": 24});
    let turn = bot.dm(&ana).slash("schedule create", options).await;

    assert!(
        turn.text().starts_with("Preciso ter conversado com você"),
        "{}",
        turn.text()
    );
}
