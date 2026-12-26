//! The cost filter: which messages reach the extractor at all.
//!
//! Two failure modes pull in opposite directions. Letting everything through turns extraction into
//! a standing bill proportional to traffic; letting too little through means obligations are never
//! seen, and nothing in the system reports that they were skipped.
use cyberfriend_core::{
    app::asks::{
        candidates::CandidateFilter,
        model::{AddresseeSignal, AskCandidate},
    },
    domain::messages::Message,
    ports::store::ExtractionContext,
    testing::builders::{alice, bob, bot, dm_channel, mentioning, message, reply, t0},
};

fn candidates(filter: &CandidateFilter, messages: &[Message]) -> Vec<AskCandidate> {
    filter.candidates(messages, &ExtractionContext::default())
}

fn signals(messages: &[Message]) -> Vec<AddresseeSignal> {
    let found = candidates(&CandidateFilter::default(), messages);
    found.iter().map(|candidate| candidate.signal).collect()
}

#[test]
fn a_mention_makes_a_message_a_candidate() {
    let source = mentioning(1, alice(), "can you look at this?", [bob()]);
    assert_eq!(signals(&[source]), [AddresseeSignal::Mention]);
}

#[test]
fn a_reply_makes_a_message_a_candidate() {
    let parent = message(1, bob(), "migration is merged");
    let source = reply(2, alice(), "re-run it on staging please", 1);
    let found = candidates(&CandidateFilter::default(), &[parent.clone(), source]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].signal, AddresseeSignal::Reply);
    assert_eq!(found[0].reply_parent, Some(parent));
}

#[test]
fn a_direct_message_to_the_bot_is_a_candidate() {
    let filter = CandidateFilter {
        dm_channels: [dm_channel()].into(),
        ..CandidateFilter::default()
    };
    let source = Message {
        channel: dm_channel(),
        ..message(1, alice(), "remind me about the deploy steps")
    };
    let found = candidates(&filter, &[source]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].signal, AddresseeSignal::BotDm);
}

/// The majority case: an obligation nobody was tagged in.
#[test]
fn second_person_address_is_a_candidate_without_a_mention() {
    let source = message(1, alice(), "could you rerun the sync");
    assert_eq!(signals(&[source]), [AddresseeSignal::SecondPerson]);
}

#[test]
fn group_address_is_a_candidate() {
    let content = "can someone on the platform team take the nightly build";
    assert_eq!(
        signals(&[message(1, alice(), content)]),
        [AddresseeSignal::SecondPerson]
    );
}

/// A promise is addressed to the person making it.
#[test]
fn a_commitment_with_no_addressee_signal_is_still_a_candidate() {
    let source = message(1, alice(), "i'll push the fix tonight");
    assert_eq!(signals(&[source]), [AddresseeSignal::FirstPerson]);
}

/// The cost control. Most traffic must not reach the model.
#[test]
fn ordinary_conversation_is_not_a_candidate() {
    let chatter = [
        message(1, alice(), "the nightly build finished at 3am"),
        message(2, bob(), "postgres 17 landed in the image"),
        message(3, alice(), "nice"),
    ];
    assert_eq!(signals(&chatter), []);
}

/// Our own answers quote the corpus; extracting from them feeds it itself.
#[test]
fn bot_messages_are_never_candidates() {
    let filter = CandidateFilter {
        bots: [bot()].into(),
        ..CandidateFilter::default()
    };
    let source = message(1, bot(), "can you confirm you want me to do that?");
    assert_eq!(candidates(&filter, &[source]), []);
}

/// Platform ceremony arrives with an empty body and asks nothing.
#[test]
fn joins_and_system_notices_are_not_candidates() {
    assert_eq!(signals(&[message(1, alice(), "   ")]), []);
}

#[test]
fn deleted_messages_are_not_candidates() {
    let source = Message {
        deleted_at: Some(t0()),
        ..message(1, alice(), "can you look at this")
    };
    assert_eq!(signals(&[source]), []);
}

#[test]
fn context_is_bounded_and_ordered() {
    let mut messages: Vec<_> = (1..9)
        .map(|id| message(id, bob(), &format!("line {id}")))
        .collect();
    messages.push(message(9, alice(), "can you take this one"));
    let shown = |context_messages| {
        let filter = CandidateFilter {
            context_messages,
            ..CandidateFilter::default()
        };
        let found = candidates(&filter, &messages);
        assert_eq!(found.len(), 1);
        let context = found[0].context.iter();
        context.map(|m| m.platform_message_id).collect::<Vec<_>>()
    };
    assert_eq!(shown(3), [6, 7, 8]);
    assert!(shown(0).is_empty());
}

#[test]
fn a_reply_parent_outside_the_window_is_still_attached() {
    let parent = message(1, bob(), "the cluster has no terraform");
    let around = ExtractionContext {
        parents: [(1, parent.clone())].into(),
        ..ExtractionContext::default()
    };
    let source = reply(2, alice(), "can you write it", 1);
    let found = CandidateFilter::default().candidates(&[source], &around);
    assert_eq!(found[0].reply_parent, Some(parent));
}
