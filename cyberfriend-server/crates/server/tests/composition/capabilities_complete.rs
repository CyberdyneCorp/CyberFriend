//! That a setting takes its feature out of the process, and out of "what can you do?" with it.
//!
//! What the description says of each feature is tested in the core file of this name.
use cyberfriend_adapters::discord::formatting::split_message;
use cyberfriend_core::{
    app::{
        language::Language::{English, Portuguese},
        self_description::{ALERTS, ALWAYS_AVAILABLE, Capabilities, NOTIFICATIONS, SCHEDULED},
    },
    pytext,
};
use cyberfriend_server::composition::{build_federation, deployment_capabilities};

use crate::support::{FakeSession, edges_with, read_tool, settings};

const EVERYTHING: [(&str, &str); 17] = [
    ("WALLET_TOOLS_ENABLED", "true"),
    ("INFURA_KEY", "infura"),
    ("MARKET_TOOLS_ENABLED", "true"),
    ("WEB_TOOLS_ENABLED", "true"),
    ("SERPAPI_KEY", "serp"),
    ("ALERTS_ENABLED", "true"),
    ("SCHEDULED_TASKS_ENABLED", "true"),
    ("NOTIFICATIONS_ENABLED", "true"),
    ("ASK_EXTRACTION_ENABLED", "true"),
    ("VOICE_QUESTIONS_ENABLED", "true"),
    ("MEDIA_API_KEY", "media"),
    (
        "FEDERATION_SERVERS",
        "context7=https://mcp.context7.com/mcp",
    ),
    ("FEDERATION_TOOL_ALLOWLIST", "context7:query-docs:ro"),
    ("TRACING_ENABLED", "true"),
    ("LANGFUSE_HOST", "https://langfuse.example"),
    ("LANGFUSE_PUBLIC_KEY", "pk"),
    ("LANGFUSE_SECRET_KEY", "sk"),
];

const WALLETS: [&str; 6] = [
    "chain_balances:wallet_balances",
    "defi_positions:defi_positions",
    "defi_positions:lending_positions",
    "defi_positions:liquidity_positions",
    "defi_positions:portfolio_summary",
    "defi_positions:wallet_activity",
];
const MARKETS: [&str; 3] = [
    "market_crypto:crypto_price",
    "market_fx:convert",
    "market_index:index_level",
];
const WEB: [&str; 3] = ["serpapi:search", "wikipedia:search", "wikipedia:summary"];

/// What the process would describe with `changes`: settings, registered tools, capabilities.
async fn capabilities(changes: &[(&str, &str)]) -> Capabilities {
    let settings = settings(&[&EVERYTHING[..], changes].concat());
    let docs = FakeSession::offering([read_tool("query-docs", "library documentation")]);
    let edges = edges_with("context7", &docs);
    let tools = build_federation(&settings, &edges, None, None)
        .await
        .unwrap();
    let tools = tools.map(|tools| tools.federation.registration().names());
    let names = tools.unwrap_or_default().into_iter().collect();
    deployment_capabilities(&settings, names, true)
}

fn everything() -> Capabilities {
    let mut tools = [&WALLETS[..], &["context7:query-docs"], &MARKETS, &WEB].concat();
    tools.sort_unstable();
    Capabilities {
        external_tools: tools.into_iter().map(str::to_owned).collect(),
        commands: [&ALWAYS_AVAILABLE[..], &[NOTIFICATIONS], &SCHEDULED, &ALERTS].concat(),
        personal_facts: true,
        obligations: true,
        voice_questions: true,
        trace_retention_days: Some(90),
    }
}

#[tokio::test]
async fn a_switch_removes_its_feature_and_nothing_else() {
    assert_eq!(capabilities(&[]).await, everything());
    type Removes = fn(&mut Capabilities);
    let switches: [(&[(&str, &str)], Removes); 11] = [
        (&[("WALLET_TOOLS_ENABLED", "false")], |on| {
            on.external_tools.retain(|tool| !WALLETS.contains(&&**tool));
        }),
        (&[("INFURA_KEY", "")], |on| {
            on.external_tools.retain(|tool| !WALLETS.contains(&&**tool));
            on.commands.retain(|command| !ALERTS.contains(command));
        }),
        (&[("MARKET_TOOLS_ENABLED", "false")], |on| {
            on.external_tools.retain(|tool| !MARKETS.contains(&&**tool));
        }),
        (&[("WEB_TOOLS_ENABLED", "false")], |on| {
            on.external_tools.retain(|tool| !WEB.contains(&&**tool));
        }),
        (
            &[
                ("FEDERATION_SERVERS", ""),
                ("FEDERATION_TOOL_ALLOWLIST", ""),
            ],
            |on| {
                on.external_tools
                    .retain(|tool| tool != "context7:query-docs");
            },
        ),
        (&[("ALERTS_ENABLED", "false")], |on| {
            on.commands.retain(|command| !ALERTS.contains(command));
        }),
        (&[("SCHEDULED_TASKS_ENABLED", "false")], |on| {
            on.commands.retain(|command| !SCHEDULED.contains(command));
        }),
        (&[("NOTIFICATIONS_ENABLED", "false")], |on| {
            on.commands.retain(|command| *command != NOTIFICATIONS);
        }),
        (&[("VOICE_QUESTIONS_ENABLED", "false")], |on| {
            on.voice_questions = false
        }),
        (&[("ASK_EXTRACTION_ENABLED", "false")], |on| {
            on.obligations = false
        }),
        (&[("TRACING_ENABLED", "false")], |on| {
            on.trace_retention_days = None
        }),
    ];
    for (changes, removes) in switches {
        let mut left = everything();
        removes(&mut left);
        assert_eq!(capabilities(changes).await, left, "{changes:?}");
    }
}

/// Split between paragraphs into messages Discord takes, each section whole in one of them.
#[tokio::test]
async fn it_fits_discord_and_splits_between_sections() {
    let on = capabilities(&[]).await;
    for (language, direct) in [
        (English, true),
        (English, false),
        (Portuguese, true),
        (Portuguese, false),
    ] {
        let described = on.describe(language, direct);
        assert!(pytext::len(&described) <= 6000, "{language:?}");
        let sections: Vec<_> = described.split("\n\n").collect();
        let messages = split_message(&described);
        assert!(messages.iter().all(|message| pytext::len(message) <= 2000));
        let sent: Vec<_> = messages.iter().flat_map(|m| m.split("\n\n")).collect();
        assert_eq!(sent, sections, "{language:?} {direct}");
    }
}
