//! Every feature a deployment runs is in "what can you do?", and only those.
//!
//! The description once named voice and `/alert` conditionally and nothing else: decisions, catch-up,
//! wallet activity, the portfolio and most personal facts were live and unmentioned. The table is the
//! guard: each row is what a switch removes and the phrase that must go with it, in both languages.
//! That a setting removes exactly this from the process is tested with composition.
use chrono_tz::Tz;
use cyberfriend_core::app::{
    alert_intent::alert_intent,
    catchup::catch_up_request,
    language::Language::{self, English, Portuguese},
    routing::{decision_question, fact_intent, obligation_question, self_description_question},
    self_description::{ALERTS, ALWAYS_AVAILABLE, Capabilities, NOTIFICATIONS, SCHEDULED},
};

use crate::support::{
    capabilities::{examples, section},
    utc,
};

const LANGUAGES: [Language; 2] = [English, Portuguese];

/// What a deployment runs without.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Without {
    Wallet,
    /// No Infura key: neither the wallet tools nor the alerts that read a chain.
    WalletAndAlerts,
    Market,
    Web,
    Remote,
    Alerts,
    Scheduled,
    Voice,
    Notifications,
    Extraction,
    Tracing,
}

const WALLET_TOOLS: [&str; 6] = [
    "chain_balances:wallet_balances",
    "defi_positions:defi_positions",
    "defi_positions:lending_positions",
    "defi_positions:liquidity_positions",
    "defi_positions:portfolio_summary",
    "defi_positions:wallet_activity",
];
const MARKET_TOOLS: [&str; 3] = [
    "market_crypto:crypto_price",
    "market_fx:convert",
    "market_index:index_level",
];
const WEB_TOOLS: [&str; 3] = ["serpapi:search", "wikipedia:search", "wikipedia:summary"];
const REMOTE_TOOLS: [&str; 1] = ["context7:query-docs"];

/// Everything on, as Python's composition builds it.
fn everything() -> Capabilities {
    let mut external_tools = [&WALLET_TOOLS[..], &REMOTE_TOOLS, &MARKET_TOOLS, &WEB_TOOLS]
        .concat()
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    external_tools.sort();
    let commands = [&ALWAYS_AVAILABLE[..], &[NOTIFICATIONS], &SCHEDULED, &ALERTS];
    Capabilities {
        external_tools,
        commands: commands.concat(),
        personal_facts: true,
        obligations: true,
        voice_questions: true,
        trace_retention_days: Some(90),
    }
}

fn without_tools(mut on: Capabilities, tools: &[&str]) -> Capabilities {
    on.external_tools
        .retain(|tool| !tools.contains(&tool.as_str()));
    on
}

fn without_commands(mut on: Capabilities, prefix: &str) -> Capabilities {
    on.commands
        .retain(|command| !command.name.starts_with(prefix));
    on
}

fn switched_off(without: Without) -> Capabilities {
    let on = everything();
    match without {
        Without::Wallet => without_tools(on, &WALLET_TOOLS),
        Without::WalletAndAlerts => without_commands(without_tools(on, &WALLET_TOOLS), "alert"),
        Without::Market => without_tools(on, &MARKET_TOOLS),
        Without::Web => without_tools(on, &WEB_TOOLS),
        Without::Remote => without_tools(on, &REMOTE_TOOLS),
        Without::Alerts => without_commands(on, "alert"),
        Without::Scheduled => without_commands(on, "schedule"),
        Without::Notifications => without_commands(on, "notifications"),
        Without::Voice => Capabilities {
            voice_questions: false,
            ..on
        },
        Without::Extraction => Capabilities {
            obligations: false,
            ..on
        },
        Without::Tracing => Capabilities {
            trace_retention_days: None,
            ..on
        },
    }
}

/// What it adds in English and in Portuguese; `None` where it is not offered in Portuguese at all.
type Phrases = (&'static str, Option<&'static str>);

