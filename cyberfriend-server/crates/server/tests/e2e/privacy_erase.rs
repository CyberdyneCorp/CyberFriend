//! `/privacy`, then [Delete everything…], through the assembled process and a real database.
//!
//! The person presses the button, reads what goes and what is kept, picks one of the two buttons and
//! types the word. Nobody else can press any of it, and a wrong word deletes nothing. After the word,
//! no row of theirs is left in any personal table, the trace of their question is deleted from Langfuse
//! by ingest, and the reply gives counts. Capturing their old messages again brings nothing back. With
//! the first button a message they send afterwards is archived; with the second it is not.
use std::time::Duration;

use chrono::{TimeDelta, Utc};
use serde_json::json;

use crate::{
    discord_wire::Sent,
    harness::{Conversation, E2EBot, GENERAL, NOW, Person, Turn, langfuse::traced},
};

const EMAIL: &str = "leo.erase@example.com";
const QUESTION: &str = "when will the coffee maker be fixed?";
const OLD_CHATTER: &str = "shipping the release tonight";

/// Every table that must hold no row of an erased person, over their person id ($1) or their id at
/// Discord ($2).
const PERSONAL: [(&str, &str); 8] = [
    (
        "message",
        "SELECT count(*) FROM message WHERE author_person_id = $1 AND $2 = $2",
    ),
    (
        "message_media",
        "SELECT count(*) FROM message_media mm JOIN message m ON m.id = mm.message_id \
         WHERE m.author_person_id = $1 AND $2 = $2",
    ),
    (
        "media_usage",
        "SELECT count(*) FROM media_usage WHERE person_id = $1 AND $2 = $2",
    ),
    (
        "scheduled_task",
        "SELECT count(*) FROM scheduled_task WHERE person_id = $1 AND $2 = $2",
    ),
    (
        "person_fact",
        "SELECT count(*) FROM person_fact WHERE person_id = $1 AND $2 = $2",
    ),
    (
        "conversation_turn",
        "SELECT count(*) FROM conversation_turn WHERE person_id = $1 AND $2 = $2",
    ),
    (
        "mcp_token",
        "SELECT count(*) FROM mcp_token WHERE $1 = $1 AND platform_user_id = $2",
    ),
    (
        "document_fetch",
        "SELECT count(*) FROM document_fetch f JOIN message m ON m.id = f.message_id \
         WHERE m.author_person_id = $1 AND $2 = $2",
    ),
];

async fn person_id(bot: &E2EBot, who: &Person) -> i64 {
    let found =
        sqlx::query_scalar("SELECT person_id FROM person_platform_id WHERE platform_user_id = $1");
    found.bind(who.id).fetch_one(bot.pool()).await.unwrap()
}

/// How many rows are left in each personal table that has any.
async fn left(bot: &E2EBot, who: &Person) -> Vec<(&'static str, i64)> {
    let person = person_id(bot, who).await;
    let mut left = Vec::new();
    for (table, count) in PERSONAL {
        let count = sqlx::query_scalar(count).bind(person).bind(who.id);
        let count: i64 = count.fetch_one(bot.pool()).await.unwrap();
        if count > 0 {
            left.push((table, count));
        }
    }
    left
}

async fn opted_out(bot: &E2EBot, who: &Person) -> bool {
    let person = person_id(bot, who).await;
    let found = sqlx::query_scalar("SELECT count(*) > 0 FROM person_opt_out WHERE person_id = $1");
    found.bind(person).fetch_one(bot.pool()).await.unwrap()
}

/// Somebody says something a minute from now, after every erasure of the test.
async fn says_later(bot: &E2EBot, who: &Person, text: &str) -> i64 {
    let at = Utc::now() + TimeDelta::minutes(1);
    bot.chatter(GENERAL, who, text, &[], at).await
}

/// Leo has a fact, a traced question and an archived message.
async fn leo_with_history(bot: &E2EBot) -> Person {
    let leo = bot.person("Leo").await;
    bot.dm(&leo).say(&format!("my email is {EMAIL}")).await;
    bot.channel(GENERAL, &leo).say(QUESTION).await;
    bot.chatter(GENERAL, &leo, OLD_CHATTER, &[], NOW - TimeDelta::hours(1))
        .await;
    assert!(!bot.traces().is_empty(), "the question was not traced");
    // Each table that this gives a row is one the erasure has to empty.
    let left: Vec<&str> = left(bot, &leo)
        .await
        .into_iter()
        .map(|(table, _)| table)
        .collect();
    assert_eq!(left, ["message", "person_fact", "conversation_turn"]);
    leo
}

fn deleted(bot: &E2EBot, trace: &str) -> bool {
    bot.deleted_traces().concat().iter().any(|id| id == trace)
}

/// `/privacy`, then [Delete everything…]: the message with the two buttons.
async fn choice(here: &Conversation<'_>) -> Sent {
    let shown = here.slash("privacy", json!({})).await;
    let first = &shown.sent[0];
    assert_eq!(
        first.labels(),
        ["Send me the details", "Delete everything…"]
    );
    here.press(first, "Delete everything…").await.only().clone()
}

async fn confirm(here: &Conversation<'_>, choice: &Sent, button: &str, word: &str) -> Turn {
    let opened = here.press(choice, button).await;
    here.submit(opened.form(), word).await
}

