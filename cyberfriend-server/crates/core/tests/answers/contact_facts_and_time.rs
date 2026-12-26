//! Contact facts, a saved wallet as the asker's own words, and the clock.
//!
//! The wallet part touches an invariant: an outbound query must be rooted in the asker's words, and a
//! saved address is not in the question they just typed. The root set widens to the words this person
//! wrote about themselves, and the check stays containment against the exact values the store holds.
use std::collections::BTreeSet;

use cyberfriend_core::{
    app::{
        egress::{ProvenancedQuery, QueryOrigin, RefusalReason, refusal_for},
        facts::{DIRECT_ONLY_KINDS, visible_facts},
        language::Language::{English, Portuguese},
        reasoning::{
            ports::PromptContext,
            service::current_time_answer,
            stages::{clock_notice, with_context},
        },
        routing::time_question,
    },
    ports::{
        facts::{FactKind, PersonalFact, PersonalFacts, StoredFact},
        memory::ConversationLocation,
    },
};

use crate::support::utc;

const WALLET: &str = "0xd8da6bf26964af9d7eed9e03e53415d37aa96045";
const OTHER_WALLET: &str = "0x00000000219ab540356cbb839cbe05303d7705fa";
const BTC: &str = "bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq";
const NOW: &str = "2026-09-18T19:45:00Z";

fn place(id: i64, direct: bool) -> ConversationLocation {
    ConversationLocation {
        platform: "discord".into(),
        platform_location_id: id,
        direct,
    }
}

/// A wallet is public on its chain; what is private is that it is theirs, and a channel reply naming
/// it makes that link for everyone present.
#[test]
fn contact_details_are_never_shown_outside_a_direct_message() {
    let stored = |(kind, value)| StoredFact {
        fact: PersonalFact::new(kind, value).unwrap(),
        updated_at: utc(NOW),
    };
    let private = [
        (FactKind::Email, "leo@example.com"),
        (FactKind::Phone, "+55 11 99999 1234"),
        (FactKind::EthWallet, WALLET),
        (FactKind::BtcWallet, BTC),
    ];
    let every = [(FactKind::PreferredName, "Leo")]
        .into_iter()
        .chain(private);
    let facts = PersonalFacts {
        facts: every.map(stored).collect(),
    };

    let in_channel = visible_facts(facts.clone(), &place(100, false));
    let shown: Vec<_> = in_channel.facts.iter().map(|s| s.fact.kind()).collect();
    assert_eq!(shown, [FactKind::PreferredName]);
    for (kind, _) in private {
        assert!(DIRECT_ONLY_KINDS.contains(&kind));
    }
    assert_eq!(visible_facts(facts, &place(0, true)).facts.len(), 5);
}

// --- a saved value as the asker's own words -----------------------------------

/// `text`, sent for "what is my balance", with these values saved.
fn query(text: &str, origin: QueryOrigin, saved: &[&str]) -> ProvenancedQuery {
    ProvenancedQuery {
        text: text.into(),
        origin,
        question: "what is my balance".into(),
        asker_facts: saved.iter().map(|&value| value.into()).collect(),
    }
}

#[test]
fn a_saved_value_is_admitted_for_its_owner() {
    let saved = query(WALLET, QueryOrigin::AskerFact, &[WALLET]);
    assert_eq!(refusal_for(&saved, None), None);
}

/// The label is evidence; the containment is the check.
#[test]
fn without_the_saved_value_the_same_query_is_refused() {
    let unsaved = query(WALLET, QueryOrigin::AskerFact, &[]);
    let refused = refusal_for(&unsaved, None);
    assert_eq!(refused, Some(RefusalReason::NotRootedInQuestion));
}

#[test]
fn one_persons_saved_value_does_not_admit_anothers_address() {
    let anothers = query(OTHER_WALLET, QueryOrigin::AskerFact, &[WALLET]);
    let refused = refusal_for(&anothers, None);
    assert_eq!(refused, Some(RefusalReason::NotRootedInQuestion));
}

