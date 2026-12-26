//! The federation screen: validate before accepting, and confirm before widening.
//!
//! Every test here is about refusing something. This is the surface that decides what the agent may
//! reach outside CyberFriend, and the failures it prevents all look like configuration that was
//! accepted and then failed somewhere else.
use std::sync::Arc;

use cyberfriend_adapters::mcp_client::{
    config::{AllowedTool, DEFAULT_TIMEOUT, FederationConfig, FederationLimits, ServerConfig},
    registry::{ServerDiscovery, register},
};
use cyberfriend_core::{admin::audit::ChangeKind, app::authorization::ToolEffect};
use cyberfriend_server::{
    admin::handlers::federation::{CONNECTION_FAILED, SessionProbe, effect_for},
    composition::{build_federation_config, parse_allowed_tool},
    config::Settings,
};
use serde_json::{Value, json};

use crate::{
    browser::Answer,
    console::{Offers, Setup, TestConsole, by_key, tool},
};

const SERVERS: &str = "/api/federation/servers";
const ALLOWLIST: &str = "/api/federation/allowlist";

fn issues() -> Offers {
    let offered = vec![
        tool("search_issues", ToolEffect::ReadOnly),
        tool("create_issue", ToolEffect::Mutating),
        tool("sync", ToolEffect::Undetermined),
    ];
    Offers::from([("issues".into(), offered)])
}

fn issues_and_wiki(name: &str, effect: ToolEffect) -> Offers {
    let mut offers = issues();
    offers.insert("wiki".into(), vec![tool(name, effect)]);
    offers
}

async fn offering(offers: Offers) -> TestConsole {
    let setup = Setup {
        offers,
        ..Setup::default()
    };
    setup.build().await
}

async fn servers(console: &TestConsole) -> Value {
    console.get(SERVERS).send().await.json()
}

async fn add_wiki(console: &TestConsole) -> Answer {
    let wiki = json!({"name": "wiki", "target": "https://wiki.internal/mcp"});
    console.post(SERVERS, &wiki).send().await
}

fn entry(server: &str, tool: &str, read_only: bool) -> Value {
    json!({"server": server, "tool": tool, "read_only": read_only})
}

fn confirmed(server: &str, tool: &str, confirmation: &str) -> Value {
    let mut body = entry(server, tool, false);
    body["confirm_tool_name"] = json!(confirmation);
    body
}

async fn allow(console: &TestConsole, body: &Value) -> Answer {
    console.post(ALLOWLIST, body).send().await
}

// --- reporting what a server offers ------------------------------------

#[tokio::test]
async fn listing_servers_probes_them_and_reports_what_they_offer() {
    let console = offering(issues()).await;
    let rows = servers(&console).await;
    assert_eq!(console.probe.calls.get(), ["issues"]);
    assert_eq!(rows[0]["name"], "issues");
    assert_eq!(rows[0]["reachable"], true);
    let tools = by_key(&rows[0]["tools"], "name");
    let names: Vec<_> = tools.keys().collect();
    assert_eq!(names, ["create_issue", "search_issues", "sync"]);
}

#[tokio::test]
async fn an_unreachable_server_is_reported_rather_than_hidden() {
    let rows = servers(&offering(Offers::new()).await).await;
    assert_eq!(rows[0]["reachable"], false);
    assert_eq!(rows[0]["failure"], "connection refused");
    assert_eq!(rows[0]["tools"], json!([]));
}

/// The console must not turn the server's own annotation into something that looks like a
/// determination.
#[tokio::test]
async fn a_servers_claim_to_be_read_only_is_shown_as_a_claim() {
    let offered = vec![tool("sync", ToolEffect::ReadOnly)];
    let console = offering(Offers::from([("issues".into(), offered)])).await;
    let sync = &servers(&console).await[0]["tools"][0];
    assert_eq!(sync["claims_read_only"], true);
    assert_eq!(sync["effect"], "undetermined");
    assert_eq!(sync["mutates"], true);
}

#[tokio::test]
async fn a_tool_the_operator_declared_read_only_reads_as_read_only() {
    let rows = servers(&offering(issues()).await).await;
    let tools = by_key(&rows[0]["tools"], "name");
    // `search_issues:ro` is in the harness's environment.
    assert_eq!(tools["search_issues"]["effect"], "read_only");
    assert_eq!(tools["search_issues"]["allowlisted"], true);
    assert_eq!(tools["sync"]["allowlisted"], false);
}

