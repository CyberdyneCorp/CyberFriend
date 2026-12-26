//! A decision's identity. The rest of the Python file belongs to other areas.
use cyberfriend_core::app::decisions::model::{decision_key, topic_slug};

#[test]
fn the_key_comes_from_the_source_and_topic_never_the_summary() {
    assert_eq!(
        decision_key(10, "Deploy Day"),
        decision_key(10, "deploy  day")
    );
    assert_ne!(decision_key(10, "deploy"), decision_key(11, "deploy"));
}

#[test]
fn a_portuguese_topic_keeps_its_accents_in_the_slug() {
    assert_eq!(topic_slug("Decisão de preço"), "decisão-de-preço");
    assert_eq!(topic_slug("!!!"), "decision");
}
