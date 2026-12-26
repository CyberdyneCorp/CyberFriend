//! What the running process sends without being asked, over the clock and the client of its edges.
use std::sync::Arc;

use chrono::TimeDelta;
use cyberfriend_adapters::discord::delivery::SCHEDULED_PREFIX;
use cyberfriend_server::composition::{Edges, build_obligation_notifier};
use serde_json::json;

use super::{TestDatabase, asked, edges_over, row_of, said, seeded};
use crate::{
    running::{Running, running, running_without, until},
    support::{GENERAL, LEAD, STAFF, Web, now, reply, settings},
};

const SWEEPING: [(&str, &str); 4] = [
    ("SCHEDULED_TASKS_ENABLED", "true"),
    ("ALERTS_ENABLED", "true"),
    ("INFURA_KEY", "k"),
    ("COINGECKO_API_KEY", "c"),
];

/// Past on the clock of the edges, and past only on the one on the wall.
const DUE: &str = "'2026-03-01T11:00:00Z'";
const NOT_YET: &str = "'2026-03-01T13:00:00Z'";

async fn queue(db: &TestDatabase, id: i64) {
    asked(db, id).await;
    let leo = row_of(STAFF);
    db.run(format!(
        "INSERT INTO notification (ask_key, person_id, channel_id, source_message_id, queued_at) \
         VALUES ('ask-{id}', {leo}, {GENERAL}, {id}, {DUE})"
    ))
    .await;
}

/// Something due for the lead in every sweep but the notifications, whose addressee is Leo.
async fn with_work() -> TestDatabase {
    let db = seeded().await;
    said(&db, 10, GENERAL, "the deploy was rolled back at noon").await;
    queue(&db, 11).await;
    let ana = row_of(LEAD);
    for (question, at) in [
        ("what happened with the deploy?", DUE),
        ("what happens later?", NOT_YET),
    ] {
        db.run(format!(
            "INSERT INTO scheduled_task (person_id, question, interval_hours, next_run_at) \
             VALUES ({ana}, '{question}', 24, {at})"
        ))
        .await;
    }
    for (asset, at) in [("BTC", DUE), ("ETH", NOT_YET)] {
        db.run(format!(
            "INSERT INTO position_alert (person_id, kind, asset, direction, price_level, \
             language, state, created_at, next_check_at) \
             VALUES ({ana}, 'price', '{asset}', 'above', 1000, 'en', 'below', {at}, {at})"
        ))
        .await;
    }
    db.run(format!(
        "INSERT INTO feature_request (person_id, text, normalized_hash, language, source_kind, \
         platform, status, notify_on_change, notified_status) \
         VALUES ({ana}, 'a dark theme', '\\x00', 'en', 'dm', 'discord', 'planned', TRUE, 'new')"
    ))
    .await;
    db
}

/// The prices of the edges' clock.
fn prices() -> Arc<Web> {
    let at = now().timestamp();
    Web::new(move |request| match request.host() {
        "api.coingecko.com" => {
            let quote = |usd| json!({"usd": usd, "last_updated_at": at});
            let quotes = json!({"bitcoin": quote(75_000), "ethereum": quote(2_000)});
            reply(200, &quotes)
        }
        _ => reply(500, &json!({})),
    })
}

fn direct_to(bot: &Running, who: i64) -> Vec<String> {
    let channel_id = bot.wire.direct_channel(who);
    let sent = bot.wire.sent().into_iter();
    sent.filter(|sent| sent.channel_id == channel_id)
        .map(|sent| sent.text())
        .collect()
}

