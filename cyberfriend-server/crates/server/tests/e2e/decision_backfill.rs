//! History captured before the decision log, answered after a backfill.
//!
//! Ingest captured a proposal and its conclusion, and the pass read them when nothing extracted
//! decisions: both are recorded as extracted, no decision exists, and the question falls through. The
//! operator runs the backfill, the backlog worker drains what it reset, and the same question gets a
//! dated, cited answer. Talk with no marker is not read a second time.
use chrono::TimeDelta;
use serde_json::json;

use crate::harness::{E2EBot, GENERAL, GUILD_ID, model::ASK_EXTRACTION, process::utc};

const PROPOSAL: &str = "bora fazer o deploy na sexta?";
const CONCLUSION: &str = "fechou, deploy na sexta então";
const CHATTER: &str = "a máquina de café voltou a funcionar";
const SUMMARY: &str = "O deploy passa a ser na sexta";

#[tokio::test]
async fn history_from_before_the_feature_yields_cited_decisions() {
    let decided_at = utc(2026, 8, 20, 15, 0);
    let bot = E2EBot::start().await;
    let (leo, bea) = (bot.person("Leo").await, bot.person("Bea").await);
    bot.chatter(
        GENERAL,
        &bea,
        PROPOSAL,
        &[],
        decided_at - TimeDelta::minutes(2),
    )
    .await;
    bot.chatter(GENERAL, &leo, CONCLUSION, &[], decided_at)
        .await;
    bot.chatter(
        GENERAL,
        &bea,
        CHATTER,
        &[],
        decided_at + TimeDelta::minutes(5),
    )
    .await;
    // The passes as they ran before decisions: the live one and the backlog, which reads the seeded
    // archive too, read everything, and nothing is decided.
    bot.extract_asks().await;
    bot.drain_backlog().await;
    assert_eq!(bot.drain_backlog().await, [""; 0]);
    assert!(bot.decision_rows().await.is_empty());

    let decided = json!([{"summary": SUMMARY, "topic": "deploy", "confidence": 0.9}]);
    bot.chat.script_decisions(CONCLUSION, decided);
    let report = bot
        .ingest
        .backfill_decisions(&["--since", "2026-08-01"])
        .await;

    // The proposal and the conclusion carry a marker, and the chatter does not.
    assert_eq!((report.matched, report.reset), (2, 2));
    assert_eq!(bot.drain_backlog().await, [ASK_EXTRACTION; 2]);
    let decisions = bot.decision_rows().await;
    let sources: Vec<i64> = decisions.iter().map(|row| row.source_message_id).collect();
    assert_eq!(sources, [bot.message_id(CONCLUSION)]);
    assert_eq!(
        bot.drain_backlog().await,
        [""; 0],
        "drained once, and not paid for again"
    );

    let turn = bot.dm(&bea).say("o que decidimos sobre o deploy?").await;

    assert_eq!(turn.schemas, [""; 0], "the answer calls no chat model");
    let text = turn.text();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "Decisões sobre o deploy:");
    assert_eq!(lines[1], format!("1. 20/08/2026 — Leo: {SUMMARY} [1]"));
    let cited = bot.message_id(CONCLUSION);
    let link = format!("https://discord.com/channels/{GUILD_ID}/{GENERAL}/{cited}");
    turn.assert_says(&[&link, CONCLUSION]);
}
