//! Open, answered, stale: from events, never from judgement.
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::asks::{
        model::{Addressee, Ask, AskKind, AskPolicy, AskStatus, ClosedBy},
        state::{
            ACKNOWLEDGING_REACTIONS, AskStateService, Reaction, Transition, is_acknowledging,
            next_state,
        },
    },
    domain::{identity::PersonRef, messages::Message},
    testing::{
        ask_store::FakeAskStore,
        builders::{ask, ask_of, bob, cara, message, reply, t0},
    },
};

const THREAD: Option<i64> = Some(7);

fn later() -> DateTime<Utc> {
    t0() + TimeDelta::minutes(5)
}

fn threaded_ask() -> Ask {
    Ask {
        thread_id: THREAD,
        ..ask(10)
    }
}

/// Said later, in the thread of [`threaded_ask`].
fn in_thread(author: PersonRef, content: &str) -> Message {
    Message {
        created_at: later(),
        thread_id: THREAD,
        ..message(11, author, content)
    }
}

/// The state later on, given these observations.
fn after(ask: &Ask, replies: &[Message], reactions: &[Reaction]) -> Transition {
    next_state(ask, replies, reactions, later(), &AskPolicy::default())
}

fn tick(person: PersonRef) -> Reaction {
    Reaction {
        person,
        emoji: "✅".into(),
        at: later(),
    }
}

#[test]
fn an_ask_with_no_response_stays_open() {
    assert_eq!(after(&ask(10), &[], &[]).status, AskStatus::Open);
}

#[test]
fn a_reply_in_thread_by_the_addressee_answers_it() {
    let transition = after(&threaded_ask(), &[in_thread(bob(), "done")], &[]);
    let answered = Transition {
        status: AskStatus::Answered,
        at: Some(later()),
        by: Some(ClosedBy::Reply),
    };
    assert_eq!(transition, answered);
}

#[test]
fn a_direct_reply_to_the_asking_message_answers_it() {
    let answer = Message {
        created_at: later(),
        ..reply(11, bob(), "on it", 10)
    };
    assert_eq!(after(&ask(10), &[answer], &[]).status, AskStatus::Answered);
}

#[test]
fn a_reply_from_somebody_else_does_not_answer_it() {
    let chatter = in_thread(cara(), "i saw that too");
    let transition = after(&threaded_ask(), &[chatter], &[]);
    assert_eq!(transition.status, AskStatus::Open);
}

/// People talk about other things in the same room.
#[test]
fn unrelated_channel_chatter_does_not_answer_it() {
    let elsewhere = Message {
        thread_id: None,
        ..in_thread(bob(), "lunch?")
    };
    // Neither when the ask is in a thread, nor when neither message is.
    for item in [threaded_ask(), ask(10)] {
        let transition = after(&item, std::slice::from_ref(&elsewhere), &[]);
        assert_eq!(transition.status, AskStatus::Open);
    }
}

#[test]
fn a_reply_before_the_ask_does_not_answer_it() {
    let item = Ask {
        asked_at: later(),
        ..threaded_ask()
    };
    let earlier = Message {
        created_at: t0(),
        ..in_thread(bob(), "morning")
    };
    assert_eq!(after(&item, &[earlier], &[]).status, AskStatus::Open);
}

#[test]
fn an_acknowledging_reaction_from_the_addressee_answers_it() {
    let transition = after(&ask(10), &[], &[tick(bob())]);
    assert_eq!(transition.status, AskStatus::Answered);
    assert_eq!(transition.by, Some(ClosedBy::Reaction));
}

#[test]
fn a_reaction_from_somebody_else_does_not_answer_it() {
    let transition = after(&ask(10), &[], &[tick(cara())]);
    assert_eq!(transition.status, AskStatus::Open);
}

/// It means somebody is looking, which is the opposite of finished.
#[test]
fn eyes_is_not_an_acknowledgement() {
    assert!(!is_acknowledging("👀"));
    assert!(is_acknowledging("✅"));
}

#[test]
fn ageing_marks_stale_and_never_closes() {
    let policy = AskPolicy::default();
    assert_eq!(policy.stale_after, TimeDelta::days(21));
    let at = |days| next_state(&ask(10), &[], &[], t0() + TimeDelta::days(days), &policy);
    assert_eq!(at(20).status, AskStatus::Open);
    assert_eq!(at(22).status, AskStatus::Stale);
    assert_eq!(at(22).by, None);
}

#[test]
fn a_stale_ask_is_still_outstanding() {
    let stale = Ask {
        status: AskStatus::Stale,
        ..ask(10)
    };
    assert!(stale.is_outstanding());
}

/// Nobody is on the hook, so nothing anybody does can answer it.
#[test]
fn an_unattributed_ask_ages_but_is_never_answered() {
    let answer = Message {
        created_at: later(),
        ..reply(11, bob(), "done", 10)
    };
    for addressee in [
        Addressee::group("the platform team"),
        Addressee::Unattributed,
    ] {
        let item = ask_of(10, AskKind::Request, addressee);
        let answers = std::slice::from_ref(&answer);
        assert_eq!(after(&item, answers, &[]).status, AskStatus::Open);
        let much_later = t0() + TimeDelta::days(22);
        let aged = next_state(&item, answers, &[], much_later, &AskPolicy::default());
        assert_eq!(aged.status, AskStatus::Stale);
    }
}

/// This must not become a general record of who reacted to what.
#[tokio::test]
async fn only_acknowledging_reactions_are_stored() {
    let store = Arc::new(FakeAskStore::default());
    let service = AskStateService::new(store.clone(), AskPolicy::default());
    for (emoji, kept) in [("👀", false), ("✅", true)] {
        let recorded = service.record_reaction(10, &bob(), emoji, later()).await;
        assert_eq!(recorded.unwrap(), kept, "{emoji}");
    }
    assert_eq!(store.reactions.lock().len(), 1);

    assert!(!service.remove_reaction(10, &bob(), "👀").await.unwrap());
    assert!(service.remove_reaction(10, &bob(), "✅").await.unwrap());
    assert_eq!(store.reactions.get(), []);
}

#[tokio::test]
async fn refresh_applies_transitions_through_the_store() {
    let store = Arc::new(FakeAskStore::holding([threaded_ask()]));
    store.messages.lock().insert(11, in_thread(bob(), "done"));

    let service = AskStateService::new(store.clone(), AskPolicy::default());
    let refreshed = service.refresh(later()).await.unwrap();

    assert_eq!(refreshed.answered_by_reply, 1);
    assert_eq!(store.all()[0].status, AskStatus::Answered);
}

/// A model call here would make state expensive, inconsistent between runs and unauditable, and an
/// ask that "looks resolved" is exactly the one somebody is still waiting on.
#[test]
fn state_transitions_consult_no_model() {
    let source = include_str!("../../src/app/asks/state.rs").to_lowercase();
    for banned in ["extractor", "completion", "prompt", "llm"] {
        assert!(!source.contains(banned), "{banned}");
    }
}

#[test]
fn the_acknowledging_set_is_explicit() {
    assert_eq!(ACKNOWLEDGING_REACTIONS.len(), 15);
    assert!(!ACKNOWLEDGING_REACTIONS.contains("👀"));
}
