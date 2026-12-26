//! Window rebuild: three defects of a trigger that could only fire once per message.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::domain::{
    identity::{ChannelRef, PersonRef},
    messages::Message,
};

use super::{
    ingest::Ingest,
    support::{TestDatabase, moment},
};

const CHANNEL: i64 = 4242;

fn channel() -> ChannelRef {
    ChannelRef::new("discord", CHANNEL)
}

fn after(minutes: i64) -> DateTime<Utc> {
    moment("2026-09-13T12:00:00Z") + TimeDelta::minutes(minutes)
}

fn message(id: i64, minutes: i64, content: &str) -> Message {
    let author = PersonRef::new("discord", 7);
    Message::new(id, channel(), author, content, after(minutes))
}

struct Corpus {
    db: TestDatabase,
    ingest: Ingest,
}

impl Corpus {
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        db.channel(CHANNEL).await;
        let ingest = Ingest::new(db.pool(), CHANNEL);
        Self { db, ingest }
    }

    async fn rebuild(&self) {
        self.ingest.rewindow(&channel(), after(0)).await;
    }

    async fn windows(&self) -> Vec<String> {
        self.db
            .values(
                "SELECT text FROM conversation_window WHERE deleted_at IS NULL ORDER BY starts_at",
            )
            .await
    }
}

/// Each tick once produced a single-message window, which defeats the reason windows are embedded
/// rather than messages.
#[tokio::test]
async fn consecutive_messages_merge_into_one_window() {
    let corpus = Corpus::new().await;
    for i in 1..6 {
        let part = message(i, i, &format!("part {i} of one conversation"));
        corpus.ingest.capture(&part).await;
        corpus.rebuild().await;
    }
    let windows = corpus.windows().await;
    assert_eq!(windows.len(), 1, "{windows:?}");
    for i in 1..6 {
        assert!(windows[0].contains(&format!("part {i}")), "{i}");
    }
}

/// An edited message was already windowed, so its window kept the pre-edit text for ever.
#[tokio::test]
async fn edited_message_re_forms_its_window() {
    let corpus = Corpus::new().await;
    let original = message(1, 0, "the prod db password is hunter2");
    corpus.ingest.capture(&original).await;
    corpus.rebuild().await;
    assert!(corpus.windows().await[0].contains("hunter2"));

    let edited = Message {
        content: "oops nevermind".into(),
        edited_at: Some(after(1)),
        ..original
    };
    corpus.ingest.capture(&edited).await;
    corpus.rebuild().await;
    let windows = corpus.windows().await;
    assert_eq!(windows.len(), 1, "re-formed, not removed");
    assert!(!windows[0].contains("hunter2"));
    assert!(windows[0].contains("oops nevermind"));
}

/// A delete landing before the window existed tombstoned nothing, and the rebuild then inserted a
/// live window carrying the text.
#[tokio::test]
async fn delete_during_rebuild_cannot_publish_retracted_text() {
    let corpus = Corpus::new().await;
    corpus.ingest.capture(&message(1, 0, "keep me")).await;
    let secret = message(2, 1, "the prod db password is hunter2");
    corpus.ingest.capture(&secret).await;
    corpus
        .ingest
        .delete(2, Utc::now(), &channel(), after(0))
        .await;
    corpus.rebuild().await;
    let windows = corpus.windows().await;
    assert!(windows.iter().all(|text| !text.contains("hunter2")));
    assert!(windows.iter().any(|text| text.contains("keep me")));
}

#[tokio::test]
async fn deleting_one_message_keeps_its_neighbours() {
    let corpus = Corpus::new().await;
    for (id, content) in [(1, "first"), (2, "secret"), (3, "third")] {
        corpus.ingest.capture(&message(id, id - 1, content)).await;
    }
    corpus.rebuild().await;
    corpus
        .ingest
        .delete(2, Utc::now(), &channel(), after(1))
        .await;
    corpus.rebuild().await;
    let windows = corpus.windows().await.join(" ");
    assert!(!windows.contains("secret"));
    assert!(windows.contains("first") && windows.contains("third"));
}

/// A second pass must change nothing, or the loop re-embeds for ever.
#[tokio::test]
async fn rebuild_converges() {
    let corpus = Corpus::new().await;
    for i in 1..4 {
        corpus.ingest.capture(&message(i, i, "hello")).await;
    }
    corpus.rebuild().await;
    let before = corpus.windows().await;
    assert!(!before.is_empty());
    corpus.rebuild().await;
    assert_eq!(corpus.windows().await, before);
}
