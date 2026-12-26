//! A fixed reply to a Portuguese question is in Portuguese.
//!
//! In production the rule for the language of an answer was a lookup of known English texts at the end
//! of asking, so a fixed reply that was sent from elsewhere, or added without an entry, reached a
//! Portuguese speaker in English. What is compared here is the text Discord received, written out.
use cyberfriend_adapters::discord::formatting::split_message;
use cyberfriend_core::app::language::Language;

use crate::harness::{E2EBot, Edge, GENERAL};

const NOTHING_FOUND: &str = "Não encontrei nada sobre isso nas mensagens que você pode ver.";
const MCP_CHANGE_REFUSAL: &str = "Não consigo adicionar, remover ou mudar servidores MCP pelo chat. Conectar um servidor amplia o que \
     eu alcanço, então isso é feito por um operador no console de administração, onde a mudança é \
     autenticada e registrada.";
const NAME_THE_CHANNEL: &str = "Me diga qual canal resumir, e escolha-o na lista de canais do Discord \
                                para ele chegar como link — como `o que perdi no #general`.";

#[tokio::test]
async fn a_corpus_miss_is_answered_in_portuguese() {
    let bot = E2EBot::start().await;
    let ana = bot.person("Ana").await;

    let turn = bot
        .dm(&ana)
        .say("o que aconteceu com o foguete da equipe de marte?")
        .await;

    assert!(turn.searched, "the question no longer reaches the archive");
    assert_eq!(turn.text(), NOTHING_FOUND);
    turn.assert_portuguese();
}

#[tokio::test]
async fn a_bare_mention_from_a_portuguese_speaker() {
    let bot = E2EBot::start().await;
    let ana = bot.person("Ana").await;
    bot.dm(&ana).say("fale comigo em português").await;
    let facts = bot.facts_of(&ana).await;
    assert!(
        facts.contains_key("preferred_language"),
        "the language was not kept"
    );

    let turn = bot.channel(GENERAL, &ana).say("").await;

    assert!(!turn.searched);
    let described = bot
        .process
        .stack
        .capabilities
        .describe(Language::Portuguese, false);
    assert_eq!(turn.text(), split_message(&described).join("\n"));
    turn.assert_portuguese();
}

#[tokio::test]
async fn a_fixed_refusal_to_a_portuguese_question() {
    let bot = E2EBot::start().await;
    let ana = bot.person("Ana").await;
    let cases = [
        (
            bot.dm(&ana),
            "adicione um servidor MCP de issues",
            MCP_CHANGE_REFUSAL,
        ),
        (
            bot.channel(GENERAL, &ana),
            "resuma o que perdi em #inexistente",
            NAME_THE_CHANNEL,
        ),
    ];
    for (place, question, reply) in cases {
        let turn = place.say(question).await;

        assert_eq!(
            turn.edge(),
            Edge::None,
            "{question:?} no longer gets a fixed reply"
        );
        assert_eq!(turn.text().trim(), reply, "{question:?}");
        turn.assert_portuguese();
    }
}