/// A screen that disagreed with the registry would be believed. The rule is copied, so this keeps
/// the copy honest: what the registry permits is compared with what the console shows.
#[test]
fn the_console_and_the_registry_agree_on_every_effect() {
    let registered = |entry: &AllowedTool, advertised| {
        let target = "https://issues.internal/mcp";
        let server = ServerConfig::new("issues", target, DEFAULT_TIMEOUT).unwrap();
        let limits = FederationLimits::default();
        let config = FederationConfig::new(vec![server], vec![entry.clone()], limits).unwrap();
        let discovery = ServerDiscovery {
            name: "issues".into(),
            outcome: Ok(vec![tool("sync", advertised)]),
        };
        let registration = register(&config, &[discovery]).unwrap();
        registration.tools[0].permit.effect
    };
    let effects = [
        ToolEffect::ReadOnly,
        ToolEffect::Mutating,
        ToolEffect::Undetermined,
    ];
    for declared in [None, Some(ToolEffect::ReadOnly), Some(ToolEffect::Mutating)] {
        for advertised in effects {
            let entry = AllowedTool {
                effect: declared,
                ..AllowedTool::new("issues", "sync")
            };
            let shown = effect_for(Some(&entry), advertised);
            let permitted = registered(&entry, advertised);
            assert_eq!(shown, permitted, "{declared:?} {advertised:?}");
        }
    }
    // And with no entry at all, which the registry cannot express.
    for advertised in effects {
        let undeclared = registered(&AllowedTool::new("issues", "sync"), advertised);
        assert_eq!(effect_for(None, advertised), undeclared, "{advertised:?}");
    }
}

// --- adding a server ---------------------------------------------------

#[tokio::test]
async fn a_server_that_cannot_be_reached_is_refused_not_stored() {
    let console = offering(issues()).await;
    let answer = add_wiki(&console).await;
    assert_eq!(answer.status, 400);
    assert!(
        answer.error().contains("could not be reached"),
        "{}",
        answer.text
    );
    assert!(!console.value("federation_servers").await.contains("wiki"));
    let refused = console.kinds(ChangeKind::Refused).await;
    assert_eq!(refused, ["federation_servers"]);
}

#[tokio::test]
async fn a_reachable_server_is_stored_and_its_tools_reported() {
    let console = offering(issues_and_wiki("search", ToolEffect::ReadOnly)).await;
    let answer = add_wiki(&console).await;
    assert_eq!(answer.status, 200);
    assert_eq!(answer.json()["server"]["tools"][0]["name"], "search");
    let stored = console.value("federation_servers").await;
    assert!(
        stored.contains("wiki=https://wiki.internal/mcp"),
        "{stored}"
    );
    // Discovery is not registration: nothing was allowed by adding it.
    let allowed = console.value("federation_tool_allowlist").await;
    assert_eq!(allowed, "issues:search_issues:ro");
}

#[tokio::test]
async fn a_duplicate_server_is_refused() {
    let console = offering(issues()).await;
    let again = json!({"name": "issues", "target": "https://elsewhere/mcp"});
    let answer = console.post(SERVERS, &again).send().await;
    assert_eq!(answer.status, 409);
}

/// The setting is one row split on whitespace and commas. A target with either reads back as two
/// entries, which surfaces hours later as a server that cannot be reached.
#[tokio::test]
async fn a_target_that_would_not_survive_storage_is_refused() {
    let console = offering(issues()).await;
    let body = json!({"name": "wiki", "target": "https://wiki/mcp?a=1,2"});
    let answer = console.post(SERVERS, &body).send().await;
    assert_eq!(answer.status, 400);
    assert!(answer.error().contains("commas"), "{}", answer.text);
}

/// Storing that would leave configuration the agent cannot start with.
#[tokio::test]
async fn removing_a_server_whose_tools_are_allowlisted_is_refused() {
    let console = offering(issues()).await;
    let answer = console
        .delete("/api/federation/servers/issues")
        .send()
        .await;
    assert_eq!(answer.status, 409);
    assert!(
        answer.error().contains("issues:search_issues"),
        "{}",
        answer.text
    );
    assert!(console.value("federation_servers").await.contains("issues"));
}

