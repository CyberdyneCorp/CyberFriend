//! What is stored for a currency. The rest of the Python file belongs to other areas.
use cyberfriend_core::ports::facts::{FactKind, FactRejection, PersonalFact};

#[test]
fn the_code_is_what_is_stored() {
    let fact = PersonalFact::new(FactKind::PreferredCurrency, "o real brasileiro").unwrap();
    assert_eq!(fact.value(), "BRL");
}

#[test]
fn dogecoin_is_malformed() {
    let refused = PersonalFact::new(FactKind::PreferredCurrency, "dogecoin").unwrap_err();
    assert_eq!(refused.reason, FactRejection::Malformed);
}
