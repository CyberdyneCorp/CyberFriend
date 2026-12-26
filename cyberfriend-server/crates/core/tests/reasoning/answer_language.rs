//! Answering in the language the question was asked in.
//!
//! From a production reply: asked a whole sentence of Portuguese, the assistant answered in English,
//! listed one command out of six, and named two capabilities by their server identifiers.
use cyberfriend_core::app::{
    language::{Language, detect},
    self_description::{ALERTS, ALWAYS_AVAILABLE, Capabilities, Command, NOTIFICATIONS, Offered},
};

const ALL_TOOLS: [&str; 8] = [
    "wikipedia:search",
    "serpapi:search",
    "chain_balances:wallet_balances",
    "defi_positions:liquidity_positions",
    "context7:query-docs",
    "market_crypto:crypto_price",
    "market_fx:convert",
    "market_index:index_level",
];

fn with_tools(tools: &[&str]) -> Capabilities {
    Capabilities {
        external_tools: tools.iter().map(|&tool| tool.into()).collect(),
        ..Capabilities::default()
    }
}

fn with_commands(commands: Vec<Command>) -> Capabilities {
    Capabilities {
        commands,
        ..with_tools(&ALL_TOOLS)
    }
}

fn described(language: Language) -> String {
    with_tools(&ALL_TOOLS).describe(language, false)
}

#[test]
fn portuguese_is_recognised() {
    for text in [
        "Oque voce pode fazer? Quais as suas funcionalidades e comandos ?",
        "qual o saldo da carteira 0xabc",
        "o que foi decidido sobre o deploy?",
        "resuma a conversa de ontem",
        // No other known word: "quanto" and "tenho" alone carry it.
        "quanto eu tenho no total?",
        "quanto custa o ETH?",
    ] {
        assert_eq!(detect(text), Language::Portuguese, "{text}");
    }
}

#[test]
fn english_is_recognised() {
    for text in [
        "what can you do?",
        "what did people ask me to do today",
        "summarise the discussion in general yesterday",
        "give me the list of commands",
    ] {
        assert_eq!(detect(text), Language::English, "{text}");
    }
}

/// A wrong guess is worse than no instruction.
#[test]
fn nothing_to_go_on_is_unknown_rather_than_a_default() {
    for text in ["ok", "?", "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045", ""] {
        assert_eq!(detect(text), Language::Unknown, "{text}");
        assert!(!detect(text).known(), "{text}");
    }
}

/// "deploy", "commit" and "token" are spelled the same in both languages. Weighing them would answer
/// a Portuguese team in English; not knowing is an acceptable result.
#[test]
fn a_technical_question_is_never_called_english_for_its_nouns() {
    for text in [
        "o deploy do commit quebrou o build?",
        "qual o status do deploy",
        "o token expirou",
    ] {
        assert_ne!(detect(text), Language::English, "{text}");
    }
}

#[test]
fn the_reply_is_written_in_portuguese_when_asked_in_portuguese() {
    let described = described(Language::Portuguese);
    assert!(described.contains("Eu sou o CyberFriend"));
    assert!(described.contains("**Comandos**"));
    assert!(!described.contains("I'm CyberFriend"));
}

#[test]
fn the_reply_is_english_when_asked_in_english() {
    let described = described(Language::English);
    assert!(described.contains("I'm CyberFriend"));
    assert!(described.contains("**Commands**"));
}

#[test]
fn every_command_is_listed() {
    let (in_channel, in_dm) = (
        described(Language::Unknown),
        with_tools(&ALL_TOOLS).describe(Language::Unknown, true),
    );
    for command in ALWAYS_AVAILABLE {
        let shown = if command.offered == Offered::DirectOnly {
            &in_dm
        } else {
            &in_channel
        };
        let name = format!("`/{}`", command.name);
        assert!(shown.contains(&name), "{name}");
    }
}

/// `/connect` takes a key, so Discord lists it in a DM alone.
#[test]
fn a_dm_only_command_is_described_in_a_dm_and_not_in_a_channel() {
    let tools = with_tools(&ALL_TOOLS);
    let describe = |direct| tools.describe(Language::Unknown, direct);
    assert!(describe(true).contains("`/connect`"));
    assert!(!describe(false).contains("`/connect`"));
}

/// Listing a command Discord will not show is worse than omitting one.
#[test]
fn a_switched_off_command_is_not_promised() {
    let describe = |commands| with_commands(commands).describe(Language::Unknown, false);
    let without = ALWAYS_AVAILABLE.to_vec();
    let with = [&ALWAYS_AVAILABLE[..], &[NOTIFICATIONS]].concat();
    assert!(!describe(without).contains("/notifications"));
    assert!(describe(with).contains("/notifications"));
}

/// The name of a server is not a thing anybody can ask for.
#[test]
fn capabilities_are_named_by_what_they_do_not_by_their_server() {
    let described = described(Language::Unknown);
    for server in ["chain_balances", "defi_positions", "serpapi"] {
        assert!(!described.contains(server), "{server}");
    }
    for named in [
        "Balances on Ethereum, Base and Arbitrum",
        "Uniswap v3/v4 liquidity positions",
        "Aave supplies, borrows and health factor",
        "the web (Wikipedia, Google)",
    ] {
        assert!(described.contains(named), "{named}");
    }
}

/// An honest identifier beats omitting a capability entirely.
#[test]
fn an_unknown_server_is_still_named_rather_than_dropped() {
    let described = with_tools(&["somethingnew:tool"]).describe(Language::Unknown, false);
    assert!(described.contains("somethingnew"));
}

#[test]
fn the_alert_commands_are_described_in_both_languages() {
    assert_eq!(ALERTS.map(|c| c.name), ["alert list", "alert delete"]);
    let alerts = Capabilities {
        external_tools: Vec::new(),
        ..with_commands(ALERTS.to_vec())
    };
    let english = alerts.describe(Language::English, false);
    let portuguese = alerts.describe(Language::Portuguese, false);
    for command in ALERTS {
        let line = |text| format!("`/{}` — {text}", command.name);
        assert!(english.contains(&line(command.english)));
        assert!(portuguese.contains(&line(command.portuguese)));
    }
}
