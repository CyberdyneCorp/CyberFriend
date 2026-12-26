//! `/suggest` and `/suggestions` through the assembled process and a real database.
//!
//! A suggestion written as a message is proposed with [Record suggestion] and [No, answer it], stored
//! only on the first, and otherwise answered as the message would have been. Every other route wins
//! over proposing it.
//!
//! With the command a person gets a private acknowledgement with the number of the suggestion and who
//! will see it, [Yes] and [No] that only they can press, their own list, and refusals that store
//! nothing.
use std::time::Duration;

use cyberfriend_adapters::discord::suggestions::PROPOSAL_WINDOW;
use cyberfriend_core::ports::feature_requests::{
    FeatureRequestTriage, RequestStatus, TriageChange,
};
use cyberfriend_postgres::feature_requests_postgres::PostgresFeatureRequestTriage;
use serde_json::json;

use crate::{
    discord_wire::{Sent, Via},
    harness::{
        Deployment, E2EBot, Edge, GENERAL, GUILD_ID, Turn,
        holdings::{COINGECKO_KEY, WALLET, WATCHED, base_chain, bitcoin, coingecko},
        process::utc,
        web::{PRICE_HOST, document},
    },
};

const YES_NO: [&str; 2] = ["Yes", "No"];
const PROPOSED: [&str; 2] = ["Record suggestion", "No, answer it"];

#[derive(Debug, sqlx::FromRow)]
struct Row {
    id: i64,
    text: String,
    language: String,
    source_kind: String,
    guild_id: Option<i64>,
    channel_id: Option<i64>,
    status: String,
    notify_on_change: bool,
}

async fn rows(bot: &E2EBot) -> Vec<Row> {
    let rows = sqlx::query_as(
        "SELECT id, text, language, source_kind, guild_id, channel_id, status, notify_on_change \
         FROM feature_request ORDER BY id",
    );
    rows.fetch_all(bot.pool()).await.unwrap()
}

/// The one suggestion there is.
async fn row(bot: &E2EBot) -> Row {
    let mut rows = rows(bot).await;
    assert_eq!(rows.len(), 1, "{rows:#?}");
    rows.remove(0)
}

fn all_disabled(sent: &Sent, labels: &[&str]) -> bool {
    sent.disabled == labels.iter().map(|label| (*label).to_owned()).collect()
}

/// Nothing to press on anything that was sent.
fn assert_no_proposal(turn: &Turn) {
    assert!(
        turn.sent.iter().all(|sent| sent.buttons.is_empty()),
        "{:#?}",
        turn.sent
    );
}

#[tokio::test]
async fn suggest_then_list_it_and_opt_into_status_news() {
    let bot = E2EBot::start().await;
    let (leo, ana) = (bot.person("Leo").await, bot.person("Ana").await);
    let here = bot.channel(GENERAL, &leo);
    let suggestion = "Show a weekly digest of decisions";

    let suggested = here.slash("suggest", json!({"text": suggestion})).await;

    suggested.assert_no_reasoning();
    let ack = suggested.only();
    assert!(ack.via == Via::FollowUp && ack.ephemeral);
    let stored = row(&bot).await;
    assert!(
        ack.content
            .starts_with(&format!("Recorded as **#{}**.", stored.id))
    );
    assert!(
        ack.content
            .contains("The team will see your text and your Discord name")
    );
    assert_eq!(ack.labels(), YES_NO);
    assert_eq!(
        (
            &*stored.text,
            &*stored.language,
            &*stored.source_kind,
            &*stored.status
        ),
        (suggestion, "en", "command", "new")
    );
    assert_eq!(
        (stored.guild_id, stored.channel_id),
        (Some(GUILD_ID), Some(GENERAL))
    );
    assert!(!stored.notify_on_change, "no messages until they say yes");

    let intruder = bot.channel(GENERAL, &ana).press(ack, "Yes").await;
    let refusal = intruder.only();
    assert!(refusal.ephemeral);
    assert!(
        refusal
            .content
            .contains("Only the person who made this suggestion")
    );
    assert!(!row(&bot).await.notify_on_change);

    let answered = here.press(ack, "Yes").await;
    let note = answered.only();
    assert!(
        note.content
            .contains("I'll send you a direct message when its status changes")
    );
    assert!(all_disabled(note, &YES_NO));
    assert!(row(&bot).await.notify_on_change);

    let listed = bot.dm(&leo).slash("suggestions", json!({})).await;
    assert!(listed.only().ephemeral);
    listed.assert_says(&[&format!("**#{}** - new - {suggestion}", stored.id)]);
    let hers = bot.dm(&ana).slash("suggestions", json!({})).await;
    hers.assert_hides(&["Show a weekly digest"]);
}

