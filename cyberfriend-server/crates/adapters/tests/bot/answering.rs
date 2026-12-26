//! Questions by mention, by direct message and with `/ask`: who may read the answer, and what only
//! the asker is told.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use async_trait::async_trait;
use cyberfriend_adapters::discord::bot::{
    Features,
    answering::{PROGRESS_AFTER, failure_note, progress_note, question_limit_reply},
};
use cyberfriend_core::{
    app::{
        disclosure::WithheldEvidenceProbe, language::Language, limits::RateLimiter,
        self_description::Capabilities,
    },
    domain::{
        audience::{Audience, DeliveryMode},
        identity::{Channels, Viewer},
    },
    ports::answers::Answer,
};
use serde_json::json;
use tokio::sync::Notify;

use crate::{
    discord::{capture_logs, ch, logged, pass, person, until},
    support::{ALICE, Answers, BOB, Desk, GENERAL, GUILD, LEADERSHIP, command_data, desk},
    wire::{BOT_ID, Via, message, thread, user},
};

fn channels(ids: &[i64]) -> Channels {
    ids.iter().map(|id| ch(*id)).collect()
}

// --- where the answer goes ------------------------------------------------------------

#[tokio::test]
async fn a_mention_is_answered_for_the_channel() {
    let answers = Answers::saying("here you go");
    let desk = desk(&answers).await;
    desk.mention(ALICE, " what is new?");
    let reply = desk.only().await;
    assert_eq!((reply.via, reply.channel_id), (Via::Reply, GENERAL));
    assert_eq!(reply.content, "here you go");

    let question = answers.seen.get().remove(0);
    assert_eq!(question.text, "what is new?");
    assert_eq!(question.asker.person, person(ALICE));
    // Alice reads #leadership; those who will read the answer do not.
    assert_eq!(
        question.asker.visible_channels,
        channels(&[GENERAL, LEADERSHIP])
    );
    assert_eq!(question.audience.mode, DeliveryMode::PublicChannel);
    assert_eq!(question.audience.readable_channels, channels(&[GENERAL]));
}

#[tokio::test]
async fn a_direct_message_is_answered_for_its_author() {
    let answers = Answers::saying("here you go");
    let desk = desk(&answers).await;
    desk.dm(ALICE, "what is new?");
    let reply = desk.only().await;
    assert_eq!(reply.channel_id, desk.wire.direct_channel(ALICE));
    let audience = answers.seen.get().remove(0).audience;
    assert_eq!(
        audience,
        Audience::private(person(ALICE), channels(&[GENERAL, LEADERSHIP]))
    );
}

#[tokio::test]
async fn ask_answers_where_it_was_used() {
    let answers = Answers::saying("here you go");
    let desk = desk(&answers).await;
    desk.command(ALICE, "ask", &[("question", "what is new?")]);
    let reply = desk.wire.nth(1).await;
    assert_eq!((reply.via, reply.ephemeral), (Via::FollowUp, false));
    desk.command_in_dm(ALICE, "ask", &[("question", "and here?")]);
    desk.wire.nth(2).await;

    let seen = answers.seen.get();
    assert_eq!(seen[0].audience.readable_channels, channels(&[GENERAL]));
    assert_eq!(seen[1].audience.mode, DeliveryMode::DirectMessage);
}

/// A thread is no channel to whoever works out the audience. Until it is, an answer there rests on
/// nothing that is archived.
#[tokio::test]
async fn a_question_in_a_thread_has_an_empty_audience() {
    const THREAD: i64 = 150;
    let answers = Answers::saying("here you go");
    let desk = desk(&answers).await;
    let mut created = thread(THREAD, GENERAL, 11);
    created["guild_id"] = json!(GUILD.to_string());
    desk.wire.dispatch("THREAD_CREATE", created);
    let text = format!("<@{BOT_ID}> what is new?");
    desk.wire.channel_message(GUILD, THREAD, ALICE, &text);
    let reply = desk.only().await;
    assert_eq!(reply.channel_id, THREAD);
    let audience = answers.seen.get().remove(0).audience;
    assert_eq!(audience.members, BTreeSet::new());
    assert_eq!(audience.readable_channels, Channels::new());
}

