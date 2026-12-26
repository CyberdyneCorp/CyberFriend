//! `/privacy` through the assembled process and a real database.
//!
//! In a channel the reply is private, shows counts and kinds of facts and never a value, and offers
//! [Send me the details], which only the asker can press and which sends the values by direct message.
//! In a direct message the values are shown at once. The coverage of the archive names only channels
//! the person can read now. What is said about retention follows the settings, never fixed text.
use chrono::TimeDelta;
use serde_json::json;

use crate::{
    discord_wire::{Sent, Via},
    harness::{E2EBot, GENERAL, LEAD, LEADERSHIP, NOW, Person, langfuse::traced_with},
};

const EMAIL: &str = "leo.privacy@example.com";
const PHONE: &str = "+5521999990123";

async fn leo_with_facts(bot: &E2EBot) -> Person {
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.say(&format!("my email is {EMAIL}")).await;
    dm.say(&format!("my phone number is {PHONE}")).await;
    let facts = bot.facts_of(&leo).await;
    assert_eq!(
        (facts["email"].as_str(), facts["phone"].as_str()),
        (EMAIL, PHONE)
    );
    leo
}

/// The one message of a kind.
fn only(sent: &[Sent], via: Via) -> &Sent {
    let found: Vec<&Sent> = sent.iter().filter(|sent| sent.via == via).collect();
    assert_eq!(found.len(), 1, "{via:?}: {sent:#?}");
    found[0]
}

#[tokio::test]
async fn in_a_channel_counts_and_kinds_only_then_details_by_dm() {
    let bot = E2EBot::start().await;
    let leo = leo_with_facts(&bot).await;
    let at = NOW - TimeDelta::hours(1);
    bot.chatter(GENERAL, &leo, "shipping the release tonight", &[], at)
        .await;
    let here = bot.channel(GENERAL, &leo);

    let shown = here.slash("privacy", json!({})).await;

    shown.assert_no_reasoning();
    assert!(!shown.sent.is_empty());
    assert!(
        shown
            .sent
            .iter()
            .all(|sent| sent.via == Via::FollowUp && sent.ephemeral)
    );
    let first = &shown.sent[0];
    assert!(first.content.contains("Only you can see this"));
    assert_eq!(
        first.labels(),
        ["Send me the details", "Delete everything…"]
    );
    shown.assert_says(&[
        "Saved: email address, phone number.",
        "No database backups are kept",
        "I don't record your questions and answers",
    ]);
    let count = format!("<#{GENERAL}>: 1 message");
    assert!(
        shown.text().lines().any(|line| line == count),
        "{}",
        shown.text()
    );
    shown.assert_hides(&[EMAIL, PHONE, "999990123"]);

    let ana = bot.person("Ana").await;
    let intruder = bot
        .channel(GENERAL, &ana)
        .press(first, "Send me the details")
        .await;
    let refusal = intruder.only();
    assert!(refusal.ephemeral && refusal.content.contains("Only the person who asked"));
    assert_ne!(refusal.via, Via::Dm);

    let pressed = here.press(first, "Send me the details").await;

    let direct: Vec<&Sent> = pressed
        .sent
        .iter()
        .filter(|sent| sent.via == Via::Dm)
        .collect();
    assert!(!direct.is_empty());
    let to_leo = bot.discord.direct_channel(leo.id);
    assert!(direct.iter().all(|sent| sent.channel_id == to_leo));
    let details: Vec<String> = direct.iter().map(|sent| sent.text()).collect();
    let details = details.join("\n");
    for value in [
        &format!("`{EMAIL}`"),
        PHONE,
        "Kept even when your data is deleted",
    ] {
        assert!(details.contains(value), "{value}: {details}");
    }
    let note = only(&pressed.sent, Via::FollowUp);
    assert!(
        note.ephemeral
            && note
                .content
                .contains("Sent the details to your direct messages")
    );
    // [Delete everything…] stays live.
    let redrawn = only(&pressed.sent, Via::Edit);
    assert_eq!(redrawn.disabled, ["Send me the details".to_owned()].into());
}

#[tokio::test]
async fn in_a_dm_the_values_are_shown() {
    let bot = E2EBot::start().await;
    let leo = leo_with_facts(&bot).await;

    let shown = bot.dm(&leo).slash("privacy", json!({})).await;

    assert!(shown.sent.iter().all(|sent| sent.ephemeral));
    assert_eq!(shown.sent[0].content, "Here's everything I hold about you.");
    shown.assert_says(&[&format!("`{EMAIL}`"), PHONE]);
    // No button for the details, for the values are here.
    let buttons: Vec<Vec<&str>> = shown
        .sent
        .iter()
        .map(Sent::labels)
        .filter(|labels| !labels.is_empty())
        .collect();
    assert_eq!(buttons, [["Delete everything…"]]);
}

#[tokio::test]
async fn a_channel_the_person_can_no_longer_read_is_neither_named_nor_counted() {
    let bot = E2EBot::start().await;
    let lia = bot.person_with("Lia", &[LEAD]).await;
    for (channel_id, said, hours) in [
        (GENERAL, "lunch at noon?", 3),
        (LEADERSHIP, "budget draft is ready", 2),
        (LEADERSHIP, "reviewing it tomorrow", 1),
    ] {
        bot.chatter(channel_id, &lia, said, &[], NOW - TimeDelta::hours(hours))
            .await;
    }
    bot.set_roles(&lia, &[]).await;

    let shown = bot.dm(&lia).slash("privacy", json!({})).await;

    let count = format!("<#{GENERAL}>: 1 message");
    assert!(
        shown.text().lines().any(|line| line == count),
        "{}",
        shown.text()
    );
    let hidden = LEADERSHIP.to_string();
    shown.assert_hides(&[&hidden, "leadership", "2 messages", "3 messages"]);
}

#[tokio::test]
async fn forgetting_everything_points_to_privacy() {
    let bot = E2EBot::start().await;
    let leo = leo_with_facts(&bot).await;

    let forgot = bot
        .dm(&leo)
        .say("forget everything you know about me")
        .await;

    forgot.assert_says(&["`/privacy` shows everything else I hold about you"]);
    assert!(bot.fact_rows(&leo).await.is_empty());
}

#[tokio::test]
async fn portuguese_caller_gets_portuguese_statements() {
    let bot = E2EBot::start().await;
    let bia = bot.person("Bia").await;
    bot.discord.speaks(bia.id, "pt-BR");

    let shown = bot.dm(&bia).slash("privacy", json!({})).await;

    shown.assert_says(&[
        "Mantido mesmo quando seus dados são apagados",
        "Não são mantidos backups",
    ]);
    shown.assert_portuguese();
}

#[tokio::test]
async fn the_statements_are_the_configured_periods() {
    let periods = [
        ("TRACE_RETENTION_DAYS", "30"),
        ("MEMORY_RETENTION_DAYS", "7"),
        ("BACKUP_RETENTION_DAYS", "14"),
    ];
    let (bot, _langfuse) = traced_with(&periods).await;
    let leo = bot.person("Leo").await;

    let shown = bot.dm(&leo).slash("privacy", json!({})).await;

    shown.assert_says(&[
        "recorded for up to 30 days, and admins can read them",
        "Recorded now: at least 0 of your questions.",
        "Deleted after 7 days",
        "They expire within 7 days.",
        "Database backups, until they age out after 14 days.",
    ]);
    shown.assert_hides(&["90 days"]);
}
