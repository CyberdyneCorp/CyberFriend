//! Findings of earlier audits, each reproduced. The Discord half belongs to the Discord adapter.
use std::collections::BTreeSet;

use chrono::{TimeZone, Utc};
use cyberfriend_core::{
    app::{
        disclosure::{SUPPRESSED_ANSWER, ScopedAnswer, enforce_audience},
        windowing::WindowBuilder,
    },
    domain::{
        audience::{Audience, DeliveryMode},
        identity::{ChannelRef, Channels, PersonRef, Viewer},
        messages::Message,
    },
    ports::answers::{Answer, Citation},
};

const GENERAL: i64 = 1;
const PRIVATE: i64 = 2;

fn channel(id: i64) -> ChannelRef {
    ChannelRef::new("discord", id)
}

fn answer(text: &str, cited: &[i64]) -> Answer {
    let cite = |id: &i64| {
        Citation::corpus(
            channel(*id),
            1,
            "someone",
            "excerpt",
            "https://discord.com/1",
        )
    };
    Answer {
        citations: cited.iter().map(cite).collect(),
        ..Answer::new(text)
    }
}

/// `answer` as delivered in #general to a room that reads only #general.
fn in_public(answer: Answer, asker_reads: &[i64]) -> ScopedAnswer {
    let asker = PersonRef::new("discord", 10);
    let audience = Audience {
        mode: DeliveryMode::PublicChannel,
        members: BTreeSet::from([asker.clone()]),
        readable_channels: Channels::from([channel(GENERAL)]),
        destination: Some(channel(GENERAL)),
    };
    let viewer = Viewer {
        person: asker,
        visible_channels: asker_reads.iter().copied().map(channel).collect(),
    };
    enforce_audience(answer, &audience, &viewer, &Channels::new())
}

/// The text was written from the dropped source too, so filtering citations is not enough.
#[test]
fn answer_text_is_suppressed_when_evidence_is_dropped() {
    let text = "The acquisition price discussed in leadership was 40m.";
    let scoped = in_public(answer(text, &[GENERAL, PRIVATE]), &[GENERAL, PRIVATE]);
    assert_eq!(scoped.answer.text, SUPPRESSED_ANSWER);
    assert!(!scoped.answer.text.contains("40m"));
    assert_eq!(scoped.answer.citations, []);
}

#[test]
fn clean_answer_passes_through_untouched() {
    let clean = answer("all good", &[GENERAL]);
    let scoped = in_public(clean.clone(), &[GENERAL]);
    assert_eq!(scoped.answer.text, "all good");
    assert_eq!(scoped.answer.citations, clean.citations);
}

#[test]
fn suppression_still_notifies_the_asker_privately() {
    let scoped = in_public(answer("secret detail", &[PRIVATE]), &[GENERAL, PRIVATE]);
    assert!(scoped.should_notify_asker());
    assert!(scoped.answer.withheld_channels.is_empty());
}

/// The window text is embedded; a raw account id is noise there and shows up in excerpts.
#[test]
fn window_text_uses_a_name_not_an_account_id() {
    let author = PersonRef::new("discord", 713763086305329162);
    let at = Utc.with_ymd_and_hms(2026, 9, 15, 0, 0, 0).unwrap();
    let message = Message {
        author_display: "leonardomoreira".into(),
        ..Message::new(
            1,
            channel(GENERAL),
            author,
            "the espresso machine is broken",
            at,
        )
    };
    let windows = WindowBuilder::default().build(&channel(GENERAL), &[message]);
    assert!(windows[0].text.contains("leonardomoreira:"));
    assert!(!windows[0].text.contains("713763086305329162"));
}
