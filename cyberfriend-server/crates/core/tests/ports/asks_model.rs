//! An ask's identity and the defaults of a request.
use cyberfriend_core::{
    app::asks::model::{Addressee, AskKind, AskStatus, ObligationRequest, ask_key},
    domain::identity::PersonRef,
};

#[test]
fn the_key_names_the_source_the_kind_and_the_addressee() {
    let bob = Addressee::Person(PersonRef::new("discord", 2));
    let team = Addressee::group(" The Platform Team! ");
    for (addressee, key) in [
        (bob, "10:request:person:discord:2"),
        (team, "10:request:group:the-platform-team"),
        (Addressee::group("  "), "10:request:group:group"),
        (Addressee::Unattributed, "10:request:unattributed"),
    ] {
        assert_eq!(ask_key(10, AskKind::Request, &addressee), key);
    }
}

#[test]
fn a_request_defaults_to_everything_outstanding() {
    let request = ObligationRequest::default();
    assert_eq!(request.kinds.len(), 3);
    assert_eq!(request.statuses, [AskStatus::Open, AskStatus::Stale]);
    assert!(request.include_commitments);
}
