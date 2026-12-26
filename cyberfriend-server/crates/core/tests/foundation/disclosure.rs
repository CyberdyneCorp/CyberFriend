//! The last guard before an answer reaches Discord.
use std::collections::BTreeSet;

use cyberfriend_core::{
    app::disclosure::{SUPPRESSED_ANSWER, ScopedAnswer, enforce_audience},
    domain::{
        audience::{Audience, DeliveryMode},
        identity::{ChannelRef, Channels, PersonRef, Viewer},
    },
    ports::answers::{Answer, Citation},
};

const GENERAL: i64 = 1;
const INFRA: i64 = 2;
const LEADERSHIP: i64 = 3;

fn channels(ids: &[i64]) -> Channels {
    ids.iter()
        .map(|id| ChannelRef::new("discord", *id))
        .collect()
}

fn asker() -> PersonRef {
    PersonRef::new("discord", 10)
}

fn viewer(readable: &[i64]) -> Viewer {
    Viewer {
        person: asker(),
        visible_channels: channels(readable),
    }
}

fn answer(cited: &[i64]) -> Answer {
    let cite = |id: &i64| {
        let url = format!("https://discord.com/{id}");
        Citation::corpus(
            ChannelRef::new("discord", *id),
            *id,
            "someone",
            "excerpt",
            url,
        )
    };
    Answer {
        citations: cited.iter().map(cite).collect(),
        ..Answer::new("...")
    }
}

/// The answer as delivered in #general, to a room that may read only #general.
fn in_public(answer: Answer, asker_reads: &[i64]) -> ScopedAnswer {
    let audience = Audience {
        mode: DeliveryMode::PublicChannel,
        members: BTreeSet::from([asker()]),
        readable_channels: channels(&[GENERAL]),
        destination: Some(ChannelRef::new("discord", GENERAL)),
    };
    enforce_audience(answer, &audience, &viewer(asker_reads), &Channels::new())
}

/// Dropping the citation alone is not enough: `text` was synthesized from evidence that included
/// it, so trimming would ship a paraphrase of private content with its audit trail removed.
#[test]
fn out_of_audience_evidence_suppresses_the_whole_answer() {
    let scoped = in_public(answer(&[GENERAL, LEADERSHIP]), &[GENERAL, LEADERSHIP]);
    assert!(scoped.answer.source_channels().is_empty());
    assert_eq!(scoped.answer.text, SUPPRESSED_ANSWER);
}

#[test]
fn asker_is_notified_about_evidence_they_could_have_seen() {
    let scoped = in_public(answer(&[GENERAL, LEADERSHIP]), &[GENERAL, LEADERSHIP]);
    assert!(scoped.should_notify_asker());
    assert_eq!(scoped.withheld_from_audience, channels(&[LEADERSHIP]));
}

/// A notice about content the asker cannot read is itself a disclosure.
#[test]
fn asker_is_not_told_about_evidence_they_also_cannot_see() {
    let scoped = in_public(answer(&[GENERAL, LEADERSHIP]), &[GENERAL]);
    assert!(!scoped.should_notify_asker());
}

#[test]
fn public_answer_never_signals_that_anything_was_withheld() {
    let scoped = in_public(answer(&[GENERAL, LEADERSHIP]), &[GENERAL, LEADERSHIP]);
    assert!(scoped.answer.withheld_channels.is_empty());
}

#[test]
fn nothing_withheld_means_no_notice() {
    let scoped = in_public(answer(&[GENERAL]), &[GENERAL]);
    assert!(!scoped.should_notify_asker());
    assert_eq!(scoped.answer, answer(&[GENERAL]));
}

/// The service may scope at source; this guard must not lose that signal.
#[test]
fn service_reported_withholding_is_carried_through() {
    let reported = Answer {
        withheld_channels: channels(&[INFRA]),
        ..answer(&[GENERAL])
    };
    let scoped = in_public(reported, &[GENERAL, INFRA]);
    assert_eq!(scoped.withheld_from_audience, channels(&[INFRA]));
}

/// The invariant from answer-disclosure, stated directly.
#[test]
fn public_evidence_is_a_subset_of_private_evidence() {
    let everything = [GENERAL, INFRA, LEADERSHIP];
    let alone = Audience::private(asker(), channels(&everything));
    let private = enforce_audience(
        answer(&everything),
        &alone,
        &viewer(&everything),
        &Channels::new(),
    );
    let public = in_public(answer(&everything), &everything);
    assert_eq!(private.answer.source_channels(), channels(&everything));
    assert!(
        public
            .answer
            .source_channels()
            .is_subset(&private.answer.source_channels())
    );
}

#[test]
fn answer_is_marked_partial_when_evidence_was_dropped() {
    let scoped = in_public(answer(&[GENERAL, LEADERSHIP]), &[GENERAL, LEADERSHIP]);
    assert!(scoped.answer.partial);
}