#[tokio::test]
async fn removing_an_unused_server_works() {
    let console = offering(issues()).await;
    let entry = "/api/federation/allowlist/issues/search_issues";
    console.delete(entry).send().await;
    let answer = console
        .delete("/api/federation/servers/issues")
        .send()
        .await;
    assert_eq!(answer.status, 200);
    assert_eq!(console.value("federation_servers").await, "");
}

// --- the allowlist -----------------------------------------------------

#[tokio::test]
async fn a_tool_no_configured_server_offers_is_refused() {
    let console = offering(issues()).await;
    let answer = allow(&console, &entry("issues", "delete_everything", true)).await;
    assert_eq!(answer.status, 400);
    assert!(answer.error().contains("does not offer"), "{}", answer.text);
    let allowed = console.value("federation_tool_allowlist").await;
    assert!(!allowed.contains("delete_everything"));
    let refused = console.kinds(ChangeKind::Refused).await;
    assert_eq!(refused, ["federation_tool_allowlist"]);
}

#[tokio::test]
async fn a_tool_on_a_server_that_is_not_configured_is_refused() {
    let console = offering(issues()).await;
    let answer = allow(&console, &entry("wiki", "search", true)).await;
    assert_eq!(answer.status, 400);
    assert!(
        answer.error().contains("not a configured server"),
        "{}",
        answer.text
    );
}

/// Reachable and missing is a startup error; unreachable is degradation. The console cannot tell the
/// difference without an answer.
#[tokio::test]
async fn a_tool_cannot_be_allowlisted_while_its_server_is_unreachable() {
    let console = offering(Offers::new()).await;
    let answer = allow(&console, &entry("issues", "sync", true)).await;
    assert_eq!(answer.status, 400);
    assert!(
        answer.error().contains("could not be reached"),
        "{}",
        answer.text
    );
}

#[tokio::test]
async fn a_read_only_tool_is_an_ordinary_change() {
    let console = offering(issues()).await;
    let answer = allow(&console, &entry("issues", "sync", true)).await;
    assert_eq!(answer.status, 200);
    let allowed = console.value("federation_tool_allowlist").await;
    assert!(allowed.contains("issues:sync:ro"), "{allowed}");
    assert!(console.kinds(ChangeKind::Escalation).await.is_empty());
}

#[tokio::test]
async fn a_mutating_tool_without_a_matching_confirmation_is_refused() {
    let cases = [
        ("absent", None),
        ("empty", Some("")),
        ("another tool", Some("sync")),
        ("another qualified", Some("issues:sync")),
        ("typo", Some("create_issu")),
        ("generic", Some("yes")),
    ];
    for (case, confirmation) in cases {
        let console = offering(issues()).await;
        let body = match confirmation {
            Some(typed) => confirmed("issues", "create_issue", typed),
            None => entry("issues", "create_issue", false),
        };
        let answer = allow(&console, &body).await;
        assert_eq!(answer.status, 400, "{case}");
        assert!(
            answer.error().contains("confirm"),
            "{case}: {}",
            answer.text
        );
        let allowed = console.value("federation_tool_allowlist").await;
        assert!(!allowed.contains("create_issue"), "{case}");
        let refused = console.kinds(ChangeKind::Refused).await;
        assert_eq!(refused, ["federation_tool_allowlist"], "{case}");
    }
}

#[tokio::test]
async fn a_confirmed_mutating_tool_is_enabled_and_recorded_as_an_escalation() {
    for confirmation in ["create_issue", "issues:create_issue"] {
        let console = offering(issues()).await;
        let body = confirmed("issues", "create_issue", confirmation);
        assert_eq!(allow(&console, &body).await.status, 200, "{confirmation}");
        let allowed = console.value("federation_tool_allowlist").await;
        assert!(
            allowed.contains("issues:create_issue:enable-mutation"),
            "{allowed}"
        );

        let entries = console.recorded().await;
        let mut escalations = entries.iter().filter(|e| e.kind == ChangeKind::Escalation);
        let escalation = escalations.next().unwrap();
        assert!(escalations.next().is_none());
        let setting = "federation_tool_allowlist:issues:create_issue";
        assert_eq!(escalation.setting, setting);
        assert_eq!(escalation.operator, "ana");
        assert_eq!(escalation.before.as_deref(), Some("not enabled"));
        let after = escalation.after.as_deref().unwrap();
        assert!(after.contains("may change state on issues"), "{after}");
    }
}

