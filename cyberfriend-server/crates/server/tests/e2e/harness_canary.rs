//! What the harness itself must notice. A suite that cannot fail proves nothing.
use std::{collections::BTreeSet, fs, path::Path, time::Duration};

use cyberfriend_adapters::{
    http::{HttpClient, Request},
    mcp_client::config::ServerConfig,
};
use cyberfriend_core::app::language::Language;
use serde_json::json;

use crate::{
    discord_wire::TOKEN,
    harness::{
        COFFEE, E2EBot, Edge, GENERAL, LEAD, LEADERSHIP_SECRET, Violation,
        bot::foreign_text,
        web::{FakeWeb, INFURA_HOSTS},
    },
};

const WALLET: &str = "0xa11Ce5d0C4F27B9E6308d1f5a2E4B7C96D0875e0";

#[tokio::test]
async fn a_host_no_fixture_answers_for_is_refused() {
    let web = FakeWeb::empty();
    let answer = web
        .send(Request::get("https://example.com/").unwrap())
        .await;
    assert!(answer.is_err());
    assert_eq!(web.refused.get(), ["example.com"]);
}

/// The provider catches the refusal and answers that the chain could not be reached.
#[tokio::test]
async fn a_provider_that_swallows_an_unscripted_host_still_fails_the_turn() {
    let bot = E2EBot::start().await;
    for host in INFURA_HOSTS {
        bot.web.unscript(host);
    }
    let leo = bot.person("Leo").await;

    let asked = bot
        .dm(&leo)
        .try_say(&format!("Que posicoes no Uniswap temos em {WALLET}"))
        .await;

    let Err(Violation::UnexpectedEgress(hosts)) = asked else {
        panic!("not noticed: {asked:?}")
    };
    assert!(hosts.contains(&"mainnet.infura.io".to_owned()), "{hosts:?}");
}

/// Ingest, a sweep and the console work outside of any turn.
#[tokio::test]
#[should_panic(expected = "outside of a turn: no fixture for [\"example.com\"]")]
async fn a_request_between_two_turns_fails_the_scenario() {
    let bot = E2EBot::start().await;
    let asked = Request::get("https://example.com/").unwrap();
    assert!(bot.web.send(asked).await.is_err());
}

/// The fake Discord answers for the routes the bot is known to use, and for no other.
#[tokio::test]
#[should_panic(expected = "PoisonError")]
async fn a_route_that_this_discord_does_not_have_fails_the_turn() {
    let bot = E2EBot::start().await;
    let elsewhere = format!("{}/guilds/1/emojis", bot.discord.rest_url());
    let request = reqwest::Client::new()
        .get(elsewhere)
        .header("authorization", format!("Bot {TOKEN}"));
    let _ = bot
        .try_turn(async { assert!(request.send().await.is_err()) })
        .await;
}

/// The two edges that are no HTTP client of ours: tool servers and the issuer.
#[tokio::test]
async fn a_tool_server_or_an_issuer_is_never_reached() {
    let bot = E2EBot::start().await;
    let edges = &bot.process.edges;
    let server =
        ServerConfig::new("wiki", "https://wiki.example/mcp", Duration::from_secs(1)).unwrap();

    let opened = bot
        .try_turn(async { assert!(edges.sessions.open(&server).await.is_err()) })
        .await;
    let expected = Violation::UnexpectedEgress(vec!["the MCP server wiki".to_owned()]);
    assert_eq!(opened.unwrap_err(), expected);

    let issuer = edges
        .issuer
        .get("http://issuer.example/", None)
        .await
        .map(|answer| answer.status);
    assert!(issuer.is_err(), "{issuer:?}");
}

/// Python replaced the transport under every client. Nothing can do that to `reqwest`, so the clients
/// that open connections are counted instead: a new one has to become an edge that this harness
/// replaces, or be added here by somebody who has checked that no assembled process builds it.
#[test]
fn every_client_of_the_network_is_built_where_it_can_be_replaced() {
    const KNOWN: [&str; 9] = [
        // Built by `Edges::production` and `Outbound::network`, which no test calls.
        "adapters/src/http.rs",
        "adapters/src/documents/http.rs",
        "adapters/src/mcp_client/http.rs",
        "adapters/src/mcp_client/service_auth.rs",
        "server/src/composition/edges.rs",
        "server/src/entrypoints/admin.rs",
        // Given the address of the fake Discord.
        "adapters/src/discord/rest.rs",
        // Not part of the assembled processes: the fetcher of linked documents, and the health check.
        "adapters/src/documents/external.rs",
        "server/src/entrypoints/probe.rs",
    ];
    fn search(directory: &Path, found: &mut BTreeSet<String>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                search(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let code = fs::read_to_string(&path).unwrap();
                if [
                    "Client::builder(",
                    "Client::new()",
                    "reqwest::get(",
                    "TcpStream::connect",
                ]
                .iter()
                .any(|opens| code.contains(opens))
                {
                    found.insert(path.to_string_lossy().into_owned());
                }
            }
        }
    }
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut found = BTreeSet::new();
    for name in ["core", "adapters", "postgres", "server"] {
        search(&crates.join(name).join("src"), &mut found);
    }
    let known: BTreeSet<String> = KNOWN
        .iter()
        .map(|path| crates.join(path).to_string_lossy().into_owned())
        .collect();
    assert_eq!(found, known);
}

