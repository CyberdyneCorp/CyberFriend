//! The classifier deciding which path answers a question.
use cyberfriend_core::app::routing::{Route, RoutingSignal, classify, signals_in};

#[test]
fn routine_lookups_take_the_fixed_path() {
    let cases = [
        "what happened in #infra yesterday",
        "who deployed the api last week",
        "did sam say anything about the migration?",
        "what was the decision on the rate limiter",
    ];
    for text in cases {
        let decision = classify(text);
        assert_eq!(decision.route, Route::Fixed, "{text:?}");
        assert!(decision.signals.is_empty(), "{text:?}");
        assert_eq!(decision.reason(), "single_lookup", "{text:?}");
    }
}

#[test]
fn each_signal_routes_to_the_loop() {
    let cases = [
        (
            "what did sam ask and whether anyone replied",
            RoutingSignal::SeparableSubgoals,
        ),
        (
            "who owns deploys? and what did they say?",
            RoutingSignal::MultipleQuestions,
        ),
        (
            "compare what infra and platform decided",
            RoutingSignal::Comparison,
        ),
        ("what do I need to do today", RoutingSignal::DerivedState),
        (
            "did anyone follow up on the auth bug in linear",
            RoutingSignal::ExternalSystem,
        ),
    ];
    for (text, signal) in cases {
        let decision = classify(text);
        assert_eq!(decision.route, Route::Loop, "{text:?}");
        assert!(decision.signals.contains(&signal), "{text:?}");
    }
}

/// Routing every question through a model would make the cheap path expensive.
#[test]
fn classification_costs_no_model_call() {
    assert_eq!(classify("what do I need to do today").model_calls, 0);
}

#[test]
fn the_reason_names_the_signals_that_fired() {
    let decision = classify("what do I still owe the platform team, and what did I miss?");
    assert_eq!(decision.route, Route::Loop);
    assert!(decision.reason().contains("derived_state"));
}

#[test]
fn signal_detection_is_case_and_spacing_insensitive() {
    let signals = signals_in("WHAT   DO I NEED TO DO today");
    assert_eq!(signals, [RoutingSignal::DerivedState].into());
}

/// "bugs and features" is one lookup; the signal needs a verb after the connector.
#[test]
fn a_conjunction_between_noun_phrases_is_not_a_sub_goal() {
    let decision = classify("what did we say about bugs and features");
    assert_eq!(decision.route, Route::Fixed);
}