/// The other half of the grant. Without a holder the agent refuses to start.
#[tokio::test]
async fn a_mutating_tool_nobody_can_spend_is_refused() {
    let console = offering(issues_and_wiki("edit", ToolEffect::Mutating)).await;
    add_wiki(&console).await;
    let answer = allow(&console, &confirmed("wiki", "edit", "edit")).await;
    assert_eq!(answer.status, 400);
    assert!(
        answer.error().contains("nobody holds a credential"),
        "{}",
        answer.text
    );
    let allowed = console.value("federation_tool_allowlist").await;
    assert!(!allowed.contains("wiki:edit"));
}

/// The declaration does not win here, so the console says what will happen.
#[tokio::test]
async fn declaring_a_tool_read_only_that_the_server_says_writes_warns() {
    let console = offering(issues()).await;
    let answer = allow(&console, &entry("issues", "create_issue", true)).await;
    assert_eq!(answer.status, 200);
    let warning = answer.json()["warning"].as_str().unwrap().to_owned();
    assert!(warning.contains("refuse to call it"), "{warning}");
}

#[tokio::test]
async fn the_allowlist_distinguishes_tools_that_may_change_things() {
    let console = offering(issues()).await;
    let body = confirmed("issues", "create_issue", "create_issue");
    allow(&console, &body).await;
    let rows = by_key(&console.get(ALLOWLIST).send().await.json(), "tool");
    assert_eq!(rows["create_issue"]["mutation_enabled"], true);
    assert_eq!(rows["create_issue"]["credential"], "per_requester");
    assert_eq!(rows["search_issues"]["mutation_enabled"], false);
}

#[tokio::test]
async fn revoking_a_tool_removes_it() {
    let console = offering(issues()).await;
    let path = "/api/federation/allowlist/issues/search_issues";
    assert_eq!(console.delete(path).send().await.status, 200);
    assert_eq!(console.value("federation_tool_allowlist").await, "");
    assert_eq!(console.get(ALLOWLIST).send().await.json(), json!([]));
}

#[tokio::test]
async fn revoking_a_tool_that_is_not_allowlisted_is_a_404() {
    let console = offering(issues()).await;
    let answer = console.delete("/api/federation/allowlist/issues/nothing");
    assert_eq!(answer.send().await.status, 404);
}

// --- what the console writes, the agent must be able to load -----------

/// The agent refuses a tool naming an unconfigured server, an enabled mutation nobody can spend, and
/// a malformed entry. Fed the console's own output, it must start.
#[tokio::test]
async fn everything_the_console_stores_loads_as_the_agents_own_config() {
    let console = offering(issues_and_wiki("search", ToolEffect::ReadOnly)).await;
    add_wiki(&console).await;
    allow(&console, &entry("wiki", "search", true)).await;
    let body = confirmed("issues", "create_issue", "create_issue");
    allow(&console, &body).await;

    let stored = [
        (
            "FEDERATION_SERVERS",
            console.value("federation_servers").await,
        ),
        (
            "FEDERATION_TOOL_ALLOWLIST",
            console.value("federation_tool_allowlist").await,
        ),
        (
            "FEDERATION_CREDENTIAL_HOLDERS",
            console.value("federation_credential_holders").await,
        ),
    ];
    let required = [
        ("DISCORD_TOKEN", "t"),
        ("DISCORD_GUILD_ID", "1"),
        ("DATABASE_URL", "postgresql://u:p@h/d"),
        ("LLM_API_KEY", "k"),
    ];
    let required = required.map(|(name, value)| (name, value.to_owned()));
    let environ = required.into_iter().chain(stored);
    let environ = environ
        .map(|(name, value)| (name.to_owned(), value))
        .collect::<Vec<_>>();
    let settings = Settings::from_variables(environ).unwrap();
    // Refuses a mutation nobody can spend, too.
    let config = build_federation_config(&settings).unwrap().unwrap();

    let mut names: Vec<_> = config.servers().iter().map(|s| s.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["issues", "wiki"]);
    let entries = config.allowlist().iter();
    let mutating: Vec<_> = entries.filter(|e| e.mutation_enabled).collect();
    assert_eq!(mutating.len(), 1);
    assert_eq!(mutating[0].qualified_name(), "issues:create_issue");
}