/// The positive control of every scenario that says a secret is not shown: shown to somebody who may
/// read it, it is in the reply, in the prompt and in what the assertions look at.
#[tokio::test]
async fn a_leaked_text_would_be_noticed() {
    let bot = E2EBot::start().await;
    let lead = bot.person_with("Lia", &[LEAD]).await;

    let turn = bot
        .dm(&lead)
        .say("what is the layoffs plan for the reorganisation?")
        .await;

    assert!(turn.searched && bot.chat.saw(LEADERSHIP_SECRET));
    let noticed = std::panic::catch_unwind(|| turn.assert_hides(&[LEADERSHIP_SECRET]));
    assert!(noticed.is_err());
}

#[tokio::test]
async fn a_credential_in_the_log_fails_the_turn() {
    let bot = E2EBot::start().await;

    let logged = bot
        .try_turn(async { tracing::info!(token = TOKEN, "discord.connecting") })
        .await;

    assert!(
        matches!(logged, Err(Violation::SecretLogged(_))),
        "{logged:?}"
    );
}

/// The bot only logs it, and the person sees nothing.
#[tokio::test]
async fn a_handler_that_fails_fails_the_turn() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let channel = bot.discord.direct_channel(leo.id);
    let route = format!("/channels/{channel}/messages");
    bot.discord.fail_next("POST", &route, 403);

    let asked = bot.dm(&leo).try_say("what can you do?").await;

    assert!(
        matches!(asked, Err(Violation::HandlerFailed(_))),
        "{asked:?}"
    );
}

#[tokio::test]
async fn a_command_that_is_not_offered_fails_the_turn() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let refused = bot.dm(&leo).try_slash("index", json!({})).await;
    assert!(
        matches!(refused, Err(Violation::CommandNotOffered { .. })),
        "{refused:?}"
    );
}

/// The bot says /index in a direct message, where Discord does not list it.
#[tokio::test]
async fn a_command_named_where_it_is_not_offered_fails_the_turn() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let turn = bot.dm(&leo).say("what can you do?").await;
    let mut wrong = turn.sent[0].clone();
    bot.check_commands_offered(&wrong).unwrap();

    wrong.content.push_str(" Use `/index` first.");

    let named = bot.check_commands_offered(&wrong);
    let Err(Violation::CommandMentionedButNotOffered { name, .. }) = named else {
        panic!("not noticed: {named:?}")
    };
    assert_eq!(name, "index");
}

#[test]
fn a_line_in_the_wrong_language_is_noticed() {
    let mixed = "Decisões sobre o deploy:\nI couldn't find anything about that in the messages.";
    assert!(foreign_text(mixed, Language::Portuguese).is_some());
    assert!(
        foreign_text(
            "Não encontrei nada sobre isso nas mensagens.",
            Language::English
        )
        .is_some()
    );
    // Subtext and short lines tell nothing of the language.
    let citation = "-# From this server and nowhere else\nOK, tudo bem";
    assert_eq!(foreign_text(citation, Language::Portuguese), None);
}

/// Neither an edge nor the archive is reported for a reply that touched none, and both kinds are told
/// apart when they are touched.
#[tokio::test]
async fn an_answer_is_put_down_to_the_edge_it_came_from() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let general = bot.channel(GENERAL, &leo);

    let archive = general.say("when will the coffee maker be fixed?").await;
    let chain = general.say(&format!("qual o saldo de {WALLET}?")).await;
    let nothing = general.say("what can you do?").await;

    archive.assert_says(&[COFFEE]);
    assert_eq!(
        [archive.edge(), chain.edge(), nothing.edge()],
        [Edge::Corpus, Edge::Chain, Edge::None]
    );
}
