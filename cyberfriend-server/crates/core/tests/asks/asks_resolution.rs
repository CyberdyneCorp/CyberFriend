//! Who an ask falls to.
//!
//! This is the likeliest source of wrong entries, so every path is tested on its own, including the
//! one that declines to answer. An ask recorded against the wrong person is worse than one recorded
//! against nobody: the first is a confident false obligation, the second is visibly incomplete.
use cyberfriend_core::{
    app::asks::{
        model::{Addressee, AskCandidate, AskKind, ExtractedAsk},
        resolution::{
            MENTIONED_GROUP, ObservedDirectory, PersonDirectory, StaticDirectory, normalise_name,
            resolve_addressee,
        },
    },
    domain::{identity::PersonRef, messages::Message},
    testing::builders::{alice, bob, candidate, cara, extracted, mentioning, message, reply},
};

fn directory() -> StaticDirectory {
    StaticDirectory::new([("alice", alice()), ("bob", bob()), ("cara", cara())])
}

fn resolve(source: Message, extracted: &ExtractedAsk) -> Addressee {
    resolve_addressee(&candidate(source), extracted, &directory())
}

/// Resolves a reply of Alice's to something Bob said.
fn resolve_reply(content: &str, extracted: &ExtractedAsk) -> Addressee {
    let candidate = AskCandidate {
        reply_parent: Some(message(1, bob(), "migration 0002 is merged")),
        ..candidate(reply(2, alice(), content, 1))
    };
    resolve_addressee(&candidate, extracted, &directory())
}

fn hinting(hint: &str) -> ExtractedAsk {
    ExtractedAsk {
        addressee_hint: Some(hint.into()),
        ..extracted()
    }
}

#[test]
fn an_explicit_mention_resolves_to_that_person() {
    let source = mentioning(1, alice(), "@bob can you review this", [bob()]);
    assert_eq!(resolve(source, &extracted()), Addressee::Person(bob()));
}

#[test]
fn a_reply_resolves_to_the_parent_author() {
    let found = resolve_reply("could you re-run it on staging?", &extracted());
    assert_eq!(found, Addressee::Person(bob()));
}

/// "Unless the ask names someone else": the reply chain is the fallback.
#[test]
fn a_name_in_the_text_beats_the_reply_parent() {
    let found = resolve_reply("cara can you send it over?", &hinting("cara"));
    assert_eq!(found, Addressee::Person(cara()));
}

/// The ask names someone. Attributing it to anyone else invents an obligation.
#[test]
fn a_name_that_resolves_to_nobody_is_unattributed_not_the_reply_parent() {
    let found = resolve_reply("can nadia take a look at it?", &hinting("nadia"));
    assert_eq!(found, Addressee::Unattributed);
}

/// Two people called alex make every ask to either of them a coin flip.
#[test]
fn an_ambiguous_name_is_unattributed() {
    let both = [41, 42].map(|id| ("alex", PersonRef::new("discord", id)));
    let source = candidate(message(1, alice(), "alex can you take this?"));
    let found = resolve_addressee(&source, &hinting("alex"), &StaticDirectory::new(both));
    assert_eq!(found, Addressee::Unattributed);
}

#[test]
fn a_group_ask_is_recorded_as_a_group() {
    let source = message(1, alice(), "can someone on the platform team look at this?");
    let extracted = ExtractedAsk {
        addressee_is_group: true,
        ..hinting("the platform team")
    };
    let found = resolve(source, &extracted);
    assert_eq!(found, Addressee::Group("the platform team".into()));
}

#[test]
fn a_group_word_in_the_text_is_a_group_even_without_a_hint() {
    let source = message(1, alice(), "can Anyone pick up the failing nightly?");
    let found = resolve(source, &extracted());
    assert_eq!(found, Addressee::Group("anyone".into()));
}

#[test]
fn several_mentions_are_a_group_not_an_arbitrary_member() {
    let source = mentioning(1, alice(), "can you two sort the rota?", [bob(), cara()]);
    let found = resolve(source, &extracted());
    assert_eq!(found, Addressee::Group(MENTIONED_GROUP.into()));
}

#[test]
fn several_mentions_resolve_when_the_model_disambiguates() {
    let content = "@bob @cara bob can you take it?";
    let source = mentioning(1, alice(), content, [bob(), cara()]);
    assert_eq!(resolve(source, &hinting("bob")), Addressee::Person(bob()));
}

#[test]
fn nothing_determinable_is_unattributed() {
    let source = message(1, alice(), "this really needs picking up at some point");
    assert_eq!(resolve(source, &extracted()), Addressee::Unattributed);
}

#[test]
fn a_commitment_falls_to_the_person_who_made_it() {
    let source = mentioning(1, alice(), "i'll push the fix tonight", [bob()]);
    let promise = ExtractedAsk {
        kind: AskKind::Commitment,
        ..hinting("bob")
    };
    assert_eq!(resolve(source, &promise), Addressee::Person(alice()));
}

/// Models restate the addressee as "you". That carries no new information.
#[test]
fn a_pronoun_hint_falls_through_to_the_reply_chain() {
    let found = resolve_reply("can you restart it?", &hinting("you"));
    assert_eq!(found, Addressee::Person(bob()));
}

#[test]
fn a_placeholder_hint_is_not_treated_as_a_name() {
    let source = message(1, alice(), "someone needs to own this");
    let found = resolve(source, &hinting("unknown"));
    assert_eq!(found, Addressee::Group("someone".into()));
}

#[test]
fn self_mention_does_not_make_the_author_the_addressee() {
    let content = "as i said, can this get picked up";
    let source = mentioning(1, alice(), content, [alice()]);
    assert_eq!(resolve(source, &extracted()), Addressee::Unattributed);
}

#[test]
fn names_normalise_across_punctuation_and_case() {
    assert_eq!(normalise_name("@Leo,"), "leo");
    assert_eq!(normalise_name("  O'Brien "), "o'brien");
}

// --- names learned from the conversation -----------------------------------

#[test]
fn a_learned_name_that_turns_out_to_be_shared_resolves_to_nobody_for_good() {
    let directory = ObservedDirectory::default();
    directory.learn("Alex", &alice());
    directory.learn("alex", &alice());
    assert_eq!(directory.resolve("@alex"), Some(alice()));
    directory.learn("alex", &bob());
    directory.learn("alex", &alice());
    assert_eq!(directory.resolve("alex"), None);
}

/// Forgetting would make resolution depend on how recently somebody spoke.
#[test]
fn a_full_directory_stops_learning_and_keeps_what_it_knows() {
    let directory = ObservedDirectory::new(1);
    directory.learn(" ", &cara());
    assert!(directory.is_empty());
    directory.learn("alice", &alice());
    directory.learn("bob", &bob());
    assert_eq!(directory.len(), 1);
    assert_eq!(directory.resolve("alice"), Some(alice()));
    assert_eq!(directory.resolve("bob"), None);
}
