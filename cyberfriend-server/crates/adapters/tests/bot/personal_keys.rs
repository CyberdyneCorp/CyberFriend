//! A person's CyberWealth key: taken in a direct message, never shown back, and warned about anywhere
//! else.
use std::sync::Arc;

use cyberfriend_adapters::discord::bot::Features;
use cyberfriend_core::{
    app::{
        conversation::{ConversationSummariser, Conversations, MemoryPolicy},
        personal_keys::PersonalKeys,
    },
    testing::{memory_store::FakeMemoryStore, reasoning::RecordingModel},
};
use serde_json::json;

use crate::{
    discord::{capture_logs, logged},
    support::{ALICE, Answers, Desk, GENERAL, GUILD, Keys, desk},
    wire::{Sent, Via},
};

const KEY: &str = "cwk_live_ABCDEFGHJK_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_Zq9";
/// The key's secret but for its last four characters.
const SECRET: &str = "a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4";
const LAST4: &str = "_Zq9";

struct Keyed {
    desk: Desk,
    keys: Arc<Keys>,
    answers: Arc<Answers>,
}

async fn keyed() -> Keyed {
    capture_logs();
    let keys = Arc::new(Keys::default());
    let answers = Answers::saying("ok");
    let held = Arc::new(PersonalKeys::new(keys.clone()));
    let memory = Arc::new(FakeMemoryStore::default());
    let model = Arc::new(RecordingModel::default());
    let summariser = ConversationSummariser::new(memory.clone(), model, MemoryPolicy::default());
    let conversations = Conversations::new(memory, summariser, None).unwrap();
    let desk = Desk::start(
        &answers,
        |asks| asks.with_conversations(Arc::new(conversations)),
        |_| Features {
            keys: Some(held),
            ..Features::default()
        },
    )
    .await;
    Keyed {
        desk,
        keys,
        answers,
    }
}

impl Keyed {
    /// Neither the model nor the log nor anything that was sent holds the key.
    fn assert_the_key_stays_secret(&self) {
        assert!(self.answers.asked().is_empty());
        for message in self.desk.wire.sent() {
            assert!(!message.payload.to_string().contains(SECRET));
        }
        assert!(!logged().contains(SECRET));
    }

    fn assert_nothing_stored(&self) {
        assert!(self.keys.0.lock().is_empty());
    }

    fn assert_warned_in_private(&self, warning: &Sent) {
        assert_eq!(warning.via, Via::Dm);
        assert_eq!(warning.channel_id, self.desk.wire.direct_channel(ALICE));
        assert!(warning.content.contains("#general"), "{warning:?}");
    }
}

#[tokio::test]
async fn a_key_sent_in_a_dm_is_stored_and_answered_by_its_last_four() {
    let k = keyed().await;
    k.desk
        .dm(ALICE, &format!("minha chave do cyberwealth é {KEY}"));
    let reply = k.desk.only().await;
    assert_eq!(k.keys.of(ALICE), [KEY]);
    assert!(reply.content.contains(LAST4) && reply.content.contains("chave"));
    k.assert_the_key_stays_secret();
}

#[tokio::test]
async fn a_key_in_a_dm_without_a_secrets_key_is_refused_and_never_asked() {
    let answers = Answers::saying("ok");
    let desk = desk(&answers).await;
    desk.dm(ALICE, &format!("my key {KEY}"));
    let reply = desk.only().await;
    assert!(answers.asked().is_empty());
    assert!(reply.content.contains("nothing was saved"));
    assert!(!reply.content.contains(KEY));
}

/// Whether or not the bot was mentioned: the key is in front of the channel.
#[tokio::test]
async fn a_key_in_a_channel_is_not_stored_or_answered_and_its_author_is_warned() {
    for text in [format!("here: {KEY}"), format!("<@900001> here: {KEY}")] {
        let k = keyed().await;
        k.desk.write(ALICE, &text);
        let warning = k.desk.only().await;
        k.assert_warned_in_private(&warning);
        k.assert_nothing_stored();
        k.assert_the_key_stays_secret();
    }
}

/// A key does not have to be there from the start.
#[tokio::test]
async fn a_message_edited_into_a_key_warns_its_author_once() {
    let k = keyed().await;
    let id = k.desk.write(ALICE, "nothing yet");
    let edited = |content: &str| {
        let author = crate::wire::user(ALICE, "alice");
        let mut message = crate::wire::message(id, GENERAL, &author, content);
        message["guild_id"] = json!(GUILD.to_string());
        message["edited_timestamp"] = json!("2024-01-01T00:01:00+00:00");
        k.desk.wire.dispatch("MESSAGE_UPDATE", message);
    };
    edited(&format!("here: {KEY}"));
    let warning = k.desk.only().await;
    k.assert_warned_in_private(&warning);
    // It still holds the key somebody was warned about.
    edited(&format!("here it is: {KEY}"));
    k.desk.only().await;
    k.assert_nothing_stored();
    k.assert_the_key_stays_secret();
}

/// The warning has nowhere else to go.
#[tokio::test]
async fn a_warning_that_cannot_be_delivered_is_not_given_in_the_channel() {
    let k = keyed().await;
    let dm = k.desk.wire.direct_channel(ALICE);
    k.desk
        .wire
        .fail_next("POST", &format!("/channels/{dm}/messages"), 403);
    k.desk.write(ALICE, &format!("here: {KEY}"));
    k.desk.settle().await;
    assert!(k.desk.wire.sent().is_empty());
    k.assert_the_key_stays_secret();
}

#[tokio::test]
async fn connect_in_a_dm_stores_the_key_privately() {
    let k = keyed().await;
    k.desk.command_in_dm(ALICE, "connect", &[("key", KEY)]);
    let reply = k.desk.only().await;
    assert_eq!(k.keys.of(ALICE), [KEY]);
    assert_eq!(k.desk.deferrals(), [true]);
    assert!(reply.ephemeral && reply.content.contains(LAST4));
    k.assert_the_key_stays_secret();
}

#[tokio::test]
async fn a_key_given_to_ask_in_the_server_is_refused_privately_and_never_asked() {
    let k = keyed().await;
    let question = format!("is {KEY} ok?");
    k.desk.command(ALICE, "ask", &[("question", &question)]);
    let reply = k.desk.only().await;
    // From the start: "thinking…" already shows the line that was typed.
    assert_eq!(k.desk.deferrals(), [true]);
    assert!(reply.ephemeral && reply.content.contains("direct message"));
    k.assert_nothing_stored();
    k.assert_the_key_stays_secret();
}

#[tokio::test]
async fn forget_deletes_the_key_everywhere_or_in_the_dm() {
    for (scope, in_server, deleted) in [
        ("everywhere", true, true),
        ("here", false, true),
        ("here", true, false),
    ] {
        let k = keyed().await;
        let theirs = (crate::discord::person(ALICE), "cyberwealth".to_owned());
        k.keys.0.lock().insert(theirs, KEY.to_owned());
        if in_server {
            k.desk.command(ALICE, "forget", &[("scope", scope)]);
        } else {
            k.desk.command_in_dm(ALICE, "forget", &[("scope", scope)]);
        }
        let note = k.desk.only().await;
        let case = format!("{scope}, in the server: {in_server}");
        assert!(note.ephemeral, "{case}");
        assert_eq!(k.keys.of(ALICE).is_empty(), deleted, "{case}");
        let said = note.content.contains("CyberWealth key was deleted");
        assert_eq!(said, deleted, "{case}");
    }
}
