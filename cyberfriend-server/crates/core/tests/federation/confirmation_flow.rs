//! There is no signature a confirmation written as text could satisfy. The round trip itself is in
//! the adapters crate, whose guarded door it needs.
use cyberfriend_core::{app::confirmation::ConfirmationReply, domain::identity::PersonRef};

use super::public_functions;

#[test]
fn no_entry_point_accepts_a_confirmation_as_text() {
    let source = include_str!("../../src/app/confirmation.rs");
    assert_eq!(
        public_functions(source, "impl ConfirmationDesk"),
        ["new", "seek", "window"]
    );
    assert_eq!(
        public_functions(source, "impl ConfirmationChannel"),
        ["seek"]
    );
    assert_eq!(
        public_functions(source, "pub trait ConfirmationSurface: Send + Sync"),
        ["ask"]
    );
    for forbidden in ["&str)", "&str,", "fn from_text", "fn parse", "impl From<"] {
        assert!(!source.contains(forbidden), "{forbidden} takes free text");
    }
    // The one type an answer can arrive as names an identified person.
    let ConfirmationReply { responder, granted } = ConfirmationReply {
        responder: PersonRef::new("discord", 1),
        granted: false,
    };
    let _: (PersonRef, bool) = (responder, granted);
}
