//! "Fechou, vamos com X": a decision captured in talk becomes a stored row.
//!
//! The ingest half only: a Portuguese conclusion nobody was addressed in is captured, passes the filter
//! on its marker alone, is read through the production prompt and parser, and is stored against the
//! message that settled it, with the proposal it settled as evidence. The proposal carries a marker
//! too, is read, and stores nothing.
use chrono::TimeDelta;
use serde_json::json;

use crate::harness::{E2EBot, GENERAL, NOW, model::ASK_EXTRACTION};

const PROPOSAL: &str = "bora fazer o deploy na sexta?";
const CONCLUSION: &str = "fechou, deploy na sexta então";
const CHATTER: &str = "a máquina de café voltou a funcionar";

#[tokio::test]
async fn a_portuguese_decision_is_stored_and_a_proposal_is_not() {
    let bot = E2EBot::start().await;
    let (leo, bea) = (bot.person("Leo").await, bot.person("Bea").await);
    let decided =
        json!([{"summary": "O deploy passa a ser na sexta", "topic": "deploy", "confidence": 0.9}]);
    bot.chat.script_decisions(CONCLUSION, decided);

    bot.chatter(GENERAL, &bea, PROPOSAL, &[], NOW - TimeDelta::minutes(3))
        .await;
    bot.chatter(GENERAL, &leo, CONCLUSION, &[], NOW - TimeDelta::minutes(2))
        .await;
    bot.chatter(GENERAL, &bea, CHATTER, &[], NOW - TimeDelta::minutes(1))
        .await;

    // Both messages with a marker are read. The chatter carries no signal.
    assert_eq!(bot.extract_asks().await, [ASK_EXTRACTION; 2]);

    let rows = bot.decision_rows().await;
    let [row] = &rows[..] else {
        panic!("not one decision: {rows:#?}")
    };
    assert_eq!(
        (row.source_message_id, row.channel_id),
        (bot.message_id(CONCLUSION), GENERAL)
    );
    assert_eq!(row.summary, "O deploy passa a ser na sexta");
    assert_eq!(row.topic.as_deref(), Some("deploy"));
    // The model was shown the proposal as context, so the decision rests on it: deleting the proposal,
    // or its author opting out, must be able to reach this row.
    assert_eq!(
        row.evidence_message_ids,
        [bot.message_id(CONCLUSION), bot.message_id(PROPOSAL)]
    );
    assert!(row.embedded);
}

#[tokio::test]
async fn a_proposal_alone_stores_no_decision() {
    let bot = E2EBot::start().await;
    let bea = bot.person("Bea").await;

    bot.chatter(GENERAL, &bea, PROPOSAL, &[], NOW - TimeDelta::minutes(1))
        .await;

    assert_eq!(bot.extract_asks().await, [ASK_EXTRACTION]);
    assert!(bot.decision_rows().await.is_empty());
}
