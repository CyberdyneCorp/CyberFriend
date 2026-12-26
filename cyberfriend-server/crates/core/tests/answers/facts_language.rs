//! Personal facts in the asker's language, and the questions that missed.
//!
//! From production, after introductions shipped: every one of these was either answered in English to
//! a Portuguese message, or sent to the corpus.
use cyberfriend_core::{
    app::{
        fact_replies::possessive,
        language::{
            Language::{English, Portuguese, Unknown},
            detect, language_named,
        },
        reasoning::contract::NOTHING_FOUND,
    },
    ports::facts::FactKind,
};

use crate::support::{
    facts::{Desk, LEO},
    front::Recording,
};

const PHONE: &str = "+55 21 980703795";

async fn with_phone() -> Desk {
    let desk = Desk::new();
    desk.keep(LEO, FactKind::Phone, PHONE).await;
    desk.keep(LEO, FactKind::PreferredName, "Leo").await;
    desk
}

#[tokio::test]
async fn what_it_knows_is_answered_in_portuguese() {
    let desk = with_phone().await;
    let text = desk.dm("Oque voce sabe sobre mim?").await;
    assert!(text.starts_with("Aqui está o que você me pediu para guardar:"));
    assert!(text.contains(&format!("• Telefone: **{PHONE}**")));
    assert!(desk.answers.seen().is_empty());
}

#[tokio::test]
async fn one_fact_asked_for_is_answered_from_the_store() {
    for (question, line) in [
        ("Qual o meu telefone ?", format!("• Telefone: **{PHONE}**")),
        (
            "what's my Phone Number ?",
            format!("• Phone number: **{PHONE}**"),
        ),
    ] {
        let desk = with_phone().await;
        assert_eq!(desk.dm(question).await, line);
        // The corpus is not searched for the asker's own phone.
        assert!(desk.answers.seen().is_empty());
    }
}

/// The same words whether or not a phone is stored.
#[tokio::test]
async fn in_a_channel_one_contact_fact_is_not_shown_or_confirmed() {
    for desk in [with_phone().await, Desk::new()] {
        assert_eq!(
            desk.channel("Qual o meu telefone ?").await,
            "Só mostro seu telefone em mensagem direta. Me pergunte lá."
        );
    }
}

#[tokio::test]
async fn asking_for_a_name_with_only_a_preferred_name_gives_it() {
    let desk = with_phone().await;
    let text = desk.dm("qual o meu nome?").await;
    assert_eq!(text, "• Nome preferido: **Leo**");
}

#[tokio::test]
async fn what_can_be_remembered_is_listed_not_searched() {
    let desk = Desk::new();
    let text = desk
        .dm("Que informacoes voce pode guardar sobre mim ?")
        .await;
    assert!(text.starts_with("Posso guardar estas informações sobre você"));
    assert!(desk.answers.seen().is_empty());
}

#[tokio::test]
async fn me_chamo_is_a_full_name() {
    let desk = Desk::new();
    let introduction = "Oi me chamo Leonardo Araujo, pode me chamar de Leo, eu moro no Brasil em \
                        vargem grande";
    let text = desk.dm(introduction).await;
    assert_eq!(desk.saved(FactKind::FullName), ["Leonardo Araujo"]);
    assert_eq!(desk.saved(FactKind::PreferredName), ["Leo"]);
    assert!(text.contains("Nome completo: **Leonardo Araujo**"));
}

#[tokio::test]
async fn a_slash_command_typed_as_text_says_how_to_run_it() {
    for (typed, name) in [
        ("/forget", "**/forget**"),
        ("/schedule list", "**/schedule list**"),
        (" /channels ", "**/channels**"),
    ] {
        let desk = Desk::new();
        let text = desk.dm(typed).await;
        assert!(text.contains(name), "{typed}");
        // No language to go by: both.
        assert!(text.contains("Digite `/`") && text.contains("Type `/`"));
        assert!(desk.answers.seen().is_empty());
    }
}

#[tokio::test]
async fn the_no_answer_reply_is_given_in_portuguese() {
    let desk = Desk::answering(Recording::saying(NOTHING_FOUND));
    let text = desk.dm("o que foi decidido sobre o deploy?").await;
    assert_eq!(
        text,
        "Não encontrei nada sobre isso nas mensagens que você pode ver."
    );
    let english = desk.dm("what was decided about the deploy?").await;
    assert_eq!(english, NOTHING_FOUND);
}

#[test]
fn a_portuguese_name_does_not_make_an_english_question_portuguese() {
    assert_eq!(detect("what's João's email?"), English);
    assert_ne!(detect("João's email is joao@example.com"), Portuguese);
    assert_eq!(detect("não sei"), Portuguese);
}

#[test]
fn portuguese_possessives_agree_with_the_noun() {
    assert_eq!(
        possessive(FactKind::EthWallet, Portuguese),
        "sua carteira Ethereum"
    );
    assert_eq!(possessive(FactKind::Phone, Portuguese), "seu telefone");
    assert_eq!(possessive(FactKind::Phone, English), "your phone number");
}

/// A bare mention has no words to detect; the saved preference decides.
#[test]
fn a_saved_language_preference_is_read_as_a_language() {
    for (saved, language) in [
        (Some("Portuguese"), Portuguese),
        (Some("português"), Portuguese),
        (Some("pt-BR"), Portuguese),
        (Some("English"), English),
        (Some("Klingon"), Unknown),
        (None, Unknown),
    ] {
        assert_eq!(language_named(saved), language, "{saved:?}");
    }
}

/// "adicione um servidor MCP de issues" was unknown, so the refusal reached a Portuguese speaker in
/// English.
#[test]
fn a_portuguese_request_with_only_articles_is_portuguese() {
    assert_eq!(detect("adicione um servidor MCP de issues"), Portuguese);
    assert_eq!(detect("de facto standard for the index"), English);
}