/// The content gate runs before rooting, so an address in a message cannot trigger a lookup by
/// coinciding with something the person saved.
#[test]
fn retrieved_content_is_refused_even_when_it_matches_a_saved_value() {
    let retrieved = query(WALLET, QueryOrigin::RetrievedContent, &[WALLET]);
    let refused = refusal_for(&retrieved, None);
    assert_eq!(refused, Some(RefusalReason::ContentDerived));
}

/// A field that is empty by default cannot widen anything by accident.
#[test]
fn saved_values_default_to_empty() {
    assert_eq!(
        ProvenancedQuery::from_asker("x").asker_facts,
        BTreeSet::new()
    );
}

/// Derivation takes the worst origin, so a fact-derived query rewritten by a model does not stay
/// fact-derived; and between the two trusted ones the first stands.
#[test]
fn a_saved_value_is_trusted_no_further_than_the_asker() {
    use QueryOrigin::{Asker, AskerFact, ModelReformulation};
    let derived = |from, to| query(WALLET, from, &[WALLET]).derived("x", to).origin;
    assert_eq!(derived(AskerFact, ModelReformulation), ModelReformulation);
    assert_eq!(derived(ModelReformulation, AskerFact), ModelReformulation);
    assert_eq!(derived(AskerFact, Asker), AskerFact);
    assert_eq!(derived(Asker, AskerFact), Asker);
}

// --- the clock ----------------------------------------------------------------------

#[test]
fn the_prompt_carries_the_current_time_with_its_zone() {
    let notice = clock_notice(utc(NOW));
    // A time without a zone reads as local to whoever looks.
    for part in ["18 September 2026", "19:45", "UTC"] {
        assert!(notice.contains(part), "{part}");
    }
}

/// The early return for "no blocks" used to skip the notices entirely.
#[test]
fn the_clock_reaches_the_prompt_even_with_no_other_context() {
    let nothing = PromptContext::default();
    let (system, _) = with_context("answer the question", "q", &nothing, utc(NOW));
    assert!(system.contains("current date and time"));
}

#[test]
fn the_clock_reaches_the_prompt_alongside_other_context() {
    let context = PromptContext {
        asker: "ASKER".into(),
        memory: "MEMORY".into(),
    };
    let (system, user) = with_context("answer", "q", &context, utc(NOW));
    assert!(system.contains("current date and time"));
    assert!(user.contains("ASKER") && user.contains("MEMORY"));
}

/// Knowing the time must not turn an abstention into an answer.
#[test]
fn the_clock_says_it_is_not_evidence() {
    let notice = clock_notice(utc(NOW));
    assert!(notice.contains("not evidence") && notice.contains("never a citation"));
}

// --- asking what the date is -----------------------------------------------------------

#[test]
fn asking_the_date_is_its_own_route() {
    for text in [
        // Verbatim from production: it reached retrieval, which holds no date.
        "what's today's date ?",
        "what is the date?",
        "what time is it",
        "what day is it today",
        "que dia é hoje?",
        "qual a data de hoje",
        "que horas são?",
    ] {
        assert!(time_question(text), "{text}");
    }
}

/// Only a question whose whole content is the clock belongs on this route.
#[test]
fn a_question_about_the_corpus_that_mentions_time_is_not_diverted() {
    for text in [
        "what was decided today",
        "what time did the deploy finish",
        "what did people ask me today",
        "summarise what happened today",
        "o que foi decidido hoje",
    ] {
        assert!(!time_question(text), "{text}");
    }
}

#[test]
fn the_time_answer_states_its_zone_and_its_language() {
    let english = current_time_answer(English, utc(NOW));
    let portuguese = current_time_answer(Portuguese, utc(NOW));
    assert_eq!(english, "It is **Friday 18 September 2026, 19:45 UTC**.");
    assert_eq!(
        portuguese,
        "Agora são **Friday 18 September 2026, 19:45 UTC**."
    );
}
