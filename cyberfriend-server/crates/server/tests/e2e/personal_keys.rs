//! A CyberWealth key through the assembled process and a real database.
//!
//! Sent in a DM it is stored sealed, answered by its last four characters and nothing else, never
//! reaches a model, and is listed by `/privacy` and removed by `/forget`. Pasted into a channel it is
//! neither archived nor answered, and its author is warned by DM, as is the author of a message edited
//! into carrying one. Typed into `/suggest` or `/schedule create` it is never stored. It is in no log.
use chrono::TimeDelta;
use cyberfriend_core::app::personal_keys::CYBERWEALTH;
use serde_json::{Value, json};

use crate::{
    discord_wire::{Via, message, user},
    harness::{Deployment, E2EBot, GENERAL, NOW, Person, Turn, bot::person_ref},
};

const SECRET: &str = "a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_Zq9";
const KEY: &str = "cwk_live_ABCDEFGHJK_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_Zq9";
const NEW_SECRET: &str = "Zz9-Yy8_XxZz9-Yy8_XxZz9-Yy8_XxZz9-Yy8_XxW7v";
const NEW_KEY: &str = "cwk_live_MNPQRSTVWX_Zz9-Yy8_XxZz9-Yy8_XxZz9-Yy8_XxZz9-Yy8_XxW7v";

fn last_four(key: &str) -> &str {
    &key[key.len() - 4..]
}

/// All of the secret but what may be shown.
fn hidden(secret: &str) -> &str {
    &secret[..secret.len() - 4]
}

async fn keyed() -> E2EBot {
    let sealing = format!("{}=", "A".repeat(43));
    let changes = [
        ("PERSONAL_SECRETS_KEY", sealing.as_str()),
        ("SCHEDULED_TASKS_ENABLED", "true"),
    ];
    Deployment::with(&changes).start().await
}

async fn ciphertexts(bot: &E2EBot) -> Vec<Vec<u8>> {
    let rows = sqlx::query_scalar("SELECT ciphertext FROM person_secret");
    rows.fetch_all(bot.pool()).await.unwrap()
}

/// At the end of a scenario: neither the log nor a model held a key.
fn assert_never_told(bot: &E2EBot) {
    for secret in [SECRET, NEW_SECRET] {
        assert!(!bot.log().contains(hidden(secret)), "the key is in the log");
        assert!(!bot.chat.saw(hidden(secret)), "the key reached a model");
    }
}

/// The author is told by direct message that their key is in #general, and to revoke it.
fn assert_warned(turn: &Turn) {
    turn.assert_no_reasoning();
    assert_eq!(turn.via(), [Via::Dm]);
    turn.assert_says(&["#general", "revoke"]);
    turn.assert_hides(&[KEY]);
}

#[tokio::test]
async fn a_key_sent_in_a_dm_is_sealed_listed_and_forgotten() {
    let bot = keyed().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);

    let sent = dm.say(&format!("minha chave do cyberwealth é {KEY}")).await;

    sent.assert_no_reasoning();
    sent.assert_says(&[last_four(KEY), "chave do CyberWealth"]);
    sent.assert_hides(&[hidden(SECRET)]);
    let sealed = ciphertexts(&bot).await;
    assert_eq!(sealed.len(), 1);
    assert!(
        !sealed[0]
            .windows(KEY.len())
            .any(|bytes| bytes == KEY.as_bytes())
    );
    assert!(dm.memory_turns().await.is_empty());

    let shown = dm.slash("privacy", json!({})).await;
    shown.assert_says(&[&format!("key ending `{}`", last_four(KEY))]);
    shown.assert_hides(&[hidden(SECRET)]);

    let forgot = dm.slash("forget", json!({"scope": "everywhere"})).await;
    forgot.assert_says(&["CyberWealth key was deleted"]);
    assert!(ciphertexts(&bot).await.is_empty());
    assert_never_told(&bot);
}

#[tokio::test]
async fn a_key_in_a_channel_is_not_archived_or_answered_and_its_author_is_warned() {
    let bot = keyed().await;
    let ana = bot.person("Ana").await;
    let at = NOW - TimeDelta::minutes(1);

    let said = bot
        .discord
        .chatter(&ana, GENERAL, &format!("my key {KEY}"), &[], at);
    assert!(!bot.ingest.deliver(said).await, "the key was archived");

    let warned = bot
        .channel(GENERAL, &ana)
        .say(&format!("is this right? {KEY}"))
        .await;

    assert_warned(&warned);
    assert!(ciphertexts(&bot).await.is_empty());
    assert_never_told(&bot);
}

/// The answer is private and does not repeat the key.
fn assert_refused_in_private(turn: &Turn) {
    turn.assert_no_reasoning();
    assert!(!turn.sent.is_empty() && turn.sent.iter().all(|sent| sent.ephemeral));
    turn.assert_hides(&[KEY, hidden(SECRET)]);
}

#[tokio::test]
async fn a_key_in_a_suggestion_is_not_stored_or_shown_to_admins() {
    let bot = keyed().await;
    let ana = bot.person("Ana").await;

    let options = json!({"text": format!("use my key {KEY}")});
    let turn = bot.channel(GENERAL, &ana).slash("suggest", options).await;

    assert_refused_in_private(&turn);
    let stored: i64 = bot
        .database()
        .value("SELECT count(*) FROM feature_request")
        .await;
    assert_eq!(stored, 0);
    assert!(ciphertexts(&bot).await.is_empty());
    assert_never_told(&bot);
}

