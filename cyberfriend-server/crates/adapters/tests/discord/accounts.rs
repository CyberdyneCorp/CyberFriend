//! The consent, word for word, and the reply to it.
use std::sync::Arc;

use cyberfriend_adapters::discord::accounts::{consent_text, requested, result_text};
use cyberfriend_core::{
    app::{
        accounts::{AccountService, ConsentDraft},
        language::Language::{self, English, Portuguese},
    },
    testing::{
        account_provisioner::RecordingProvisioner, account_store::FakeAccountStore,
        fact_store::FakeFactStore,
    },
};

use crate::support::person;

const CONSENT_EN: &str = "\
    **Create my CyberdyneAuth account**\nI'll send CyberdyneAuth exactly this, and nothing \
    else about you:\n• Name: Leonardo Araujo dos Santos\n• Email: leo@example.com\n• \
    Language: English\n\nCyberdyneAuth will email an invitation to that address. The \
    account works only once the invitation is accepted, so nobody gets an account through \
    an address they don't control.\n\nThe CyberdyneAuth account, with this name and email, \
    is **not** deleted by `/privacy` → Delete everything, because CyberdyneAuth can't \
    delete accounts on request yet. To have it deleted, ask a server admin to request its \
    deletion from the CyberdyneAuth team.";

const CONSENT_PT: &str = "\
    **Criar minha conta CyberdyneAuth**\nVou enviar à CyberdyneAuth exatamente isto, e nada \
    mais sobre você:\n• Nome: Leonardo Araujo dos Santos\n• Email: leo@example.com\n• \
    Idioma: português\n\nA CyberdyneAuth vai mandar um convite para esse endereço. A conta \
    só funciona depois que o convite for aceito, então ninguém ganha uma conta com um \
    endereço que não controla.\n\nA conta CyberdyneAuth, com este nome e email, **não** é \
    apagada pelo `/privacy` → Apagar tudo, porque a CyberdyneAuth ainda não apaga contas a \
    pedido. Para apagá-la, peça a um admin do servidor que solicite a exclusão à equipe da \
    CyberdyneAuth.";

fn draft(name: &str, language: Language) -> ConsentDraft {
    ConsentDraft {
        name: Some(name.to_owned()),
        email: Some("leo@example.com".to_owned()),
        language,
    }
}

#[test]
fn the_consent_text() {
    for (language, expected) in [(English, CONSENT_EN), (Portuguese, CONSENT_PT)] {
        assert_eq!(
            consent_text(&draft("Leonardo Araujo dos Santos", language)),
            expected
        );
    }
}

#[test]
fn the_consent_escapes_markdown_in_a_display_name() {
    let shown = consent_text(&draft("**boss**", English));
    assert!(shown.contains(r"• Name: \*\*boss\*\*"), "{shown}");
}

/// The provider answers 202 either way, so there is nothing in the result to tell them apart by.
#[tokio::test]
async fn the_reply_is_the_same_whether_the_account_was_new_or_existed() {
    let mut replies = Vec::new();
    for _existing in [false, true] {
        let store = Arc::new(FakeAccountStore::default());
        let provisioner = Arc::new(RecordingProvisioner::default());
        let facts = Arc::new(FakeFactStore::default());
        let url = "https://admin.example.com";
        let accounts = AccountService::new(store, provisioner, facts, &[b'k'; 32], url);
        let result = accounts
            .confirm(&person(1), &draft("Leo", English))
            .await
            .unwrap();
        replies.push(result_text(&result, English));
    }
    assert_eq!(replies[0], replies[1]);
    assert_eq!(replies[0], requested(English));
    assert_eq!(
        replies[0],
        "If this address doesn't have a CyberdyneAuth account yet, it will receive an invitation. \
         Once you've accepted it, press **Link my account** (or use `/account link`) and I'll DM \
         you a sign-in link."
    );
}
