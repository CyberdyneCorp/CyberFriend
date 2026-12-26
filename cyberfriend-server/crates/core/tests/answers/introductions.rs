//! Several facts in one message, and a full name.
//!
//! Written from production: an introduction saved nothing. Each fact was only recognised alone, so it
//! became an ordinary question, answered from channel messages, and the whole text, email and phone
//! included, was kept as a remembered turn.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        asker::{AskerFacts, answering_with_facts, render_asker_context},
        fact_replies::{fact_set_reply, facts_set_reply},
        facts::FactResult,
        language::Language::English,
        routing::{FactAction, fact_intent, states_own_contact},
    },
    domain::audience::DeliveryMode,
    ports::facts::{FactKind, FactRejection, InvalidFact, PersonalFact},
    testing::memory_store::FakeMemoryStore,
};

use crate::support::{
    corpus::question_in,
    facts::{Desk, LEO, asker_block, sets},
    person,
};

const INTRODUCTION: &str = "Oi meu nome e Leonardo Araujo dos Santos, pode me chamar de Leo, meu \
                            email e leonardoaraujo.santos@gmail.com e moro no Brasi, Rio de \
                            Janeiro, meu telefone e +55 21 980703795";
const FULL_NAME: &str = "Leonardo Araujo dos Santos";
const EMAIL: &str = "leonardoaraujo.santos@gmail.com";
const PHONE: &str = "+55 21 980703795";
const ADDRESS: &str = "Brasi, Rio de Janeiro";

fn action(text: &str) -> Option<FactAction> {
    fact_intent(text).map(|intent| intent.action)
}

#[test]
fn the_production_introduction_is_every_fact_it_states() {
    let intent = fact_intent(INTRODUCTION).unwrap();
    assert_eq!(intent.action, FactAction::SetMany);
    let stated = [
        (FactKind::FullName, FULL_NAME),
        (FactKind::PreferredName, "Leo"),
        (FactKind::Email, EMAIL),
        // Where they live was once named as "not kept"; it is a home address now.
        (FactKind::HomeAddress, ADDRESS),
        (FactKind::Phone, PHONE),
    ];
    assert_eq!(
        intent.sets,
        stated.map(|(kind, value)| (kind, value.into()))
    );
    assert!(intent.not_kept.is_empty());
}

#[tokio::test]
async fn an_introduction_is_saved_and_never_answered_or_remembered() {
    let memory = Arc::new(FakeMemoryStore::default());
    let desk = Desk::new().remembering(&memory);

    let text = desk.dm(INTRODUCTION).await;

    assert!(desk.answers.seen().is_empty());
    assert!(memory.questions().is_empty());
    // In a DM every value is repeated back, so a mis-split is visible at once.
    for (kind, value) in [
        (FactKind::FullName, FULL_NAME),
        (FactKind::PreferredName, "Leo"),
        (FactKind::Email, EMAIL),
        (FactKind::Phone, PHONE),
        (FactKind::HomeAddress, ADDRESS),
    ] {
        assert_eq!(desk.saved(kind), [value]);
        assert!(text.contains(value), "{value}");
    }
    // Answered in the language it was written in.
    assert!(text.starts_with("Aqui está o que salvei:"));
    assert!(text.contains("Endereço: **Brasi, Rio de Janeiro**"));
}

#[tokio::test]
async fn in_a_channel_contact_details_are_confirmed_without_their_values() {
    let desk = Desk::new();
    let text = desk.channel(INTRODUCTION).await;
    assert_eq!(desk.saved(FactKind::Email), [EMAIL]);
    assert!(!text.contains(EMAIL) && !text.contains("980703795"));
    assert!(text.contains("E-mail: salvo (mostrado só em mensagem direta)"));
    // A name is not contact data.
    assert!(text.contains(FULL_NAME));
}

#[test]
fn contact_details_stated_in_a_channel_are_withheld_from_the_corpus() {
    for text in [
        INTRODUCTION,
        "meu telefone e +55 21 980703795",
        "my phone number is +55 11 99999 1234",
        // Not an introduction, and still gives an email.
        "call me when the deploy is done and my email is leo@example.com",
    ] {
        assert!(states_own_contact(text), "{text}");
    }
}

#[test]
fn messages_without_contact_details_are_indexed_as_usual() {
    for text in [
        "call me Leo",
        "my name is Leonardo Araujo",
        "what's my wallet balance?",
    ] {
        assert!(!states_own_contact(text), "{text}");
    }
}

