//! Private threads are never indexed, and citations are readable.
use cyberfriend_adapters::discord::{
    model::{ChatMessage, Place},
    rendering::{clip, render_answer},
    source::{channel_of, is_ingestable, to_message},
};
use cyberfriend_core::{
    app::disclosure::ScopedAnswer,
    domain::identity::Channels,
    ports::answers::{Answer, Citation},
    pytext,
};

use crate::ingesting::{assembled, posted};
use crate::support::{GENERAL, channel, now};

const THREAD: i64 = 555;
const PUBLIC_THREAD: u8 = 11;
const PRIVATE_THREAD: u8 = 12;

fn thread(kind: u8) -> Place {
    Place {
        id: THREAD,
        kind: Some(kind),
        thread_of: Some(GENERAL),
    }
}

fn said_in(place: Place) -> ChatMessage {
    posted(1, 1, "the acquisition price is 40m", place, now())
}

#[test]
fn public_thread_is_indexed_under_its_parent() {
    let filed = channel_of(&thread(PUBLIC_THREAD));
    assert_eq!(filed, (Some(channel(GENERAL)), Some(THREAD)));
}

/// Its members are fewer than the parent's readers. Filed under the parent, a private conversation
/// would be retrievable by everybody who can read that.
#[test]
fn private_thread_is_not_indexed_at_all() {
    let message = said_in(thread(PRIVATE_THREAD));
    assert_eq!(channel_of(&message.place).0, None);
    assert!(to_message(&message).is_none());
    assert!(!is_ingestable(&message));
    assert!(is_ingestable(&said_in(Place::channel(GENERAL))));
}

#[test]
fn private_thread_detected_by_type_id() {
    assert_eq!(channel_of(&thread(12)).0, None);
}

/// A thread the guild has not told us about is filed under itself and never under a parent, so it is
/// outside every scope. That costs one thread that is not indexed; a wrong guess would leak it.
#[tokio::test]
async fn undeterminable_privacy_is_treated_as_private() {
    let message = to_message(&said_in(Place::unknown(THREAD))).unwrap();
    assert_eq!(message.channel, channel(THREAD));
    let service = assembled(&[]).service;
    assert!(!service.capture(&message).await.unwrap());
}

#[test]
fn ordinary_channel_is_unaffected() {
    let filed = channel_of(&Place::channel(GENERAL));
    assert_eq!(filed, (Some(channel(GENERAL)), None));
}

fn rendered(author: &str) -> String {
    let url = "https://discord.com/channels/1/2/3";
    let excerpt = "the espresso machine is broken";
    let citation = Citation::corpus(channel(1), 1, author, excerpt, url);
    let answer = Answer {
        citations: vec![citation],
        ..Answer::new("Thursday.")
    };
    render_answer(&ScopedAnswer {
        answer,
        withheld_from_audience: Channels::default(),
        notice: String::new(),
    })
}

/// `[](url)` shows as a bare address. A window spans several people, so a label has to work without
/// an author.
#[test]
fn a_citation_never_renders_an_empty_link_label() {
    let shown = rendered("");
    assert!(!shown.contains("[]"), "{shown}");
    assert!(shown.contains("jump to message"), "{shown}");
}

#[test]
fn a_known_author_is_used_as_the_label() {
    let shown = rendered("leonardoaraujos");
    assert!(shown.contains("[leonardoaraujos]"), "{shown}");
}

/// Ending in the middle of a word reads as a fault, and makes the reader doubt the source.
#[test]
fn a_citation_excerpt_is_cut_at_a_word_boundary() {
    let text = "the espresso machine in the kitchen is scheduled to be repaired";
    let clipped = clip(text, 40);
    let kept = clipped.strip_suffix('…').expect("not marked as cut");
    assert!(!clipped.contains("schedu…"), "{clipped}");
    let words: Vec<_> = text.split(' ').collect();
    assert!(
        kept.split_whitespace().all(|word| words.contains(&word)),
        "{clipped}"
    );
}

#[test]
fn a_short_excerpt_is_left_alone() {
    assert_eq!(clip("broken", 40), "broken");
}

/// There is no boundary to cut at, and nothing would be worse.
#[test]
fn a_single_long_token_is_still_clipped() {
    let clipped = clip(&"x".repeat(200), 40);
    assert!(pytext::len(&clipped) <= 41, "{clipped}");
    assert!(clipped.ends_with('…'));
}