/// Each sweep runs beside the gateway, sends in private, and reads what is due off the clock the
/// process was assembled over.
#[tokio::test]
async fn every_sweep_runs_on_the_clock_and_the_client_of_the_edges() {
    let db = with_work().await;
    let web = prices();
    let edges = Edges {
        http: web.clone(),
        ..edges_over(&db)
    };
    let bot = running(edges, &SWEEPING).await;

    let sweeps = [
        "notifications",
        "scheduled_tasks",
        "position_alerts",
        "suggestion_news",
    ];
    let details = until(|| {
        let details = bot.state.report().details;
        let done = sweeps.iter().all(|sweep| details.contains_key(*sweep));
        done.then_some(details)
    })
    .await;
    for sweep in sweeps {
        let at = details[sweep]["last_run_at"].as_f64().unwrap();
        assert!((at - now().timestamp() as f64).abs() < 1e-3, "{sweep}");
    }
    for sweep in &sweeps[1..] {
        assert_eq!(details[*sweep]["delivered"], 1, "{sweep}: {details:?}");
    }

    let to_ana = direct_to(&bot, LEAD);
    let [scheduled] = &containing(&to_ana, "rolled back")[..] else {
        panic!("{to_ana:?}")
    };
    assert!(scheduled.starts_with(SCHEDULED_PREFIX), "{scheduled}");
    // Only a scheduled answer has that heading: the others carry their own.
    for text in ["75,000", "a dark theme"] {
        let [found] = &containing(&to_ana, text)[..] else {
            panic!("{text}: {to_ana:?}")
        };
        assert!(!found.contains(SCHEDULED_PREFIX), "{found}");
    }
    assert_eq!(to_ana.len(), 3, "{to_ana:?}");
    let to_leo = direct_to(&bot, STAFF);
    assert_eq!(to_leo.len(), 1, "{to_leo:?}");
    assert!(to_leo[0].contains("review the migration"), "{to_leo:?}");
    assert!(web.hosts().contains("api.coingecko.com"));
    assert!(
        bot.wire
            .sent()
            .iter()
            .all(|sent| sent.channel_id != GENERAL)
    );
}

fn containing<'a>(texts: &'a [String], part: &str) -> Vec<&'a String> {
    texts.iter().filter(|text| text.contains(part)).collect()
}

/// Ingest queues, the bot sends, and the switch a person sets with the command is the one the drain
/// reads.
#[tokio::test]
async fn the_switch_and_the_drain_write_and_read_the_same_queue() {
    for (choice, received) in [("off", 0), ("on", 1)] {
        let db = seeded().await;
        let (bot, delivery) = running_without(edges_over(&db), &[], |sweeps| {
            sweeps.notifications.take().unwrap()
        })
        .await;
        let setting = json!([{"name": "setting", "type": 3, "value": choice}]);
        let said = bot.reply_to(|bot| bot.command(STAFF, "notifications", &setting));
        assert!(said.await.ephemeral);

        asked(&db, 11).await;
        let notifier = build_obligation_notifier(&settings(&[]), &db.pool()).unwrap();
        let earlier = now() - TimeDelta::minutes(10);
        notifier.sweep(earlier).await.unwrap();
        assert_eq!(db.count("notification").await, 1);
        delivery.deliver(now()).await.unwrap();
        assert_eq!(direct_to(&bot, STAFF).len(), received, "{choice}");
    }
}

/// Asked for in words, which the ask service recognises, and kept once the person has said yes.
#[tokio::test]
async fn an_alert_asked_for_in_words_is_proposed_and_kept() {
    let db = seeded().await;
    let edges = Edges {
        http: prices(),
        ..edges_over(&db)
    };
    let bot = running(edges, &SWEEPING).await;
    let words = "alert me when BTC goes above $80,000";
    let proposal = bot
        .reply_to(|bot| {
            bot.wire.direct_message(LEAD, words);
        })
        .await;
    assert_eq!(proposal.labels().len(), 2, "{proposal:?}");
    assert_eq!(db.count("position_alert").await, 0);
    // The bot learns the id of the proposal from the reply to sending it.
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    bot.wire.press(LEAD, &proposal, proposal.labels()[0]);
    let levels = "SELECT price_level::text FROM position_alert WHERE asset = 'BTC'";
    for _ in 0..200 {
        if let [level] = &db.values::<String>(levels).await[..] {
            assert!(level.starts_with("80000"), "{level}");
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("no alert was kept");
}