/// Taken for a direct message, its answer would hold what only the asker may read.
#[tokio::test]
async fn a_command_from_a_server_without_a_channel_is_refused_in_private() {
    let answers = Answers::saying("here you go");
    let desk = desk(&answers).await;
    let data = command_data("ask", &[("question", "what is new?")]);
    desk.wire.command_without_channel(ALICE, GUILD, data);
    let refusal = desk.only().await;
    assert!(refusal.ephemeral);
    assert!(answers.asked().is_empty());
}

#[tokio::test]
async fn a_channel_named_in_a_dm_reaches_the_answer_as_a_link() {
    let answers = Answers::saying("ok");
    let desk = desk(&answers).await;
    desk.dm(ALICE, "what did they say in #general?");
    desk.only().await;
    assert_eq!(answers.asked(), ["what did they say in <#100>?"]);
}

#[tokio::test]
async fn a_mention_without_words_is_told_what_the_bot_can_do() {
    let answers = Answers::saying("ok");
    let capabilities = Capabilities::default();
    let features = Features {
        capabilities: capabilities.clone(),
        ..Features::default()
    };
    let desk = Desk::start(&answers, |asks| asks, |_| features).await;
    desk.mention(ALICE, "  ");
    let described = desk.wire.nth(1).await;
    assert_eq!(described.via, Via::Reply);
    let whole = capabilities.describe(Language::English, false);
    assert!(whole.starts_with(described.content.trim()), "{described:?}");
    assert!(answers.asked().is_empty());
}

// --- what only the asker is told ----------------------------------------------------------

struct InLeadership;

#[async_trait]
impl WithheldEvidenceProbe for InLeadership {
    async fn withheld_channels(
        &self,
        _: &Viewer,
        _: &Audience,
        _: &str,
    ) -> anyhow::Result<Channels> {
        Ok(channels(&[LEADERSHIP]))
    }
}

async fn withholding() -> Desk {
    let asks = |asks: cyberfriend_core::app::ask::AskService| {
        asks.with_withheld_probe(Arc::new(InLeadership))
    };
    Desk::start(&Answers::saying("ok"), asks, |_| Features::default()).await
}

/// In the channel, "there is more you cannot see" would disclose that it exists.
#[tokio::test]
async fn what_was_left_out_is_mentioned_to_the_asker_alone() {
    let desk = withholding().await;
    desk.mention(ALICE, "what is new?");
    let notice = desk.wire.nth(2).await;
    assert_eq!(notice.via, Via::Dm);
    assert_eq!(notice.channel_id, desk.wire.direct_channel(ALICE));
    assert!(notice.content.contains("#general"));
    assert_eq!(desk.wire.sent()[0].content, "ok");

    desk.command(ALICE, "ask", &[("question", "what is new?")]);
    assert_eq!(desk.wire.nth(4).await.via, Via::Dm);
}

#[tokio::test]
async fn a_notice_that_cannot_be_delivered_is_not_given_in_the_channel() {
    let desk = withholding().await;
    let dm = desk.wire.direct_channel(ALICE);
    let path = format!("/channels/{dm}/messages");
    desk.wire.fail_next("POST", &path, 403);
    desk.mention(ALICE, "what is new?");
    assert_eq!(desk.only().await.content, "ok");
}

#[tokio::test]
async fn a_spent_allowance_is_said_to_the_asker() {
    let one_an_hour = RateLimiter::new(1, Duration::from_secs(3600));
    let desk = Desk::limited(&Answers::saying("ok"), one_an_hour).await;
    let refused = question_limit_reply(Duration::from_secs(3599));
    desk.mention(ALICE, "one");
    desk.wire.nth(1).await;
    desk.mention(ALICE, "two");
    assert_eq!(desk.wire.nth(2).await.content, refused);

    // The question was going to be answered publicly; that it was not is said privately.
    desk.command(ALICE, "ask", &[("question", "three")]);
    let reply = desk.wire.nth(3).await;
    assert_eq!(reply.content, refused);
    assert!(reply.ephemeral);
}

// --- slow answers and failures -----------------------------------------------------------------

/// Answers once it is let go.
fn held_back() -> (Arc<Answers>, Arc<Notify>) {
    let release = Arc::new(Notify::new());
    let waiting = release.clone();
    let answers = Answers::with(move |_| {
        let waiting = waiting.clone();
        async move {
            waiting.notified().await;
            Ok(Answer::new("at last"))
        }
    });
    (answers, release)
}

async fn until_asked(answers: &Answers) {
    until(|| (!answers.asked().is_empty()).then_some(())).await;
}

