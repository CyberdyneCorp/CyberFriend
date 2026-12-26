//! "O que decidimos sobre o deploy?", from talk to a dated, cited answer.
//!
//! Both processes: ingest captures a proposal and the conclusion that settles it, the extraction pass
//! stores the decision, and the bot answers from the row: no call of the chat model, the date in Sao
//! Paulo, and a citation of the concluding message.
//!
//! The conclusion is at 01:30 UTC on Saturday 29 August, which is still Friday the 28th in Sao Paulo:
//! the date the answer must show.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::app::disclosure::SUPPRESSED_ANSWER;
use serde_json::json;

use crate::harness::{
    E2EBot, Edge, GENERAL, GUILD_ID, LEAD, LEADERSHIP, NOW, Person, model::ASK_EXTRACTION,
    process::utc,
};

const PROPOSAL: &str = "bora fazer o deploy na sexta?";
const CONCLUSION: &str = "fechou, deploy na sexta então";
const SUMMARY: &str = "O deploy passa a ser na sexta";
const FREEZE: &str = "fechado: congelamos o deploy até outubro";
const FREEZE_SUMMARY: &str = "O deploy fica congelado até outubro";
const COFFEE: &str = "a máquina de café será trocada na sexta";
/// What #general itself said about the deploy, for retrieval to answer from.
const ROLLOUT: &str = "o deploy de hoje vai ser às 18h";

const QUESTION: &str = "o que decidimos sobre o deploy?";

fn decided_at() -> DateTime<Utc> {
    utc(2026, 8, 29, 1, 30)
}

fn link(bot: &E2EBot, text: &str, channel_id: i64) -> String {
    format!(
        "https://discord.com/channels/{GUILD_ID}/{channel_id}/{}",
        bot.message_id(text)
    )
}

/// Bea proposes and Leo concludes in #general, and the pass stores one decision. Returns Bea.
async fn settle_the_deploy(bot: &E2EBot) -> Person {
    let (leo, bea) = (bot.person("Leo").await, bot.person("Bea").await);
    let decided = json!([{"summary": SUMMARY, "topic": "deploy", "confidence": 0.9}]);
    bot.chat.script_decisions(CONCLUSION, decided);
    bot.chatter(
        GENERAL,
        &bea,
        PROPOSAL,
        &[],
        decided_at() - TimeDelta::minutes(2),
    )
    .await;
    bot.chatter(GENERAL, &leo, CONCLUSION, &[], decided_at())
        .await;
    assert_eq!(bot.extract_asks().await, [ASK_EXTRACTION; 2]);
    assert_eq!(bot.decision_rows().await.len(), 1);
    bea
}

#[tokio::test]
async fn a_portuguese_question_gets_a_dated_cited_portuguese_answer() {
    let bot = E2EBot::start().await;
    let bea = settle_the_deploy(&bot).await;

    let turn = bot.dm(&bea).say(QUESTION).await;

    assert_eq!(turn.schemas, [""; 0], "the answer calls no chat model");
    let text = turn.text();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "Decisões sobre o deploy:");
    assert_eq!(lines[1], format!("1. 28/08/2026 — Leo: {SUMMARY} [1]"));
    // The language of the whole is not checked: the heading over the citations is English for every
    // cited answer.
    turn.assert_says(&[&link(&bot, CONCLUSION, GENERAL), CONCLUSION]);
}

#[tokio::test]
async fn an_english_question_gets_an_english_answer() {
    let bot = E2EBot::start().await;
    let bea = settle_the_deploy(&bot).await;

    let turn = bot
        .dm(&bea)
        .say("what did we decide about the deploy last week?")
        .await;

    assert_eq!(turn.schemas, [""; 0]);
    let text = turn.text();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "Decisions about the deploy from 24 Aug to 30 Aug:"
    );
    // The summary stays in the language the decision was taken in.
    assert_eq!(lines[1], format!("1. 28 Aug 2026 — Leo: {SUMMARY} [1]"));
    turn.assert_says(&[&link(&bot, CONCLUSION, GENERAL)]);
}

/// Lia may read #leadership and #general may not, so neither may the answer.
#[tokio::test]
async fn a_leadership_decision_asked_about_in_general_falls_through_unleaked() {
    let bot = E2EBot::start().await;
    let lia = bot.person_with("Lia", &[LEAD]).await;
    // Somebody in #general who cannot read #leadership. Otherwise the audience of the room would be Lia
    // alone, who may read everything.
    let bea = bot.person("Bea").await;
    let said = [(bea.id, "Bea", ROLLOUT, NOW - TimeDelta::hours(1))];
    bot.seed_conversation(GENERAL, &said).await;
    let decided = json!([{"summary": FREEZE_SUMMARY, "topic": "deploy", "confidence": 0.9}]);
    bot.chat.script_decisions(FREEZE, decided);
    bot.chatter(LEADERSHIP, &lia, FREEZE, &[], NOW - TimeDelta::hours(2))
        .await;
    assert_eq!(bot.extract_asks().await, [ASK_EXTRACTION]);

    let public = bot.channel(GENERAL, &lia).say(QUESTION).await;

    public.assert_hides(&[
        "Decisões sobre",
        FREEZE_SUMMARY,
        FREEZE,
        &format!("/{LEADERSHIP}/"),
    ]);
    // Reasoning answered, from what #general may read. `searched` alone does not show it: the probe for
    // withheld evidence searches too, and a decision that only the check of the audience stopped
    // becomes the refusal, not this answer.
    assert!(
        public.schemas.contains(&"grounded_answer".to_owned()),
        "{:?}",
        public.schemas
    );
    public.assert_hides(&[SUPPRESSED_ANSWER]);
    public.assert_says(&[ROLLOUT]);

    let private = bot.dm(&lia).say(QUESTION).await;
    private.assert_says(&[FREEZE_SUMMARY, &link(&bot, FREEZE, LEADERSHIP)]);
}

#[tokio::test]
async fn deleting_the_source_or_the_proposal_takes_the_decision_away() {
    for deleted in [CONCLUSION, PROPOSAL] {
        let bot = E2EBot::start().await;
        let bea = settle_the_deploy(&bot).await;

        bot.delete(deleted).await;

        let turn = bot.dm(&bea).say(QUESTION).await;
        turn.assert_hides(&[SUMMARY, "Decisões sobre"]);
        assert!(
            turn.searched,
            "{deleted:?}: did not fall through to retrieval"
        );
        assert!(bot.decision_rows().await.is_empty(), "{deleted:?}");
    }
}

#[tokio::test]
async fn no_matching_decision_falls_through_to_retrieval() {
    let bot = E2EBot::start().await;
    let bea = settle_the_deploy(&bot).await;
    let said = [(bea.id, "Bea", COFFEE, NOW - TimeDelta::days(1))];
    bot.seed_conversation(GENERAL, &said).await;

    let turn = bot
        .dm(&bea)
        .say("o que decidimos sobre a máquina de café?")
        .await;

    // The decision about the deploy is not near enough to list.
    turn.assert_hides(&["Decisões sobre", SUMMARY]);
    assert_eq!(turn.edge(), Edge::Corpus);
    turn.assert_says(&[COFFEE]);
    assert!(turn.schemas.contains(&"grounded_answer".to_owned()));
}