#[tokio::test]
async fn a_key_in_a_scheduled_question_is_not_scheduled() {
    let bot = keyed().await;
    let ana = bot.person("Ana").await;
    let dm = bot.dm(&ana);
    dm.say("oi").await; // Somebody the bot has talked to, so that a schedule could be kept.

    let options = json!({"question": format!("check {KEY} daily"), "every_hours": 24});
    let turn = dm.slash("schedule create", options).await;

    assert_refused_in_private(&turn);
    let stored: i64 = bot
        .database()
        .value("SELECT count(*) FROM scheduled_task")
        .await;
    assert_eq!(stored, 0);
    assert_never_told(&bot);
}

async fn edited(bot: &E2EBot, after: &Value) -> Turn {
    bot.turn(async { bot.discord.dispatch("MESSAGE_UPDATE", after.clone()) })
        .await
}

fn in_general(bot: &E2EBot, who: &Person, text: &str) -> Value {
    bot.discord
        .chatter(who, GENERAL, text, &[], NOW - TimeDelta::minutes(1))
}

#[tokio::test]
async fn a_channel_message_edited_into_a_key_warns_its_author() {
    let bot = keyed().await;
    let ana = bot.person("Ana").await;
    let with_key = format!("my key is {KEY}");

    // One from before the bot connected, and one it has seen without the key.
    let uncached = edited(&bot, &in_general(&bot, &ana, &with_key)).await;
    let mut said = in_general(&bot, &ana, "my key is below");
    bot.turn(async { bot.discord.dispatch("MESSAGE_CREATE", said.clone()) })
        .await;
    said["content"] = json!(with_key);
    let newly = edited(&bot, &said).await;
    let again = edited(&bot, &said).await;

    assert_warned(&uncached);
    assert_warned(&newly);
    assert!(
        again.sent.is_empty(),
        "already warned when it was sent with the key"
    );
    assert!(ciphertexts(&bot).await.is_empty());
    assert_never_told(&bot);
}

#[tokio::test]
async fn an_edit_in_a_dm_or_without_a_key_is_left_alone() {
    let bot = keyed().await;
    let ana = bot.person("Ana").await;
    let direct = bot.discord.direct_channel(ana.id);
    let author = user(ana.id, &ana.name);
    let in_dm = message(
        bot.discord.new_id(),
        direct,
        &author,
        &format!("my key {KEY}"),
    );

    for after in [in_general(&bot, &ana, "no key here"), in_dm] {
        let turn = edited(&bot, &after).await;
        assert!(turn.sent.is_empty(), "{:#?}", turn.sent);
    }
    assert!(ciphertexts(&bot).await.is_empty());
    assert_never_told(&bot);
}

// --- the key as a personal fact --------------------------------------------------------------

#[tokio::test]
async fn a_key_is_listed_masked_in_a_dm_and_never_in_a_channel() {
    let bot = keyed().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.say(&format!("minha chave do cyberwealth é {KEY}")).await;
    dm.say("meu email é leo@example.com").await;

    let listed = dm.say("o que você sabe sobre mim?").await;

    let masked = format!("Chave do CyberWealth: `…{}`", last_four(KEY));
    listed.assert_no_reasoning();
    listed.assert_says(&[&masked, "leo@example.com"]);
    listed.assert_hides(&[hidden(SECRET)]);

    let one = dm.say("qual é a minha chave do cyberwealth?").await;
    assert_eq!(one.text(), format!("• {masked}"));

    let general = bot.channel(GENERAL, &leo);
    let here = general.say("what do you know about me?").await;
    here.assert_no_reasoning();
    here.assert_hides(&[last_four(KEY)]);
    assert!(!here.text().to_lowercase().contains("cyberwealth"));
    let asked = general.say("what's my cyberwealth key?").await;
    let elsewhere = "I only show your CyberWealth key in a direct message. Ask me there.";
    assert_eq!(asked.text(), elsewhere);
    assert!(dm.memory_turns().await.is_empty());
    assert_never_told(&bot);
}

#[tokio::test]
async fn forgetting_the_key_in_words_keeps_the_other_facts() {
    let bot = keyed().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.say(&format!("my cyberwealth key is {KEY}")).await;
    dm.say("my email is leo@example.com").await;

    let forgot = dm.say("esqueça minha chave do cyberwealth").await;

    assert_eq!(
        forgot.text(),
        "Pronto. Não tenho mais sua chave do CyberWealth."
    );
    forgot.assert_no_reasoning();
    assert!(ciphertexts(&bot).await.is_empty());
    let listed = dm.say("what do you know about me?").await;
    listed.assert_says(&["leo@example.com"]);
    listed.assert_hides(&["CyberWealth"]);
    let missing = dm.say("what's my cyberwealth key?").await;
    let none = "I don't have a CyberWealth key saved for you.";
    assert!(missing.text().starts_with(none), "{}", missing.text());
    assert_never_told(&bot);
}

#[tokio::test]
async fn a_new_key_replaces_the_old_one() {
    let bot = keyed().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.say(&format!("minha chave do cyberwealth é {KEY}")).await;

    let replaced = dm
        .say(&format!("minha chave do cyberwealth é {NEW_KEY}"))
        .await;

    replaced.assert_says(&[last_four(NEW_KEY)]);
    assert_eq!(ciphertexts(&bot).await.len(), 1);
    let shown = dm.say("what's my cyberwealth key?").await;
    assert_eq!(
        shown.text(),
        format!("• CyberWealth key: `…{}`", last_four(NEW_KEY))
    );
    let keys = bot.process.stack.personal_keys.as_ref().unwrap();
    let bearer = keys.bearer(&person_ref(leo.id), CYBERWEALTH).await.unwrap();
    assert_eq!(bearer.as_deref(), Some(NEW_KEY));
    assert_never_told(&bot);
}