#[tokio::test]
async fn what_the_console_writes_parses_back_into_the_same_entry() {
    let console = offering(issues()).await;
    let body = confirmed("issues", "create_issue", "create_issue");
    allow(&console, &body).await;
    let written = console.value("federation_tool_allowlist").await;
    let entries = written
        .split_whitespace()
        .map(|word| parse_allowed_tool(word).unwrap());
    let entries: Vec<_> = entries.collect();
    let names: Vec<_> = entries.iter().map(AllowedTool::qualified_name).collect();
    assert_eq!(names, ["issues:search_issues", "issues:create_issue"]);
    assert_eq!(entries[1].effect, Some(ToolEffect::Mutating));
}

// --- a credential pasted into a name box -------------------------------

/// Shaped like a real access token on purpose: it satisfies the grammar of a tool name, so only
/// refusing to repeat it keeps it out of the record.
const PASTED: &str = "ghp_REALTOKEN_abcdef123456";

/// Asserts that a refusal repeats `pasted` neither in its answer nor in the record.
async fn assert_not_kept(console: &TestConsole, answer: &Answer, pasted: &str, case: &str) {
    assert_eq!(answer.status, 400, "{case}");
    assert!(!answer.text.contains(pasted), "{case}: {}", answer.text);
    for entry in console.audit().await {
        assert!(!entry.to_string().contains(pasted), "{case}: {entry}");
    }
}

/// The change record is append-only, so a secret that reaches it is one nobody can delete.
#[tokio::test]
async fn a_credential_pasted_into_the_allowlist_is_refused_without_being_kept() {
    let cases = [
        ("tool box", entry("issues", PASTED, true)),
        ("server box", entry(PASTED, "search_issues", true)),
        ("mutating", confirmed("issues", PASTED, PASTED)),
    ];
    for (case, body) in cases {
        let console = offering(issues()).await;
        let answer = allow(&console, &body).await;
        assert_not_kept(&console, &answer, PASTED, case).await;
        let refused = console.kinds(ChangeKind::Refused).await;
        assert_eq!(refused.len(), 1, "{case}: the attempt is still recorded");
        let allowed = console.value("federation_tool_allowlist").await;
        assert!(!allowed.contains(PASTED), "{case}");
    }
}

/// The unreachable branch refuses before anything has recognised the name.
#[tokio::test]
async fn a_credential_pasted_while_the_server_is_unreachable_is_not_kept() {
    let console = offering(Offers::new()).await;
    let answer = allow(&console, &entry("issues", PASTED, true)).await;
    assert_not_kept(&console, &answer, PASTED, "unreachable").await;
    assert_eq!(console.kinds(ChangeKind::Refused).await.len(), 1);
}

/// A lowercase hexadecimal key is a valid server name, so the charset stops only one of these.
#[tokio::test]
async fn a_credential_pasted_into_the_server_name_is_not_echoed_back() {
    for name in [PASTED, "a3f9c1b0d7e24f6890ab5c3d1e7f2048"] {
        let console = offering(issues()).await;
        let body = json!({"name": name, "target": "https://issues.internal/mcp"});
        let answer = console.post(SERVERS, &body).send().await;
        assert_not_kept(&console, &answer, name, name).await;
    }
}

#[tokio::test]
async fn a_credential_in_a_delete_path_is_not_echoed_back() {
    let console = offering(issues()).await;
    for path in ["allowlist/issues", "servers"] {
        let answer = console.delete(&format!("/api/federation/{path}/{PASTED}"));
        let answer = answer.send().await;
        assert_eq!(answer.status, 404, "{path}");
        assert!(!answer.text.contains(PASTED), "{path}");
    }
}

/// The probe the console runs in production: a server that is not there is an answer, not a failure.
/// The answer is recorded for good, so it does not repeat the target.
#[tokio::test]
async fn the_probe_reports_a_server_that_is_not_there() {
    use cyberfriend_adapters::mcp_client::session::RemoteSessions;
    use cyberfriend_server::admin::handlers::services::ServerProbe;

    let unused = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = unused.local_addr().unwrap();
    let target = format!("http://user:{PASTED}@{address}/mcp?key={PASTED}");
    drop(unused);
    let server = ServerConfig::new("gone", target, std::time::Duration::from_secs(5)).unwrap();
    let found = SessionProbe::new(Arc::new(RemoteSessions))
        .probe(&server)
        .await;
    assert_eq!(found.name, "gone");
    assert_eq!(found.outcome.unwrap_err(), CONNECTION_FAILED);
}
