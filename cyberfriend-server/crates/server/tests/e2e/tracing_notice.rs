//! The one notice that questions are recorded, through the process `main` assembles.
//!
//! With tracing on, somebody's first reply ends with the notice in their language and later ones do
//! not. That it was shown is recorded, somebody who opted out never gets it, the description of the
//! bot states the same, and with tracing off nothing mentions recording at all.
use cyberfriend_core::app::tracing_notice::NOTICE_VERSION;

use crate::harness::{COFFEE, E2EBot, GENERAL, Person, langfuse::traced};

const NOTICE: &str = "**Note:** Your questions and my answers are recorded for up to 90 days, and \
                      CyberFriend admins can read them. Use `/privacy` to see how many are kept or to \
                      delete them.";
const AVISO: &str = "**Aviso:** Suas perguntas e minhas respostas ficam registradas por até 90 dias, e \
                     os administradores do CyberFriend podem lê-las. Use `/privacy` para ver quantas \
                     estão guardadas ou apagá-las.";

async fn notice_version(bot: &E2EBot, who: &Person) -> Option<i32> {
    let version = sqlx::query_scalar(
        "SELECT p.tracing_notice_version FROM person p \
         JOIN person_platform_id i ON i.person_id = p.id WHERE i.platform_user_id = $1",
    );
    let found: Option<Option<i32>> = version
        .bind(who.id)
        .fetch_optional(bot.pool())
        .await
        .unwrap();
    found.flatten()
}

#[tokio::test]
async fn the_first_channel_reply_carries_it_once() {
    let (bot, _langfuse) = traced().await;
    let bea = bot.person("Bea").await;
    let general = bot.channel(GENERAL, &bea);

    let first = general.say("when will the coffee maker be fixed?").await;
    let second = general.say("when will the coffee maker be fixed?").await;

    first.assert_says(&[COFFEE]);
    assert!(first.text().ends_with(NOTICE), "{}", first.text());
    second.assert_hides(&[NOTICE]);
    assert_eq!(notice_version(&bot, &bea).await, Some(NOTICE_VERSION));
}

#[tokio::test]
async fn a_portuguese_dm_gets_it_in_portuguese() {
    let (bot, _langfuse) = traced().await;
    let bea = bot.person("Bea").await;

    let turn = bot
        .dm(&bea)
        .say("quando a cafeteira vai ser consertada?")
        .await;

    assert!(turn.text().ends_with(AVISO), "{}", turn.text());
}

#[tokio::test]
async fn an_opted_out_person_never_gets_it() {
    let (bot, _langfuse) = traced().await;
    let bea = bot.person("Bea").await;
    bot.admin_opt_out(bea.id).await;

    let turn = bot.dm(&bea).say("what can you do?").await;

    turn.assert_hides(&[NOTICE]);
    assert_eq!(notice_version(&bot, &bea).await, None);
}

#[tokio::test]
async fn the_capabilities_reply_states_the_recording() {
    let (bot, _langfuse) = traced().await;
    let bea = bot.person("Bea").await;

    let turn = bot.dm(&bea).say("what can you do?").await;

    turn.assert_says(&["**Privacy**", "recorded for up to 90 days"]);
}

#[tokio::test]
async fn without_tracing_nothing_mentions_recording() {
    let bot = E2EBot::start().await;
    let bea = bot.person("Bea").await;

    let first = bot.dm(&bea).say("what can you do?").await;

    first.assert_hides(&["recorded", "**Note:**"]);
}
