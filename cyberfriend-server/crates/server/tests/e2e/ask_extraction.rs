//! "What was asked of me this week", from capture to a cited answer.
//!
//! The path no other scenario reaches: talk the bot is not addressed in is captured by ingest, the
//! extraction pass reads it through the production prompt and parser, and the question is then answered
//! from the rows, with no search.
//!
//! Bea asks Leo something yesterday and something else twelve days ago, Lia asks Leo something in
//! #leadership, which Leo cannot read, and Bea says something that asks nothing.
use chrono::TimeDelta;
use serde_json::{Value, json};

use crate::harness::{E2EBot, GENERAL, GUILD_ID, LEAD, LEADERSHIP, NOW, model::ASK_EXTRACTION};

const REVIEW: &str = "@Leo can you review the rollback plan before friday?";
const INVOICES: &str = "@Leo could you send me the invoice numbers?";
const MEMO: &str = "@Leo can you draft the reorg memo?";
const CHATTER: &str = "the coffee machine is working again";

/// What the model says it read: a request to Leo.
fn request(text: &str) -> Value {
    json!([{"kind": "request", "text": text, "addressee": "Leo", "addressee_is_group": false,
            "confidence": 0.9}])
}

#[tokio::test]
async fn a_captured_ask_is_answered_with_a_citation_to_its_message() {
    let bot = E2EBot::start().await;
    let (leo, bea) = (bot.person("Leo").await, bot.person("Bea").await);
    let lia = bot.person_with("Lia", &[LEAD]).await;
    bot.chat
        .script_asks(REVIEW, request("review the rollback plan before Friday"));
    bot.chat
        .script_asks(INVOICES, request("send the invoice numbers"));
    bot.chat.script_asks(MEMO, request("draft the reorg memo"));

    bot.chatter(GENERAL, &bea, REVIEW, &[&leo], NOW - TimeDelta::days(1))
        .await;
    bot.chatter(GENERAL, &bea, INVOICES, &[&leo], NOW - TimeDelta::days(12))
        .await;
    bot.chatter(LEADERSHIP, &lia, MEMO, &[&leo], NOW - TimeDelta::hours(2))
        .await;
    bot.chatter(GENERAL, &bea, CHATTER, &[], NOW - TimeDelta::hours(1))
        .await;

    // One call for each addressed message. The chatter is no candidate.
    assert_eq!(bot.extract_asks().await, [ASK_EXTRACTION; 3]);

    let turn = bot
        .channel(GENERAL, &leo)
        .say("what was asked of me this week?")
        .await;

    let asked = bot.message_id(REVIEW);
    let link = format!("https://discord.com/channels/{GUILD_ID}/{GENERAL}/{asked}");
    turn.assert_says(&["review the rollback plan before Friday", &link]);
    // Outside the week, and in a channel Leo cannot read.
    turn.assert_hides(&["invoice", "reorg"]);
    turn.assert_no_reasoning();
}
