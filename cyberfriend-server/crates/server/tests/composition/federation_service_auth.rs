//! Where the per-server credentials come from, and what a bad one costs.
//!
//! How a bearer is minted, sent and refreshed is tested with the adapters.
use std::{collections::HashMap, fs, process::Command, sync::Arc};

use cyberfriend_adapters::mcp_client::session::RemoteSessions;
use cyberfriend_core::{
    app::{
        ask::conversation_location,
        memory::{PUBLIC_SOURCE_SYSTEMS, answer_provenance},
        reasoning::{
            agent_loop::ReasoningLoop, fixed::CorrectiveDriver, service::LoopPath,
            verdicts::Verdict,
        },
    },
    domain::audience::DeliveryMode,
    domain::identity::ChannelRef,
    ports::{
        answers::{Answer, Citation},
        memory::Recollection,
    },
    testing::{
        reasoning::{
            CitingSynthesizer, FakePlanner, FakeRetrieval, ScriptedCritic, evidence, question,
        },
        tool_surface::ScriptedSurface,
    },
};
use cyberfriend_server::{
    composition::{Edges, build_federation},
    config::federation_auth_environment,
};

use crate::{
    servers::{Door, Issuer, serve, stateless},
    support::{ALICE, GENERAL, capture_logs, channel, edges, events, logged, settings},
};

const SECRET: &str = "s3cr3t-value";

fn credential(issuer: &str) -> HashMap<String, String> {
    [
        ("ISSUER", issuer),
        ("CLIENT_ID", "cyberfriend"),
        ("CLIENT_SECRET", SECRET),
        ("AUDIENCE", "cyberwealth"),
        ("SCOPE", "cyberwealth:intel.read"),
    ]
    .map(|(field, value)| {
        (
            format!("FEDERATION_AUTH_CYBERWEALTH_{field}"),
            value.to_owned(),
        )
    })
    .into()
}

#[tokio::test]
async fn build_federation_sends_the_bearer_from_the_environment() {
    let issuer = Issuer::default().serve().await;
    let cw = serve(stateless(), Door::accepting(["token-1"], false)).await;
    let edges = Edges {
        sessions: Arc::new(RemoteSessions),
        federation_auth: credential(issuer.origin()),
        ..edges()
    };
    let servers = format!("cyberwealth={}", cw.mcp());
    let settings = settings(&[
        ("FEDERATION_SERVERS", &servers),
        (
            "FEDERATION_TOOL_ALLOWLIST",
            "cyberwealth:intel_server_info:ro",
        ),
    ]);
    let tools = build_federation(&settings, &edges, None, None)
        .await
        .unwrap()
        .unwrap();
    let names = tools.federation.registration().names();
    assert_eq!(names, ["cyberwealth:intel_server_info".to_owned()].into());
    let sent = cw.authorizations();
    assert!(!sent.is_empty());
    assert!(
        sent.iter()
            .all(|sent| sent.as_deref() == Some("Bearer token-1")),
        "{sent:?}"
    );
}

