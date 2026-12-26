//! The closed-vocabulary clearance path, at the guard.
//!
//! For the market providers, and nothing else, rooting is replaced by membership in a fixed set. The
//! replacement lets "ETH" out when someone asked about ether, and it is not a hole: text outside the
//! set is refused outright, never trimmed.
use cyberfriend_core::{
    app::egress::{
        CLOSED_VOCABULARIES, ClosedVocabulary, EgressRequest, InvalidVocabulary,
        MARKET_CRYPTO_PROVIDER, MARKET_FX_PROVIDER, ProvenancedQuery, QueryOrigin, RefusalReason,
        closed_vocabulary_for, refusal_for,
    },
    domain::identity::PersonRef,
};

use super::egress::guard;

fn reformulation(text: &str, question: &str, provider: &str) -> EgressRequest {
    let query = ProvenancedQuery {
        text: text.into(),
        origin: QueryOrigin::ModelReformulation,
        ..ProvenancedQuery::from_asker(question)
    };
    EgressRequest::new(PersonRef::new("discord", 1001), query, provider)
}

#[test]
fn eth_is_cleared_for_crypto_although_the_asker_wrote_ether() {
    let (guard, audit) = guard();
    let question = "how much is ether worth right now?";
    let clearance = guard
        .authorize(&reformulation("ETH", question, MARKET_CRYPTO_PROVIDER))
        .unwrap();
    assert_eq!(clearance.text(), "ETH");
    assert!(audit.only_entry().allowed);
    assert!(audit.only_entry().closed_vocabulary);
}

#[test]
fn the_same_unrooted_word_is_still_refused_for_a_free_text_provider() {
    let question = "how much is ether worth right now?";
    let refused = guard()
        .0
        .authorize(&reformulation("ETH", question, "serpapi"))
        .unwrap_err();
    assert_eq!(refused.reason, RefusalReason::NotRootedInQuestion);
}

#[test]
fn anything_outside_the_set_is_refused_outright() {
    for (provider, text) in [
        (MARKET_FX_PROVIDER, "USD Q3"),
        (MARKET_FX_PROVIDER, "USD BRL EUR"),
        (MARKET_FX_PROVIDER, "USD;"),
        (MARKET_FX_PROVIDER, "USD-BRL"),
        (MARKET_FX_PROVIDER, "salary bands"),
        (MARKET_CRYPTO_PROVIDER, "BTC ETH"),
        (MARKET_CRYPTO_PROVIDER, "DOGE"),
        (MARKET_CRYPTO_PROVIDER, "USD"),
    ] {
        let (guard, audit) = guard();
        // Every word is in the question, so rooting would have admitted it.
        let question = format!("please look up {text}");
        let refused = guard
            .authorize(&reformulation(text, &question, provider))
            .unwrap_err();
        assert_eq!(
            refused.reason,
            RefusalReason::OutsideClosedVocabulary,
            "{provider} {text}"
        );
        assert!(!audit.only_entry().allowed, "{provider} {text}");
    }
}

/// Membership replaces rooting, not the origin gate.
#[test]
fn content_derived_text_is_refused_even_when_it_is_a_member() {
    let query = ProvenancedQuery::from_asker("what is BTC at")
        .derived("BTC", QueryOrigin::RetrievedContent);
    assert_eq!(
        refusal_for(&query, closed_vocabulary_for(MARKET_CRYPTO_PROVIDER)),
        Some(RefusalReason::ContentDerived)
    );
}

#[test]
fn a_vocabulary_caps_how_many_members_one_call_carries() {
    let vocabulary = ClosedVocabulary::new(["A", "B"], 1).unwrap();
    assert!(vocabulary.admits("a"));
    assert!(!vocabulary.admits("A B"));
    assert!(!vocabulary.admits(""));
    assert_eq!(ClosedVocabulary::new([], 1), Err(InvalidVocabulary));
    assert_eq!(ClosedVocabulary::new(["A"], 0), Err(InvalidVocabulary));
}

#[test]
fn only_market_providers_are_held_to_membership() {
    let held: Vec<_> = CLOSED_VOCABULARIES
        .iter()
        .map(|(provider, v)| (*provider, v.terms().len(), v.max_terms()))
        .collect();
    assert_eq!(
        held,
        [
            ("market_crypto", 2, 1),
            ("market_fx", 155, 2),
            ("market_index", 1, 1)
        ]
    );
}