#[test]
fn a_multi_word_name_is_a_full_name() {
    use FactKind::{FullName, PreferredName};
    for (text, kind, value) in [
        ("my name is Leo", PreferredName, "Leo"),
        ("my name is Leonardo Araujo", FullName, "Leonardo Araujo"),
        ("meu nome é Leonardo Araujo dos Santos", FullName, FULL_NAME),
        ("my full name is Leonardo", FullName, "Leonardo"),
        (
            "meu nome completo é Leonardo Araujo",
            FullName,
            "Leonardo Araujo",
        ),
        (
            "my preferred name is Leo Araujo",
            PreferredName,
            "Leo Araujo",
        ),
    ] {
        assert_eq!(action(text), Some(FactAction::Set), "{text}");
        assert_eq!(sets(text), [(kind, value.into())], "{text}");
    }
}

#[test]
fn two_facts_in_english_are_both_recognised() {
    for text in [
        "call me Leo, my email is leo@example.com",
        "my name is Leo and my wallet is 0xB26B933a075fBB3D4E8b0925CAd4f2bc345475e0",
        "you can call me Leo and my phone is 555 1234",
    ] {
        assert_eq!(action(text), Some(FactAction::SetMany), "{text}");
        assert_eq!(sets(text).len(), 2, "{text}");
    }
}

#[test]
fn ordinary_questions_with_my_are_not_introductions() {
    for text in [
        "my team said the deploy is done and my manager agrees",
        "call me when the deploy is done",
        "what is my wallet balance?",
    ] {
        assert_ne!(action(text), Some(FactAction::SetMany), "{text}");
    }
}

#[test]
fn asking_what_it_knows_is_recognised_as_typed() {
    for text in [
        "oque voce sabe sobre mim ?",
        "oq vc sabe sobre mim?",
        "o que você sabe sobre mim?",
    ] {
        assert_eq!(action(text), Some(FactAction::Show), "{text}");
    }
}

#[tokio::test]
async fn what_it_knows_is_shown_not_searched() {
    let desk = Desk::new();
    desk.dm(INTRODUCTION).await;
    let text = desk.dm("oque voce sabe sobre mim ?").await;
    assert!(desk.answers.seen().is_empty());
    assert!(text.contains(FULL_NAME) && text.contains(PHONE));
}

/// Every direct-only fact was once confirmed as "your email address".
#[test]
fn a_saved_phone_is_confirmed_as_a_phone_not_an_email() {
    let wallet = "0xb26b933a075fbb3d4e8b0925cad4f2bc345475e0";
    for (kind, value, label) in [
        (FactKind::Phone, PHONE, "phone number"),
        (FactKind::EthWallet, wallet, "Ethereum wallet"),
    ] {
        let result = FactResult::Stored(PersonalFact::new(kind, value).unwrap());
        for direct in [true, false] {
            let text = fact_set_reply(&result, direct, English);
            assert!(text.contains(label) && !text.contains("email"), "{text}");
        }
    }
}

#[test]
fn a_refused_part_of_an_introduction_is_named_without_its_value() {
    let refused = InvalidFact {
        kind: FactKind::Email,
        reason: FactRejection::Malformed,
    };
    let results = [
        FactResult::Stored(PersonalFact::new(FactKind::PreferredName, "Leo").unwrap()),
        FactResult::Rejected(refused),
    ];
    let text = facts_set_reply(&results, &[], true, English);
    assert!(text.contains("✓ Preferred name: **Leo**"));
    assert!(
        text.contains("✗ Email address: not saved, it isn't a well-formed email address"),
        "{text}"
    );
}

#[tokio::test]
async fn the_full_name_reaches_the_prompt_beside_the_preferred_name() {
    let facts = AskerFacts {
        preferred_name: Some("Leo".into()),
        full_name: Some("Leonardo Araujo".into()),
        ..AskerFacts::new(person(LEO))
    };
    let question = question_in(DeliveryMode::DirectMessage, &person(LEO), "hi", &[], &[]);
    let block = answering_with_facts(Some(facts), async { render_asker_context(&question) }).await;
    let block = asker_block(&block);
    assert_eq!(block["preferred_name"], "Leo");
    assert_eq!(block["full_name"], "Leonardo Araujo");
}
