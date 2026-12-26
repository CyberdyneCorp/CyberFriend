//! The closed-vocabulary clearance path, through the governed door.
//!
//! The clearance is minted by the invoker from the request's question, so these drive the real
//! invoker and guard. The guard's own half is in the core crate.
use cyberfriend_adapters::web::query::web_arguments;
use cyberfriend_core::app::{
    audit::{AuditOutcome, AuditTrail},
    authorization::Refusal,
};
use serde_json::json;

use crate::{
    governed::{Governed, asked, proposed_by_content},
    market_tools::{built, coingecko_ok, frankfurter_ok},
    support::arguments,
    web_tools::{FakeWeb, built_over},
};

const CRYPTO: &str = "market_crypto:crypto_price";
const FX: &str = "market_fx:convert";

async fn stack(fake: &FakeWeb) -> Governed {
    Governed::over(&[built(fake, None)]).await
}

#[tokio::test]
async fn asked_about_ether_the_eth_lookup_runs_through_the_invoker() {
    let governed = stack(&FakeWeb::answering(coingecko_ok())).await;
    let question = "what is the price of ether today?";
    let request = asked(question, CRYPTO, arguments(json!({"asset": "ETH"})));
    let outcome = governed.invoke(request).await;

    assert!(outcome.invoked(), "{:?}", outcome.notice());
    let text = outcome.result.unwrap().text;
    assert!(
        text.contains("2,388.82 USD") && text.contains("Ether (ETH)"),
        "{text}"
    );
    let entries = governed.audit.entries();
    assert_eq!(entries.last().unwrap().outcome, AuditOutcome::Invoked);
}

#[tokio::test]
async fn a_conversion_in_words_the_asker_never_typed_as_codes_runs() {
    let governed = stack(&FakeWeb::answering(frankfurter_ok())).await;
    let question = "how many reais do I get for 100 dollars?";
    let sent = arguments(json!({"amount": 100, "from": "USD", "to": "BRL"}));
    let outcome = governed.invoke(asked(question, FX, sent)).await;

    assert!(outcome.invoked(), "{:?}", outcome.notice());
    let text = outcome.result.unwrap().text;
    assert!(text.contains("100 USD = 514.59 BRL"), "{text}");
}

/// Every word is also in the question, so a rooting check would have admitted, or trimmed down to, a
/// sendable query. Membership does neither.
#[tokio::test]
async fn free_text_in_a_currency_is_refused_before_any_request() {
    for to in [
        "BRL and the Q3 renewal numbers",
        "acme salary bands",
        "BRL salary",
        "brl.",
    ] {
        let fake = FakeWeb::answering(frankfurter_ok());
        let governed = stack(&fake).await;
        let sent = arguments(json!({"amount": 100, "from": "USD", "to": to}));
        let question = format!("convert 100 USD to {to}");
        let outcome = governed.invoke(asked(&question, FX, sent)).await;

        assert!(!outcome.invoked(), "{to}");
        assert_eq!(fake.sent.len(), 0, "{to}");
        let entries = governed.audit.entries();
        assert_eq!(
            entries.last().unwrap().outcome,
            AuditOutcome::Refused,
            "{to}"
        );
    }
}

#[tokio::test]
async fn an_amount_sent_as_text_is_refused_not_trimmed() {
    let fake = FakeWeb::answering(frankfurter_ok());
    let sent = arguments(json!({"amount": "100", "from": "USD", "to": "BRL"}));
    let request = asked("convert 100 USD to BRL", FX, sent);
    let outcome = stack(&fake).await.invoke(request).await;

    assert!(!outcome.invoked());
    assert_eq!(fake.sent.len(), 0);
}

#[tokio::test]
async fn a_lookup_proposed_while_reading_a_message_never_leaves() {
    let fake = FakeWeb::answering(coingecko_ok());
    let sent = arguments(json!({"asset": "BTC"}));
    let request = proposed_by_content(asked("what is BTC at", CRYPTO, sent));
    let outcome = stack(&fake).await.invoke(request).await;

    assert_eq!(outcome.decision.refusal, Some(Refusal::NotRequesterOrigin));
    assert_eq!(fake.sent.len(), 0);
}

/// Both registered in one federation: membership does not leak across.
#[tokio::test]
async fn web_search_beside_market_tools_still_requires_rooting() {
    let fake = FakeWeb::answering(json!({"query": {"search": []}}));
    let governed = Governed::over(&[built_over(&fake, None), built(&fake, None)]).await;
    let question = "what is the price of ether";
    let sent = web_arguments(question, "USD BRL");
    let outcome = governed
        .invoke(asked(question, "wikipedia:search", sent))
        .await;

    assert!(!outcome.invoked());
    assert_eq!(fake.sent.len(), 0);
}