#[rustfmt::skip]
const ROWS: [(Without, Phrases); 28] = [
    (Without::Wallet, ("Balances on Ethereum, Base and Arbitrum", Some("Saldos na Ethereum, Base e Arbitrum"))),
    (Without::Wallet, ("Uniswap v3/v4", Some("Uniswap v3/v4"))),
    (Without::Wallet, ("Aave supplies, borrows and health factor", Some("Depósitos, empréstimos e health factor no Aave"))),
    (Without::Wallet, ("how much do I have in total?", Some("quanto eu tenho no total?"))),
    (Without::Wallet, ("what did my wallet do this week?", Some("o que minha carteira fez essa semana?"))),
    (Without::Wallet, (
        "Ask about an address you type, or about your saved wallets.",
        Some("Pergunte sobre um endereço que você digitar, ou sobre suas carteiras salvas."),
    )),
    (Without::WalletAndAlerts, ("Balances on Ethereum", Some("Saldos na Ethereum"))),
    (Without::Market, ("Bitcoin and Ether prices", Some("Bitcoin e do Ether"))),
    (Without::Market, ("the S&P 500", Some("o S&P 500"))),
    (Without::Market, ("currency conversion", Some("conversão de moedas"))),
    (Without::Market, (
        "Live sources only, never a price somebody mentioned in a channel.",
        Some("Só fontes ao vivo, nunca um preço que alguém mencionou num canal."),
    )),
    (Without::Market, (
        "I don't recommend buying, selling or holding anything.",
        Some("não recomendo comprar, vender nem manter nada."),
    )),
    (Without::Web, ("the web (Wikipedia, Google)", Some("a web (Wikipedia, Google)"))),
    (Without::Alerts, ("**Alerts**", Some("**Alertas**"))),
    (Without::Alerts, ("tell me when my LP goes out of range", Some("me avisa quando meu LP ficar fora do range"))),
    (Without::Alerts, ("within 10% of the range edge", Some("a 10% da borda do range"))),
    (Without::Alerts, (
        "alert me if my health factor drops below 1.3",
        Some("me avisa se o health factor cair abaixo de 1,3"),
    )),
    (Without::Alerts, ("tell me when BTC goes above 100k", Some("avisa quando o BTC passar de 100k"))),
    (Without::Alerts, (
        "Ask in words and press Confirm; I send you a direct message when one fires.",
        Some("Peça com palavras e aperte Confirmar; eu te mando uma mensagem direta quando um disparar."),
    )),
    (Without::Alerts, ("`/alert list`", Some("`/alert list`"))),
    (Without::Scheduled, ("`/schedule create`", Some("`/schedule create`"))),
    (Without::Scheduled, ("when each last ran", Some("quando cada uma rodou pela última vez"))),
    (Without::Remote, ("library documentation (Context7)", Some("documentação de bibliotecas (Context7)"))),
    (Without::Voice, ("send me a voice message", Some("me mande um áudio"))),
    (Without::Notifications, ("`/notifications`", Some("`/notifications`"))),
    // English only: the obligation route does not recognise Portuguese.
    (Without::Extraction, ("what do I need to do?", None)),
    (Without::Extraction, ("what did people ask me today?", None)),
    (Without::Tracing, (
        "Your questions and my answers are recorded for up to 90 days, and CyberFriend admins can \
         read them. Use `/privacy` to see how many are kept or to delete them.",
        Some("Suas perguntas e minhas respostas ficam registradas por até 90 dias, e os \
              administradores do CyberFriend podem lê-las. Use `/privacy` para ver quantas estão \
              guardadas ou apagá-las."),
    )),
];

/// Every kind a person can save, and every direct-only kind in the privacy note.
#[rustfmt::skip]
const FACTS: [Phrases; 14] = [
    ("what to call you", Some("como quer ser chamado")),
    ("full name", Some("nome completo")),
    ("email", Some("e-mail")),
    ("phone", Some("telefone")),
    ("home address", Some("telefone, endereço")),
    ("birth date", Some("data de nascimento")),
    ("preferred language", Some("idioma preferido")),
    ("ETH and BTC wallets (several of each)", Some("carteiras ETH e BTC (várias de cada)")),
    ("Several in one message", Some("Várias de uma vez")),
    ("what do you know about me?", Some("o que você sabe sobre mim?")),
    ("forget my phone", Some("esqueça meu telefone")),
    ("what's my CyberWealth key?", Some("qual é a minha chave do CyberWealth?")),
    ("forget my CyberWealth key", Some("esqueça minha chave do CyberWealth")),
    (
        "Your contact details, address, birth date and wallets are only shown to you, in a direct \
         message.",
        Some("Seus contatos, endereço, data de nascimento e carteiras só são mostrados para você, \
              numa mensagem direta."),
    ),
];

/// No switch in this process: always described. Decisions are offered without extraction too: those
/// already logged are still read, and a question the log has nothing for falls back to retrieval.
#[rustfmt::skip]
const ALWAYS: [Phrases; 5] = [
    ("I cite the messages I used", Some("cito as mensagens que usei")),
    ("what did I miss in #infra?", Some("o que eu perdi no #general?")),
    ("what did Ana say about pricing yesterday?", Some("o que o João disse sobre o preço ontem?")),
    ("what did we decide about the deploy?", Some("o que decidimos sobre o deploy?")),
    ("I only cite what everyone there can read", Some("eu só cito o que todos ali podem ler")),
];

