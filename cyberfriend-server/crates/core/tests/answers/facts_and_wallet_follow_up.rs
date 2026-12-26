//! Asking for a currency nobody saved. The messages from production are with the routes.
use cyberfriend_core::{
    app::{
        fact_replies::fact_shown_reply,
        language::Language::{English, Portuguese},
    },
    ports::facts::{FactKind, PersonalFacts},
};

#[test]
fn no_currency_saved_says_how_to_save_one() {
    let none = PersonalFacts { facts: Vec::new() };
    for (language, expected) in [
        (Portuguese, "Diga `minha moeda é o real`"),
        (English, "Say `my currency is the euro`"),
    ] {
        for direct in [true, false] {
            let kind = FactKind::PreferredCurrency;
            let text = fact_shown_reply(&none, direct, language, kind);
            assert!(text.contains(expected), "{text}");
        }
    }
}
