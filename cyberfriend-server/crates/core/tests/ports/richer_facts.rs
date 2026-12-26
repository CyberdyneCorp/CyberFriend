//! The validation of birth dates and home addresses. The rest of the Python file belongs to
//! `app::facts`.
use chrono::{Days, Local};
use cyberfriend_core::ports::facts::{
    FactKind, FactRejection, MAX_HOME_ADDRESS_CHARS, normalise_fact,
};

#[test]
fn birth_dates_are_stored_iso() {
    for value in [
        "21/06/1981",
        "21-06-1981",
        "21.06.1981",
        "1981-06-21",
        "21 de junho de 1981",
        "June 21 1981",
        "June 21st, 1981",
        "21 June 1981",
        "06/21/1981",
        // Digits of other scripts, as the Python release reads them.
        "٢١/٠٦/١٩٨١",
        "𝟚𝟙/𝟘𝟞/𝟙𝟡𝟠𝟙",
    ] {
        let stored = normalise_fact(FactKind::BirthDate, value);
        assert_eq!(stored.as_deref(), Ok("1981-06-21"), "{value:?}");
    }
}

#[test]
fn impossible_future_and_partial_birth_dates_are_refused() {
    let tomorrow = Local::now().date_naive() + Days::new(1);
    for value in [
        "31/02/1981",
        "21/13/1981",
        "1850-01-01",
        "1899-12-31",
        &tomorrow.to_string(),
        "21 de junho",
        "soon",
        "",
    ] {
        let stored = normalise_fact(FactKind::BirthDate, value);
        assert!(stored.is_err(), "{value:?}");
    }
}

#[test]
fn a_home_address_carries_no_markup() {
    let long = "a".repeat(MAX_HOME_ADDRESS_CHARS + 1);
    for (value, reason) in [
        ("Rua **das** Flores", FactRejection::DisallowedCharacters),
        ("<@123> street", FactRejection::DisallowedCharacters),
        ("Rua `x`", FactRejection::DisallowedCharacters),
        (&long, FactRejection::TooLong),
        (" , ", FactRejection::Empty),
    ] {
        let refused = normalise_fact(FactKind::HomeAddress, value).unwrap_err();
        assert_eq!(refused.reason, reason, "{value:?}");
    }
}

#[test]
fn a_home_address_keeps_what_addresses_use() {
    let address = "Av. das Américas, nº 3/201 (bloco 2)";
    let stored = normalise_fact(FactKind::HomeAddress, address);
    assert_eq!(stored.as_deref(), Ok(address));
}
