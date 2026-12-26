//! Voice messages posted in channels, recorded by ingest as media that waits.
//!
//! Each message goes through the production listener, so "no row" is the gate production applies: a
//! direct message, a private thread and a channel out of scope never become a stored message, and media
//! cannot exist without one. Only what Discord says of the file is recorded: nothing is downloaded and
//! no model is called.
//!
//! #general is indexed and #leadership is not.
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

use crate::{
    discord_wire::{message, thread, user},
    harness::{Deployment, E2EBot, GENERAL, LEADERSHIP, NOW, Person, discord::attachment},
};

const CDN_URL: &str = "https://cdn.discordapp.com/attachments/1/2/voice-message.ogg?ex=6&is=7&hm=8";
const PRIVATE_THREAD: i64 = 555;
const PRIVATE: u8 = 12;
const VOICE_MESSAGE: u64 = 1 << 13;

/// Media recorded from a week ago on, with only #general indexed.
async fn media_bot() -> E2EBot {
    let changes = [
        ("INDEXED_CHANNEL_IDS", "100"),
        ("MEDIA_ENABLED_AT", "2026-08-25T12:00:00+00:00"),
    ];
    Deployment::with(&changes).start().await
}

fn at() -> DateTime<Utc> {
    NOW - TimeDelta::minutes(5)
}

fn recorded(mut said: Value) -> Value {
    said["attachments"] = json!([attachment(CDN_URL, Some(6.5))]);
    said["flags"] = json!(VOICE_MESSAGE);
    said
}

fn voice_note(bot: &E2EBot, by: &Person, channel_id: i64) -> Value {
    recorded(bot.discord.chatter(by, channel_id, "", &[], at()))
}

#[derive(Debug, PartialEq, sqlx::FromRow)]
struct Media {
    message_id: i64,
    kind: String,
    declared_type: Option<String>,
    byte_size: Option<i64>,
    duration_secs: Option<f64>,
    source_url: Option<String>,
    status: String,
    attempts: i64,
    text: Option<String>,
}

async fn media(bot: &E2EBot) -> Vec<Media> {
    let rows = sqlx::query_as(
        "SELECT message_id, kind, declared_type, byte_size::bigint, \
         duration_secs::double precision, source_url, status, attempts::bigint, text \
         FROM message_media ORDER BY id",
    );
    rows.fetch_all(bot.pool()).await.unwrap()
}

fn id(said: &Value) -> i64 {
    said["id"].as_str().unwrap().parse().unwrap()
}

/// Neither a request nor a call of the model.
fn assert_nothing_asked(bot: &E2EBot) {
    assert_eq!(bot.web.count(), 0);
    assert!(bot.chat.calls.lock().is_empty());
}

#[tokio::test]
async fn a_voice_note_outside_an_indexed_channel_is_never_recorded() {
    let bot = media_bot().await;
    let bea = bot.person("Bea").await;
    let direct = bot.discord.direct_channel(bea.id);
    let in_dm = message(bot.discord.new_id(), direct, &user(bea.id, &bea.name), "");
    bot.ingest
        .sees("THREAD_CREATE", thread(PRIVATE_THREAD, GENERAL, PRIVATE));

    for (place, said) in [
        ("a DM", recorded(in_dm)),
        ("a private thread", voice_note(&bot, &bea, PRIVATE_THREAD)),
        ("#leadership", voice_note(&bot, &bea, LEADERSHIP)),
    ] {
        assert!(!bot.ingest.deliver(said).await, "{place}");
    }

    assert_eq!(media(&bot).await, []);
    // The same in #general is recorded, so the gate above is the channel.
    let indexed = voice_note(&bot, &bea, GENERAL);
    assert!(bot.ingest.deliver(indexed.clone()).await);
    let sources: Vec<i64> = media(&bot).await.iter().map(|row| row.message_id).collect();
    assert_eq!(sources, [id(&indexed)]);
    assert_nothing_asked(&bot);
}

#[tokio::test]
async fn a_voice_note_in_an_indexed_channel_is_one_pending_row() {
    let bot = media_bot().await;
    let bea = bot.person("Bea").await;
    let said = voice_note(&bot, &bea, GENERAL);

    assert!(bot.ingest.deliver(said.clone()).await);
    // Delivered again, as after a resume or by reconciliation, it refreshes the row and adds none.
    bot.ingest.deliver(said.clone()).await;

    let waiting = Media {
        message_id: id(&said),
        kind: "voice".to_owned(),
        declared_type: Some("audio/ogg".to_owned()),
        byte_size: Some(48_000),
        duration_secs: Some(6.5),
        source_url: Some(CDN_URL.to_owned()),
        status: "pending".to_owned(),
        attempts: 0,
        text: None,
    };
    assert_eq!(media(&bot).await, [waiting]);
    assert_nothing_asked(&bot);
}