/// The console changes the status. The bot sends one message, and none to somebody who did not say yes.
#[tokio::test]
async fn a_status_change_is_told_once_to_the_author_who_asked() {
    let bot = E2EBot::start().await;
    let (leo, ana) = (bot.person("Leo").await, bot.person("Ana").await);
    let here = bot.channel(GENERAL, &leo);
    let asked = here
        .slash("suggest", json!({"text": "Dark mode for the digest"}))
        .await;
    here.press(asked.only(), "Yes").await;
    bot.channel(GENERAL, &ana)
        .slash("suggest", json!({"text": "Voice replies"}))
        .await;
    let stored = rows(&bot).await;
    assert_eq!(stored.len(), 2);
    let triage = PostgresFeatureRequestTriage::new(bot.pool().clone());
    for suggestion in &stored {
        let planned = TriageChange {
            status: Some(RequestStatus::Planned),
            ..TriageChange::default()
        };
        let at = utc(2026, 9, 26, 12, 0);
        triage
            .triage(suggestion.id, &planned, "ana", at)
            .await
            .unwrap()
            .unwrap();
    }
    let sweep = || async {
        bot.process.sweeps.suggestion_news.run_due().await.unwrap();
    };

    let swept = bot.turn(sweep()).await;
    let again = bot.turn(sweep()).await;

    let told = swept.only();
    assert_eq!(told.via, Via::Dm);
    assert_eq!(told.channel_id, bot.discord.direct_channel(leo.id));
    let news = format!("Your suggestion **#{}** is now **planned**.", stored[0].id);
    assert!(told.content.starts_with(&news), "{}", told.content);
    assert!(told.content.contains("> Dark mode for the digest"));
    assert!(again.sent.is_empty());
}

#[tokio::test]
async fn the_same_suggestion_twice_is_one_record() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.slash("suggest", json!({"text": "Dark mode, please!"}))
        .await;

    let again = dm
        .slash("suggest", json!({"text": "dark mode please"}))
        .await;

    let stored = row(&bot).await;
    let already = format!(
        "You already suggested that: it's recorded as **#{}**.",
        stored.id
    );
    assert_eq!(again.text(), already);
    assert_eq!(
        (stored.guild_id, stored.channel_id),
        (None, None),
        "a DM keeps no location"
    );
}

#[tokio::test]
async fn contact_details_are_refused_with_the_reason() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;

    let text = json!({"text": "email me at leo@example.com when it ships"});
    let refused = bot.dm(&leo).slash("suggest", text).await;

    refused.assert_says(&["it contains an email address"]);
    assert_no_proposal(&refused);
    assert!(rows(&bot).await.is_empty());
}

#[tokio::test]
async fn answered_in_portuguese() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    bot.discord.speaks(leo.id, "pt-BR");

    let text = json!({"text": "avisar quando alguém me marcar numa mensagem"});
    let suggested = bot.dm(&leo).slash("suggest", text).await;

    suggested.assert_portuguese();
    suggested.assert_says(&["A equipe vai ver o seu texto"]);
    assert_eq!(suggested.sent[0].labels(), ["Sim", "Não"]);
    assert_eq!(row(&bot).await.language, "pt");
}

