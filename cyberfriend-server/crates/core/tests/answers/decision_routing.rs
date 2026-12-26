//! That no other route claims a decision question, and that the bot answers the one it offers. The
//! labelled set itself is with the routes.
use chrono_tz::{America::Sao_Paulo, Tz};
use cyberfriend_core::app::{
    catchup::catch_up_request,
    language::Language::{English, Portuguese},
    routing::{decision_question, obligation_question},
    said_by::said_by_request,
    self_description::Capabilities,
};

use crate::support::{capabilities::examples, utc};

const TZ: Tz = Sao_Paulo;
const NOW: &str = "2026-09-01T12:00:00Z";

/// Catch-up and said-by run before the decision route; obligations in front.
#[test]
fn no_other_route_claims_a_decision_question() {
    for text in [
        "o que decidimos sobre o deploy?",
        "what did we decide about the deploy last week?",
    ] {
        assert!(catch_up_request(text).is_none(), "{text}");
        assert!(said_by_request(text, utc(NOW), TZ).is_none(), "{text}");
        assert!(obligation_question(text).is_none(), "{text}");
    }
}

/// Or the bot advertises a lookup it skips.
#[test]
fn the_decision_example_the_bot_offers_is_one_it_answers() {
    for (language, heading) in [(English, "Conversations"), (Portuguese, "Conversas")] {
        let described = Capabilities::default().describe(language, true);
        let mut offered = examples(&described, heading);
        offered.retain(|example| example.contains("decid"));
        assert!(!offered.is_empty(), "{language:?}");
        for example in offered {
            let asked = decision_question(&example, utc(NOW), TZ).unwrap();
            assert_eq!(asked.language, language, "{example}");
        }
    }
}