#[tokio::test]
async fn a_slow_answer_shows_a_note_and_then_replaces_it() {
    let (answers, release) = held_back();
    let desk = desk(&answers).await;
    desk.mention(ALICE, "quanto vale o meu portfólio hoje?");
    until_asked(&answers).await;
    desk.settle().await;
    assert!(desk.wire.sent().is_empty());

    pass(PROGRESS_AFTER).await;
    let note = desk.wire.nth(1).await;
    assert_eq!(note.content, progress_note(Language::Portuguese));

    release.notify_one();
    assert_eq!(desk.wire.nth(2).await.content, "at last");
    // Before the answer, so that question and answer are what remains.
    assert_eq!(desk.wire.deleted(), [note.message_id]);
}

#[tokio::test]
async fn a_note_that_cannot_be_sent_costs_nobody_the_answer() {
    capture_logs();
    let (answers, release) = held_back();
    let desk = desk(&answers).await;
    desk.mention(ALICE, "what is new?");
    until_asked(&answers).await;
    let path = format!("/channels/{GENERAL}/messages");
    desk.wire.fail_next("POST", &path, 403);
    pass(PROGRESS_AFTER).await;
    desk.settle().await;
    release.notify_one();
    assert_eq!(desk.only().await.content, "at last");
    assert!(logged().contains("answer.progress_note_not_sent"));
}

#[tokio::test]
async fn a_question_that_fails_ends_nothing_else() {
    capture_logs();
    let answers = Answers::with(|question| async move {
        match question.text.as_str() {
            "fail" => anyhow::bail!("the password of the database is hunter2"),
            "panic" => panic!("on purpose"),
            _ => Ok(Answer::new("ok")),
        }
    });
    let desk = desk(&answers).await;
    for text in ["fail", "panic"] {
        desk.mention(ALICE, text);
        desk.command(ALICE, "ask", &[("question", text)]);
    }
    until(|| (answers.asked().len() == 4).then_some(())).await;
    // The askers are told, and not why.
    desk.wire.nth(2).await;
    let told = desk.wire.sent();
    assert!(
        told.iter()
            .all(|sent| sent.content == failure_note(Language::English))
    );
    assert!(told.iter().any(|sent| sent.ephemeral));
    desk.dm(BOB, "still there?");
    assert_eq!(desk.wire.nth(3).await.content, "ok");
    let log = logged();
    assert!(log.contains("discord.message_failed"));
    assert!(log.contains("discord.command_failed"));
}

// --- voice ----------------------------------------------------------------------------------------

/// A voice message by Alice, with a mention only in a server, where one cannot be spoken.
fn voice_note(desk: &Desk, channel_id: i64, in_server: bool) {
    let text = if in_server {
        format!("<@{BOT_ID}>")
    } else {
        String::new()
    };
    let author = user(ALICE, "alice");
    let mut said = message(desk.wire.new_id(), channel_id, &author, &text);
    if in_server {
        said["guild_id"] = json!(GUILD.to_string());
        said["mentions"] = json!([user(BOT_ID, "cyberfriend")]);
    }
    said["flags"] = json!(1 << 13);
    said["attachments"] = json!([{"id": "5", "filename": "voice-message.ogg", "size": 100,
        "url": "https://cdn.discordapp.com/a.ogg", "proxy_url": "https://cdn.discordapp.com/a.ogg",
        "content_type": "audio/ogg", "duration_secs": 2.0, "waveform": "AA=="}]);
    desk.wire.dispatch("MESSAGE_CREATE", said);
}

#[tokio::test]
async fn a_voice_note_is_only_heard_in_direct_messages() {
    let answers = Answers::saying("ok");
    let desk = desk(&answers).await;
    voice_note(&desk, GENERAL, true);
    let described = desk.wire.nth(1).await.content;
    let refused = |language| {
        use cyberfriend_core::app::voice::{VoiceRefusal, voice_reply};
        voice_reply(VoiceRefusal::Disabled, language, 0)
    };
    assert_ne!(described, refused(Language::English));

    // Nothing hears it there either where voice is off.
    voice_note(&desk, desk.wire.direct_channel(ALICE), false);
    let reply = desk.wire.nth(desk.wire.sent().len() + 1).await;
    assert_eq!(reply.content, refused(Language::Unknown));
    assert!(answers.asked().is_empty());
}
