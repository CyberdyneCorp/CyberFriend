//! The reply to an erasure: counts, traces scheduled for deletion, and what happens from now on for
//! each choice. The typed confirmation is in `interactions`.
use chrono::{TimeZone as _, Utc};
use cyberfriend_adapters::discord::{
    privacy::{ErasureChoiceView, confirm_word, erasure_reply},
    ui::View as _,
    views::call,
};
use cyberfriend_core::{
    app::language::Language::{English, Portuguese},
    ports::privacy::{ErasureCounts, ErasureMode, ErasureRequest, ErasureStep},
};

use crate::support::person;

/// An erasure that has finished.
pub fn done(mode: ErasureMode) -> ErasureRequest {
    ErasureRequest {
        id: 1,
        person_id: 7,
        person: person(42),
        mode,
        step: ErasureStep::Complete,
        requested_at: Utc.with_ymd_and_hms(2026, 9, 25, 12, 0, 0).unwrap(),
        counts: ErasureCounts {
            messages: 12,
            media: 3,
            facts: 4,
            memory: 10,
            tasks: 1,
            alerts: 2,
            suggestions: 5,
            tokens: 1,
            keys: 1,
            voice_seconds: 90,
            traces: 6,
        },
    }
}

#[test]
fn the_reply_gives_counts_and_says_traces_are_scheduled() {
    let reply = erasure_reply(&done(ErasureMode::Erase), English, true);
    for part in [
        "Messages in channels you can read: 12, and any of yours in other channels",
        "Attachments on them: 3",
        "Personal details: 4",
        "Remembered questions, answers and summaries: 10",
        "Scheduled questions: 1",
        "Alerts: 2",
        "Suggestions: 5",
        "Access tokens: 1",
        "Connected app keys: 1",
        "anonymous monthly total",
        "scheduled for deletion from the trace store: at least 6.",
    ] {
        assert!(reply.contains(part), "{part:?} is not in {reply}");
    }
}

#[test]
fn staying_says_new_messages_are_archived() {
    let reply = erasure_reply(&done(ErasureMode::Erase), English, true);
    assert!(reply.contains("New messages are archived as usual"));
    assert!(!reply.contains("stopped archiving"));
}

#[test]
fn leaving_says_archiving_stopped() {
    let reply = erasure_reply(&done(ErasureMode::EraseAndOptOut), English, true);
    assert!(reply.contains("stopped archiving your messages"));
    assert!(!reply.contains("archived as usual"));
}

#[test]
fn the_reply_and_the_word_are_in_portuguese_for_a_portuguese_caller() {
    let reply = erasure_reply(&done(ErasureMode::Erase), Portuguese, true);
    assert!(reply.starts_with("Pronto. Eu apaguei:"));
    assert!(reply.contains("agendadas para exclusão"));
    assert_eq!(
        (&*confirm_word(Portuguese), &*confirm_word(English)),
        ("APAGAR", "DELETE")
    );
}

/// Erasing never lifts an admin's opt-out, so the reply must not promise that new messages are
/// archived.
#[test]
fn a_person_already_opted_out_is_told_they_stay_out() {
    let reply = |language| erasure_reply(&done(ErasureMode::Erase), language, false);
    assert!(reply(English).contains("You stay opted out"));
    assert!(!reply(English).contains("archived as usual"));
    assert!(reply(Portuguese).contains("Você continua fora"));
}

#[test]
fn a_person_already_opted_out_gets_one_button() {
    let labels = |archiving| {
        let erase = call(|_| async { panic!("not pressed") });
        let view = ErasureChoiceView::new(1, English, erase, archiving);
        view.buttons()
            .into_iter()
            .map(|button| button.label)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        labels(true),
        [
            "Delete everything",
            "Delete everything and stop archiving me"
        ]
    );
    assert_eq!(labels(false), ["Delete everything"]);
}
