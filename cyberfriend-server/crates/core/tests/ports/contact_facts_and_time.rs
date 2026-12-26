//! The validation of phones and wallets. The rest of the Python file belongs to other areas.
use cyberfriend_core::ports::facts::{FactKind, PersonalFact};

const WALLET: &str = "0xd8da6bf26964af9d7eed9e03e53415d37aa96045";
const BTC: &str = "bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq";
const BTC_BASE58: &str = "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa";

#[test]
fn a_well_formed_value_is_stored_normalised() {
    for (kind, value, stored) in [
        (FactKind::Phone, " +55 11 99999-1234 ", "+55 11 99999-1234"),
        (FactKind::Phone, "(11) 99999 1234", "(11) 99999 1234"),
        // Digits that are not decimal ones count too, as in the Python release.
        (FactKind::Phone, "①②③④⑤⑥⑦", "①②③④⑤⑥⑦"),
        // EIP-55 mixes case as a checksum; lowercase cannot be a wrong one.
        (
            FactKind::EthWallet,
            "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045",
            WALLET,
        ),
        (FactKind::BtcWallet, BTC, BTC),
        (FactKind::BtcWallet, BTC_BASE58, BTC_BASE58),
    ] {
        let fact = PersonalFact::new(kind, value).unwrap();
        assert_eq!((fact.kind(), fact.value()), (kind, stored));
    }
}

/// A wallet in the wrong field matters: an Ethereum lookup of a Bitcoin address returns a confident
/// zero.
#[test]
fn a_malformed_value_is_refused() {
    let digits = "1".repeat(20);
    let too_long = format!("{WALLET}ff");
    for (kind, value) in [
        (FactKind::Phone, "my mobile"),
        (FactKind::Phone, "123"),
        (FactKind::Phone, &digits),
        (FactKind::EthWallet, "0xnope"),
        (FactKind::EthWallet, &too_long),
        (FactKind::EthWallet, BTC),
        (FactKind::BtcWallet, "not-a-wallet"),
        (FactKind::BtcWallet, WALLET),
    ] {
        assert!(PersonalFact::new(kind, value).is_err(), "{kind:?} {value}");
    }
}