#[tokio::test]
async fn opting_out_deletes_suggestions_and_takes_no_more() {
    let bot = E2EBot::start().await;
    let (leo, ana) = (bot.person("Leo").await, bot.person("Ana").await);
    let dm = bot.dm(&leo);
    dm.slash("suggest", json!({"text": "Dark mode"})).await;
    bot.dm(&ana)
        .slash("suggest", json!({"text": "Light mode"}))
        .await;

    bot.admin_opt_out(leo.id).await;

    assert_eq!(row(&bot).await.text, "Light mode");
    let refused = dm.slash("suggest", json!({"text": "Sepia mode"})).await;
    refused.assert_says(&["You've opted out"]);
    assert_eq!(row(&bot).await.text, "Light mode");
}

// --- suggestions written as messages --------------------------------------------------------------

fn proposal(turn: &Turn) -> &Sent {
    assert_eq!(turn.only().labels(), PROPOSED);
    turn.only()
}

#[tokio::test]
async fn a_suggestion_in_a_message_is_recorded_only_when_confirmed() {
    let bot = E2EBot::start().await;
    let (leo, ana) = (bot.person("Leo").await, bot.person("Ana").await);
    let here = bot.channel(GENERAL, &leo);

    let asked = here
        .say("I have a feature request: tell me when someone mentions me")
        .await;

    let offer = proposal(&asked);
    asked.assert_no_reasoning();
    assert_eq!(offer.via, Via::Reply);
    assert!(offer.content.contains("> tell me when someone mentions me"));
    assert!(
        offer
            .content
            .contains("They will see your text and your name")
    );
    assert!(
        rows(&bot).await.is_empty(),
        "nothing is stored before the press"
    );

    let intruder = bot
        .channel(GENERAL, &ana)
        .press(offer, "Record suggestion")
        .await;
    let refusal = intruder.only();
    assert!(refusal.ephemeral);
    assert!(
        refusal
            .content
            .contains("Only the person who made this suggestion")
    );
    assert!(rows(&bot).await.is_empty());

    let recorded = here.press(offer, "Record suggestion").await;
    let ack = recorded.only();
    let stored = row(&bot).await;
    assert!(
        ack.content
            .starts_with(&format!("Recorded as **#{}**.", stored.id))
    );
    assert_eq!(ack.labels(), YES_NO);
    assert_eq!(
        (&*stored.text, &*stored.language, &*stored.source_kind),
        ("tell me when someone mentions me", "en", "channel")
    );
    assert_eq!(
        (stored.guild_id, stored.channel_id),
        (Some(GUILD_ID), Some(GENERAL))
    );
    assert!(!stored.notify_on_change && !recorded.searched);

    let answered = here.press(ack, "Yes").await;
    answered.assert_says(&["I'll send you a direct message"]);
    assert!(row(&bot).await.notify_on_change);
}

#[tokio::test]
async fn a_portuguese_suggestion_is_proposed_in_portuguese() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);

    let asked = dm
        .say("tenho uma sugestão: avisar quando alguém me marcar")
        .await;

    let offer = asked.only();
    assert_eq!(offer.labels(), ["Registrar sugestão", "Não, responda"]);
    assert!(offer.content.contains("> avisar quando alguém me marcar"));
    asked.assert_portuguese();

    let recorded = dm.press(offer, "Registrar sugestão").await;
    let stored = row(&bot).await;
    assert!(
        recorded
            .text()
            .starts_with(&format!("Registrada como **#{}**.", stored.id))
    );
    assert_eq!(
        (&*stored.text, &*stored.language, &*stored.source_kind),
        ("avisar quando alguém me marcar", "pt", "dm")
    );
    assert_eq!((stored.guild_id, stored.channel_id), (None, None));
}