/// The credential names cyberwealth, which is not configured.
async fn misnamed(web: &str) -> (Option<std::collections::BTreeSet<String>>, String) {
    let edges = Edges {
        federation_auth: credential("https://auth.example"),
        ..edges()
    };
    let settings = settings(&[
        ("FEDERATION_SERVERS", "issues=https://issues.example/mcp"),
        ("FEDERATION_TOOL_ALLOWLIST", "issues:search:ro"),
        ("WEB_TOOLS_ENABLED", web),
    ]);
    capture_logs();
    let tools = build_federation(&settings, &edges, None, None)
        .await
        .unwrap();
    let log = logged();
    assert!(!log.contains(SECRET), "{log}");
    let refused = events(&log, "composition.federation.service_auth_misconfigured");
    assert_eq!(refused[0]["dropped"], r#"["issues"]"#);
    assert_eq!(refused[0]["level"], "ERROR");
    (
        tools.map(|tools| tools.federation.registration().names()),
        log,
    )
}

#[tokio::test]
async fn a_bad_credential_drops_the_remote_servers_with_an_error() {
    // issues was the only server, and nothing local is on.
    assert!(misnamed("false").await.0.is_none());
}

/// A refused credential costs the remote servers it was for, not Wikipedia.
#[tokio::test]
async fn a_bad_credential_keeps_the_local_tools() {
    let names = misnamed("true").await.0.unwrap();
    assert!(names.contains("wikipedia:search"), "{names:?}");
    assert!(
        !names.iter().any(|name| name.starts_with("issues:")),
        "{names:?}"
    );
}

const INNER: &str = "CYBERFRIEND_TEST_DOTENV";

/// Runs itself again in a process with those variables: this one's environment is shared by every
/// test in it.
#[test]
fn the_process_environment_supplies_credentials_over_dotenv() {
    if let Ok(file) = std::env::var(INNER) {
        let found = federation_auth_environment(file.as_ref()).unwrap();
        let expected = [
            ("FEDERATION_AUTH_CYBERWEALTH_CLIENT_ID", "from-process"),
            ("FEDERATION_AUTH_CYBERWEALTH_CLIENT_SECRET", SECRET),
            ("FEDERATION_AUTH_CYBERWEALTH_AUDIENCE", "cyberwealth"),
        ];
        assert_eq!(
            found,
            expected.map(|(k, v)| (k.to_owned(), v.to_owned())).into()
        );
        return;
    }
    let directory = std::env::temp_dir().join(format!("cyberfriend-dotenv-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let file = directory.join(".env");
    let text = "FEDERATION_AUTH_CYBERWEALTH_CLIENT_ID=from-dotenv\n\
                FEDERATION_AUTH_CYBERWEALTH_AUDIENCE=cyberwealth\n\
                DISCORD_TOKEN=not-a-federation-key\n";
    fs::write(&file, text).unwrap();
    let name = "federation_service_auth::the_process_environment_supplies_credentials_over_dotenv";
    let inner = Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture"])
        .env(INNER, &file)
        .env("FEDERATION_AUTH_CYBERWEALTH_CLIENT_ID", "from-process")
        .env("FEDERATION_AUTH_CYBERWEALTH_CLIENT_SECRET", SECRET)
        .env("FEDERATION_SERVERS", "not-a-federation-key-either")
        .output()
        .unwrap();
    fs::remove_dir_all(&directory).unwrap();
    let output = String::from_utf8_lossy(&inner.stdout);
    assert!(
        inner.status.success() && output.contains("1 passed"),
        "{output}"
    );
}

// --- what CyberWealth said is not kept -----------------------------------------------------------

#[test]
fn cyberwealth_is_not_a_public_source() {
    assert!(!PUBLIC_SOURCE_SYSTEMS.contains(&"cyberwealth"));
}

#[test]
fn a_turn_resting_on_cyberwealth_is_not_remembered() {
    let there = ChannelRef::new("cyberwealth", 0);
    let mut citation = Citation::corpus(
        there.clone(),
        0,
        "cyberwealth (intel_server_info)",
        "CyberWealth MCP 1.0",
        "",
    );
    citation.source_system = "cyberwealth".into();
    let answer = Answer {
        citations: vec![citation],
        ..Answer::new("CyberWealth MCP 1.0")
    };
    let location = conversation_location(&ALICE, GENERAL, false);
    let consulted = [channel(GENERAL), there].into();
    let kept = answer_provenance(&location, &answer, &consulted, &Recollection::default());
    assert_eq!(kept, None);
}

#[tokio::test]
async fn the_loop_marks_a_dm_run_direct_and_a_channel_run_not() {
    for (mode, direct) in [
        (DeliveryMode::DirectMessage, true),
        (DeliveryMode::PublicChannel, false),
    ] {
        let surface = Arc::new(ScriptedSurface::default());
        let retrieval = FakeRetrieval::serving([vec![evidence(1)]]);
        let critic = ScriptedCritic::saying(&[Verdict::Sufficient]);
        let run = ReasoningLoop::new(
            CorrectiveDriver::new(retrieval, critic),
            FakePlanner::planning(&["what is in the tracker"]),
            Arc::new(CitingSynthesizer::default()),
        );
        let mut asked = question("what did the issue tracker say about deploys");
        asked.audience.mode = mode;
        run.with_tools(surface.clone())
            .run(&asked, true)
            .await
            .unwrap();
        let calls = surface.invocations.get();
        let marked: Vec<_> = calls.iter().map(|call| call.direct).collect();
        assert_eq!(marked, [direct], "{mode:?}");
    }
}
