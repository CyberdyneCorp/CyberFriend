//! The fixed replies the answer paths can return, in Portuguese.
//!
//! An answer is written in the language it was asked in. A model answer follows that rule through its
//! prompt; these do not pass through a model. The table is applied once, at the end of an ask, to an
//! answer that *is* one of these texts: a model answer is never rewritten.
//!
//! [`NOTHING_FOUND`] stays a single wording per language: two would make the reply an oracle for
//! content the requester cannot read.
use crate::{
    app::{
        catchup::{CHANNEL_UNAVAILABLE, NAME_THE_CHANNEL, NO_SUMMARY},
        language::Language,
        reasoning::{
            agent_loop::NOTHING_EXTERNAL,
            contract::NOTHING_FOUND,
            service::{
                MARKET_UNAVAILABLE, MCP_CHANGE_REFUSAL, NO_ADVICE, WALLET_ADDRESS_MISSING,
                WALLET_UNAVAILABLE, WHICH_SAVED_WALLET,
            },
        },
    },
    ports::answers::Answer,
};

pub const PORTUGUESE: [(&str, &str); 9] = [
    (
        MCP_CHANGE_REFUSAL,
        "Não consigo adicionar, remover ou mudar servidores MCP pelo chat. Conectar um servidor \
         amplia o que eu alcanço, então isso é feito por um operador no console de administração, \
         onde a mudança é autenticada e registrada.",
    ),
    (
        NAME_THE_CHANNEL,
        "Me diga qual canal resumir, e escolha-o na lista de canais do Discord para ele chegar \
         como link — como `o que perdi no #general`.",
    ),
    (
        CHANNEL_UNAVAILABLE,
        "Não consigo resumir esse canal aqui. Só resumo canais que eu indexo, que você pode ler e \
         que todos que veem esta conversa podem ler — e não vou dizer qual dessas condições falha, \
         nem se o canal existe.",
    ),
    (
        NO_SUMMARY,
        "Houve atividade nesse período, mas não consegui montar um resumo em que eu confie. Me \
         pergunte algo específico sobre ele e eu olho de novo.",
    ),
    (
        NOTHING_FOUND,
        "Não encontrei nada sobre isso nas mensagens que você pode ver.",
    ),
    (
        NOTHING_EXTERNAL,
        "Não consegui uma resposta das fontes externas que alcanço agora.",
    ),
    (
        WALLET_ADDRESS_MISSING,
        "Qual carteira? Me passe o endereço (começa com `0x`) e eu consulto Ethereum, Base e \
         Arbitrum.\n\
         Só consigo consultar um endereço que você digitar aqui - não um que eu encontrei num \
         canal.",
    ),
    (
        WALLET_UNAVAILABLE,
        "Não consegui ler esse endereço agora - os endpoints da blockchain não responderam. Tente \
         de novo em instantes.",
    ),
    (
        MARKET_UNAVAILABLE,
        "Não consegui um valor atual dos dados de mercado agora, e não vou dar um valor antigo nem \
         um preço citado num canal no lugar. Tente de novo em instantes.",
    ),
];

/// Fixed openings, followed by something of this answer's own.
pub const PREFIXES_PORTUGUESE: [(&str, &str); 2] = [
    (
        WHICH_SAVED_WALLET,
        "Você tem várias carteiras salvas, e isto lê uma. Qual? Pergunte de novo com os quatro \
         últimos caracteres dela (como `qual o saldo da minha carteira …1a2b?`), ou com o \
         endereço:",
    ),
    (
        NO_ADVICE,
        "Não dou recomendações de compra, venda ou manter. Aqui está o valor atual, para você \
         decidir:",
    ),
];

/// The answer, with a fixed English reply given in `language`.
pub fn localised(answer: Answer, language: Language) -> Answer {
    if language != Language::Portuguese {
        return answer;
    }
    match in_portuguese(&answer.text) {
        Some(text) => Answer { text, ..answer },
        None => answer,
    }
}

fn in_portuguese(text: &str) -> Option<String> {
    let whole = PORTUGUESE.iter().find(|(english, _)| *english == text);
    if let Some((_, portuguese)) = whole {
        return Some((*portuguese).to_owned());
    }
    PREFIXES_PORTUGUESE
        .iter()
        .find_map(|(english, portuguese)| {
            let rest = text.strip_prefix(english)?;
            Some(format!("{portuguese}{rest}"))
        })
}