/// The proposal says why it is over, and the answer follows as a reply.
fn assert_answered_instead(turn: &Turn, note: &str) {
    assert_eq!(
        (turn.sent[0].via, turn.sent[0].content.as_str()),
        (Via::Edit, note)
    );
    assert!(all_disabled(&turn.sent[0], &PROPOSED));
    assert!(
        turn.searched,
        "not answered as the message would have been without the proposal"
    );
    assert_eq!(turn.sent[1].via, Via::Reply);
}

#[tokio::test]
async fn declining_answers_the_message_and_stores_nothing() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    let asked = dm
        .say("it would be nice if you could summarise the launch thread")
        .await;
    let offer = proposal(&asked);

    let declined = dm.press(offer, "No, answer it").await;

    assert_answered_instead(&declined, "Not recorded. Here's the answer instead.");
    assert!(rows(&bot).await.is_empty());
    let late = dm.press(offer, "Record suggestion").await;
    assert!(late.sent.is_empty(), "one answer for each proposal");
}

#[tokio::test]
async fn an_unanswered_proposal_answers_the_message_when_it_expires() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let asked = bot
        .dm(&leo)
        .say("feature request: a weekly digest of decisions")
        .await;
    let offer = proposal(&asked);
    assert_eq!(PROPOSAL_WINDOW, Duration::from_secs(120));
    assert_eq!(bot.view_timeout(offer), PROPOSAL_WINDOW);

    let expired = bot.expire(offer).await;

    let note = "No answer, so I didn't record it. Here's the answer instead.";
    assert_answered_instead(&expired, note);
    assert!(rows(&bot).await.is_empty());
}

#[tokio::test]
async fn words_about_suggestions_are_questions() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);

    for question in [
        "qual foi a sugestão do João?",
        "you should be able to tell me X",
    ] {
        let turn = dm.say(question).await;
        assert_no_proposal(&turn);
        assert!(turn.searched, "{question}");
    }
}

#[tokio::test]
async fn a_price_question_after_the_form_is_answered_with_the_price() {
    let market = [
        ("MARKET_TOOLS_ENABLED", "true"),
        ("COINGECKO_API_KEY", COINGECKO_KEY),
    ];
    let bot = Deployment::with(&market).start().await;
    bot.web.script(PRICE_HOST, bitcoin());
    let leo = bot.person("Leo").await;

    let turn = bot.dm(&leo).say("sugestão: me diga o preço do BTC").await;

    assert_eq!(turn.edge(), Edge::Market);
    assert!(!turn.searched);
    turn.assert_says(&["Bitcoin (BTC): 63,210 USD"]);
    assert_no_proposal(&turn);
    assert!(rows(&bot).await.is_empty());
}

#[tokio::test]
async fn a_portfolio_request_after_the_form_is_answered_from_the_chain() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    bot.save_wallet(&leo, WALLET).await;
    bot.serve_base(base_chain());

    let turn = bot
        .dm(&leo)
        .say("it would be nice if you could show my portfolio")
        .await;

    assert_eq!(turn.edge(), Edge::Chain);
    assert!(!turn.searched);
    turn.assert_says(&["Total ≈"]);
    assert_no_proposal(&turn);
}

#[tokio::test]
async fn an_alert_request_after_the_form_is_an_alert_proposal() {
    let alerts = [
        ("ALERTS_ENABLED", "true"),
        ("COINGECKO_API_KEY", COINGECKO_KEY),
    ];
    let bot = Deployment::with(&alerts).start().await;
    bot.web.script(
        PRICE_HOST,
        document(coingecko(97412.35, 2480.50, 1_788_264_000)),
    );
    let leo = bot.person("Leo").await;
    bot.save_wallet(&leo, WATCHED).await;

    let turn = bot
        .dm(&leo)
        .say("feature request: notify me when BTC hits 100k")
        .await;

    let offer = turn.only();
    assert_eq!(offer.labels(), ["Confirm", "Cancel"]);
    assert!(
        offer.content.contains("**BTC** above **$100,000**"),
        "{}",
        offer.content
    );
    assert!(rows(&bot).await.is_empty());
}