fn only_trace(bot: &E2EBot) -> String {
    bot.trace()["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn delete_everything_and_keep_using_the_bot() {
    let (bot, _langfuse) = traced().await;
    let leo = leo_with_history(&bot).await;
    let here = bot.channel(GENERAL, &leo);
    let asked = only_trace(&bot);

    let choice = choice(&here).await;

    assert!(choice.ephemeral);
    for said in [
        "It can't be undone.",
        "New messages are archived as usual",
        "Your name and preferences are cleared",
    ] {
        assert!(choice.text().contains(said), "{said}: {}", choice.text());
    }
    let buttons = [
        "Delete everything",
        "Delete everything and stop archiving me",
    ];
    assert_eq!(choice.labels(), buttons);
    assert_eq!(bot.view_timeout(&choice), Duration::from_secs(120));

    let opened = here.press(&choice, "Delete everything").await;
    assert_eq!(opened.form().label, "Type DELETE to confirm");
    let wrong = here.submit(opened.form(), "delete").await;
    wrong.assert_says(&["That wasn't DELETE, so nothing was deleted."]);
    assert_eq!(bot.facts_of(&leo).await["email"], EMAIL);

    let done = confirm(&here, &choice, "Delete everything", "DELETE").await;

    assert!(done.sent.iter().all(|sent| sent.ephemeral));
    done.assert_says(&[
        "Done. I deleted:",
        "Messages in channels you can read: 1,",
        "Personal details: 1",
        "scheduled for deletion from the trace store: at least 1.",
        "New messages are archived as usual",
    ]);
    assert_eq!(left(&bot, &leo).await, []);
    assert!(!opted_out(&bot, &leo).await);

    bot.ingest.sweep_traces().await;
    assert!(deleted(&bot, &asked));
    assert_eq!(bot.web.refused.get(), [""; 0]);

    // A backfill that reads the old message again brings nothing back, and a message sent now is
    // archived as usual.
    let old = bot
        .discord
        .chatter(&leo, GENERAL, OLD_CHATTER, &[], NOW - TimeDelta::hours(1));
    bot.ingest.deliver(old).await;
    assert_eq!(left(&bot, &leo).await, []);
    says_later(&bot, &leo, "back again").await;
    assert_eq!(left(&bot, &leo).await, [("message", 1)]);
}

#[tokio::test]
async fn delete_everything_and_stop_archiving() {
    let (bot, _langfuse) = traced().await;
    let leo = leo_with_history(&bot).await;
    let asked = only_trace(&bot);
    let dm = bot.dm(&leo);

    let shown = dm.slash("privacy", json!({})).await;
    let entry = shown.with_buttons();
    assert_eq!(entry.labels(), ["Delete everything…"]);
    let choice = dm.press(entry, "Delete everything…").await.only().clone();

    let done = confirm(
        &dm,
        &choice,
        "Delete everything and stop archiving me",
        "DELETE",
    )
    .await;

    done.assert_says(&["I've also stopped archiving your messages"]);
    assert_eq!(left(&bot, &leo).await, []);
    assert!(opted_out(&bot, &leo).await);
    bot.ingest.sweep_traces().await;
    assert!(deleted(&bot, &asked));

    says_later(&bot, &leo, "not archived").await;
    assert_eq!(left(&bot, &leo).await, []);
}

/// Erasing never lifts an opt-out, so there is one button, and the reply says that they stay out, not
/// that new messages are archived.
#[tokio::test]
async fn a_person_an_admin_opted_out_is_not_promised_archiving() {
    let (bot, _langfuse) = traced().await;
    let leo = leo_with_history(&bot).await;
    let here = bot.channel(GENERAL, &leo);
    bot.admin_opt_out(leo.id).await;

    let choice = choice(&here).await;

    assert_eq!(choice.labels(), ["Delete everything"]);
    assert!(choice.text().contains("You're already opted out"));
    assert!(!choice.text().contains("archived as usual"));

    let done = confirm(&here, &choice, "Delete everything", "DELETE").await;

    done.assert_says(&["You stay opted out"]);
    done.assert_hides(&["archived as usual"]);
    assert!(opted_out(&bot, &leo).await);
    says_later(&bot, &leo, "not archived").await;
    assert_eq!(left(&bot, &leo).await, []);
}

#[tokio::test]
async fn nobody_else_can_press_and_the_buttons_stop_after_one_erasure() {
    let (bot, _langfuse) = traced().await;
    let leo = leo_with_history(&bot).await;
    let here = bot.channel(GENERAL, &leo);
    let choice = choice(&here).await;
    let ana = bot.person("Ana").await;

    let refused = bot
        .channel(GENERAL, &ana)
        .press(&choice, "Delete everything")
        .await;

    let note = refused.only();
    assert!(note.ephemeral && note.content.contains("Only the person who asked"));
    assert!(refused.forms.is_empty());
    assert_eq!(bot.facts_of(&leo).await["email"], EMAIL);

    confirm(&here, &choice, "Delete everything", "DELETE").await;
    let again = here.press(&choice, "Delete everything").await;
    assert!(
        again.forms.is_empty() && again.sent.is_empty(),
        "{again:#?}"
    );
}

#[tokio::test]
async fn a_portuguese_caller_types_apagar() {
    let (bot, _langfuse) = traced().await;
    let bia = bot.person("Bia").await;
    bot.discord.speaks(bia.id, "pt-BR");
    let dm = bot.dm(&bia);
    dm.say("meu email é bia@example.com").await;

    let shown = dm.slash("privacy", json!({})).await;
    let entry = shown.with_buttons();
    assert_eq!(entry.labels(), ["Apagar tudo…"]);
    let choice = dm.press(entry, "Apagar tudo…").await.only().clone();
    assert!(choice.text().contains("Não dá para desfazer."));
    let opened = dm.press(&choice, "Apagar tudo").await;
    assert_eq!(opened.form().label, "Digite APAGAR para confirmar");

    let done = dm.submit(opened.form(), "APAGAR").await;

    assert!(
        done.text().starts_with("Pronto. Eu apaguei:"),
        "{}",
        done.text()
    );
    assert!(bot.fact_rows(&bia).await.is_empty());
}
