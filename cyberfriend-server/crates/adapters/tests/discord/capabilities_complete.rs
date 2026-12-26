//! "What can you do?" fits Discord, whole sections at a time.
use cyberfriend_adapters::discord::{
    formatting::{DISCORD_MESSAGE_LIMIT, split_message},
    rendering::MAX_ANSWER_CHARS,
};
use cyberfriend_core::{
    app::{
        language::Language::{English, Portuguese},
        self_description::{ALERTS, ALWAYS_AVAILABLE, Capabilities, NOTIFICATIONS, SCHEDULED},
    },
    pytext,
};

/// Everything a deployment can run.
fn everything() -> Capabilities {
    let tools = [
        "chain_balances:wallet_balances",
        "context7:query-docs",
        "defi_positions:defi_positions",
        "defi_positions:lending_positions",
        "defi_positions:liquidity_positions",
        "defi_positions:portfolio_summary",
        "defi_positions:wallet_activity",
        "market_crypto:crypto_price",
        "market_fx:convert",
        "market_index:index_level",
        "serpapi:search",
        "wikipedia:search",
        "wikipedia:summary",
    ];
    let commands = [&ALWAYS_AVAILABLE[..], &[NOTIFICATIONS], &SCHEDULED, &ALERTS];
    Capabilities {
        external_tools: tools.map(str::to_owned).into(),
        commands: commands.concat(),
        personal_facts: true,
        obligations: true,
        voice_questions: true,
        trace_retention_days: Some(90),
    }
}

/// Each section whole in one message, and never clipped as an answer.
#[test]
fn it_fits_discord_and_splits_between_sections() {
    for (language, direct) in [
        (English, true),
        (English, false),
        (Portuguese, true),
        (Portuguese, false),
    ] {
        let described = everything().describe(language, direct);
        assert!(pytext::len(&described) <= MAX_ANSWER_CHARS);
        let messages = split_message(&described);
        assert!(
            messages
                .iter()
                .all(|m| pytext::len(m) <= DISCORD_MESSAGE_LIMIT)
        );
        let sent: Vec<_> = messages.iter().flat_map(|m| m.split("\n\n")).collect();
        let sections: Vec<_> = described.split("\n\n").collect();
        assert_eq!(sent, sections, "{language:?}, direct: {direct}");
    }
}