fn phrase((english, portuguese): Phrases, language: Language) -> Option<&'static str> {
    if language == Portuguese {
        portuguese
    } else {
        Some(english)
    }
}

/// Whether the description carries every one of these phrases, or none of them.
fn describes(
    described: &str,
    rows: impl IntoIterator<Item = Phrases>,
    language: Language,
    all: bool,
) {
    for row in rows {
        let Some(expected) = phrase(row, language) else {
            continue;
        };
        assert_eq!(
            described.contains(expected),
            all,
            "{language:?}: {expected}"
        );
    }
}

fn rows() -> impl Iterator<Item = Phrases> {
    ROWS.into_iter().map(|(_, phrases)| phrases)
}

#[test]
fn everything_on_describes_every_feature() {
    for language in LANGUAGES {
        let described = everything().describe(language, true);
        let every = rows().chain(FACTS).chain(ALWAYS);
        describes(&described, every, language, true);
    }
}

#[test]
fn a_feature_switched_off_is_not_described() {
    for language in LANGUAGES {
        for (without, phrases) in ROWS {
            let described = switched_off(without).describe(language, true);
            describes(&described, [phrases], language, false);
        }
    }
}

#[test]
fn personal_facts_are_offered_only_where_they_are_kept() {
    let capabilities = Capabilities {
        personal_facts: false,
        ..everything()
    };
    for language in LANGUAGES {
        let described = capabilities.describe(language, false);
        describes(&described, FACTS, language, false);
    }
}

#[test]
fn nothing_switched_on_still_describes_the_conversations() {
    let capabilities = Capabilities {
        obligations: false,
        ..Capabilities::default()
    };
    for language in LANGUAGES {
        let described = capabilities.describe(language, false);
        describes(&described, ALWAYS, language, true);
        describes(&described, rows(), language, false);
    }
}

// --- every example is one the bot routes ---------------------------------------

/// What the full description offers as examples under each language's heading.
fn offered(headings: [&str; 2]) -> impl Iterator<Item = (Language, Vec<String>)> {
    LANGUAGES
        .into_iter()
        .zip(headings)
        .map(|(language, heading)| {
            let described = everything().describe(language, true);
            (language, examples(&described, heading))
        })
}

#[test]
fn every_alert_example_makes_an_alert() {
    for (_, examples) in offered(["Alerts", "Alertas"]) {
        assert_eq!(examples.len(), 4);
        for example in examples {
            assert!(alert_intent(&example, &[]).is_some(), "{example}");
        }
    }
}

#[test]
fn every_fact_example_is_a_fact_request() {
    for (_, examples) in offered(["About you", "Sobre você"]) {
        assert_eq!(examples.len(), 5);
        for example in examples {
            assert!(fact_intent(&example).is_some(), "{example}");
        }
    }
}

#[test]
fn the_conversation_examples_reach_their_routes() {
    let now = utc("2026-09-01T12:00:00Z");
    for (_, examples) in offered(["Conversations", "Conversas"]) {
        assert!(catch_up_request(&examples[1]).is_some(), "{}", examples[1]);
        let decision = decision_question(&examples[3], now, Tz::UTC);
        assert!(decision.is_some(), "{}", examples[3]);
    }
}

/// Portuguese has none, because the route does not recognise it yet. If a section is added, its
/// examples land here and must route.
#[test]
fn every_obligation_example_reaches_the_obligation_route() {
    for (language, examples) in offered(["What's asked of you", "O que pediram a você"]) {
        assert!(!examples.is_empty() || language == Portuguese);
        for example in examples {
            assert!(obligation_question(&example).is_some(), "{example}");
        }
    }
}

#[test]
fn portuguese_does_not_offer_the_obligation_questions() {
    let described = everything().describe(Portuguese, true);
    assert!(section(&described, "O que pediram a você").is_none());
    // The route the section would have promised: still English only.
    assert!(obligation_question("o que eu preciso fazer?").is_none());
}

#[test]
fn a_direct_message_is_not_told_to_ask_in_a_direct_message() {
    for (language, hint) in [
        (English, "Ask me in a direct message for your full view."),
        (
            Portuguese,
            "Me pergunte numa mensagem direta para buscar em tudo o que você pode ler.",
        ),
    ] {
        assert!(!everything().describe(language, true).contains(hint));
        assert!(everything().describe(language, false).ends_with(hint));
    }
}

#[test]
fn the_question_itself_is_recognised() {
    for text in ["o que você pode fazer?", "what can you do?"] {
        assert!(self_description_question(text), "{text}");
    }
}
