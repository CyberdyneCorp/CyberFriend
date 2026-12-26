//! A labelled set for the classifier, and the confusion matrix it produces.
//!
//! The classifier's errors are recorded here rather than assumed absent. The asserted numbers are
//! the current behavior; changing them should be a deliberate edit.
//!
//! These examples were written alongside the heuristics, so a clean sweep here bounds nothing about
//! production phrasing.
use cyberfriend_core::app::routing::{
    LabelledQuestion, Route, RoutingDecision, classify, confusion_matrix,
};

const fn labelled(text: &'static str, expected: Route) -> LabelledQuestion {
    LabelledQuestion { text, expected }
}

/// First the routine ones, retrieval plus a filter; then separable sub-goals, derived state, or an
/// external system.
const EVAL_SET: [LabelledQuestion; 16] = [
    labelled("what happened in #infra yesterday", Route::Fixed),
    labelled("who deployed the api last week", Route::Fixed),
    labelled("what did sam say about the migration", Route::Fixed),
    labelled("when did we agree the freeze starts", Route::Fixed),
    labelled("what was decided about the rate limiter", Route::Fixed),
    labelled("did we ever fix the flaky windowing test", Route::Fixed),
    labelled("what did we say about bugs and features", Route::Fixed),
    labelled("who is on call this week", Route::Fixed),
    labelled("what do I need to do today", Route::Loop),
    labelled("what did sam ask me and whether I replied", Route::Loop),
    labelled("is anything still open from last week", Route::Loop),
    labelled(
        "compare what infra and platform decided about retries",
        Route::Loop,
    ),
    labelled("did anyone follow up on the auth bug", Route::Loop),
    labelled(
        "what's the status of the linear ticket for the outage",
        Route::Loop,
    ),
    labelled("who asked me something? and what did I miss?", Route::Loop),
    labelled("catch me up on what happened while I was away", Route::Loop),
];

#[test]
fn the_confusion_matrix_is_what_it_is() {
    let matrix = confusion_matrix(&EVAL_SET, classify);
    assert_eq!(matrix.total(), EVAL_SET.len());
    assert_eq!(matrix.loop_correct, 8);
    assert_eq!(matrix.fixed_correct, 8);
    assert_eq!(matrix.routed_to_loop_but_fixed, 0);
    assert_eq!(matrix.routed_to_fixed_but_loop, 0);
    assert_eq!(matrix.accuracy(), 1.0);
}

/// A set of only routine questions would score a classifier that never routes to the loop at 100%.
#[test]
fn the_eval_set_is_balanced_enough_to_show_either_error() {
    let count = |route| EVAL_SET.iter().filter(|e| e.expected == route).count();
    assert!(count(Route::Loop) >= 6);
    assert!(count(Route::Fixed) >= 6);
}

#[test]
fn a_classifier_that_always_says_fixed_is_caught_by_the_matrix() {
    let matrix = confusion_matrix(&EVAL_SET, |_| RoutingDecision::new(Route::Fixed));
    assert_eq!(matrix.routed_to_fixed_but_loop, 8);
    assert_eq!(matrix.accuracy(), 0.5);
}
