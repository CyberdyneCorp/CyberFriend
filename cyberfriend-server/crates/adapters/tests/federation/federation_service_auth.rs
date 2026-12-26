//! Service authentication for a federated server, and the rule for personal tools.
//!
//! The bearer is minted with `client_credentials`, cached, refreshed on expiry and on a 401, and sent
//! on its own server's MCP requests only. Every server here is a real one on this machine.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use cyberfriend_adapters::mcp_client::{
    client::{Failure, connect},
    config::{AllowedTool, ServerConfig},
    service_auth::{
        AuthenticatedSessions, ServiceCredential, ServiceTokenSource, ServiceTokenUnavailable,
        env_name, service_credentials,
    },
    session::{self, SessionFactory, ToolSession},
};
use cyberfriend_core::{
    app::{
        audit::{AuditOutcome, AuditTrail},
        authorization::{ActionOrigin, Arguments, InvocationRequest, Refusal, ToolEffect},
    },
    domain::{
        audience::{Audience, DeliveryMode},
        identity::PersonRef,
    },
};
use serde_json::{Value, json};

use super::{
    servers::{Door, Issuer, ServedIssuer, serve, stateless},
    support::{
        ALICE, FakeSession, Fakes, Logs, Stack, build_stack, config, declared, names, permit,
        read_tool, server,
    },
};

pub const SECRET: &str = "s3cr3t-value";
const ISSUER: &str = "https://auth.example";
const PREFIX: &str = "FEDERATION_AUTH_CYBERWEALTH";

fn cw() -> ServerConfig {
    server("cyberwealth", "https://cw.example/mcp", 5.0)
}

fn other() -> ServerConfig {
    server("issues", "https://issues.example/mcp", 5.0)
}

fn environment() -> Vec<(String, String)> {
    [
        ("ISSUER", ISSUER),
        ("CLIENT_ID", "cyberfriend"),
        ("CLIENT_SECRET", SECRET),
        ("AUDIENCE", "cyberwealth"),
        ("SCOPE", "cyberwealth:intel.read"),
    ]
    .map(|(field, value)| (format!("{PREFIX}_{field}"), value.to_owned()))
    .into()
}

fn environment_with(field: &str, value: &str) -> Vec<(String, String)> {
    let mut environment = environment();
    let key = format!("{PREFIX}_{field}");
    environment.retain(|(name, _)| *name != key);
    environment.push((key, value.to_owned()));
    environment
}

pub fn credential(issuer: &str) -> ServiceCredential {
    ServiceCredential {
        server: "cyberwealth".into(),
        issuer: issuer.into(),
        client_id: "cyberfriend".into(),
        client_secret: SECRET.into(),
        audience: Some("cyberwealth".into()),
        scope: Some("cyberwealth:intel.read".into()),
    }
}

pub fn source(issuer: &ServedIssuer) -> Arc<ServiceTokenSource> {
    Arc::new(ServiceTokenSource::new(credential(issuer.origin())))
}

fn refusal(servers: &[ServerConfig], environment: Vec<(String, String)>) -> String {
    let read = service_credentials(servers, environment);
    let text = read.unwrap_err().to_string();
    assert!(!text.contains(SECRET), "{text}");
    text
}

#[test]
fn a_full_credential_is_read_for_its_server() {
    let found = service_credentials(&[cw(), other()], environment()).unwrap();
    assert_eq!(found, [("cyberwealth".into(), credential(ISSUER))].into());
}

#[test]
fn audience_and_scope_are_optional() {
    let mut environment = environment_with("AUDIENCE", "  ");
    environment.retain(|(name, _)| !name.ends_with("_SCOPE"));
    let found = service_credentials(&[cw()], environment).unwrap();
    assert_eq!(found["cyberwealth"].audience, None);
    assert_eq!(found["cyberwealth"].scope, None);
}

#[test]
fn a_hyphenated_server_is_named_with_underscores() {
    let server = server("cyber-wealth", "https://cw.example/mcp", 5.0);
    assert_eq!(env_name("cyber-wealth"), "CYBER_WEALTH");
    let environment = environment()
        .into_iter()
        .map(|(name, value)| (name.replace("CYBERWEALTH", "CYBER_WEALTH"), value));
    let found = service_credentials(&[server], environment).unwrap();
    assert!(found.keys().eq(["cyber-wealth"]));
}

#[test]
fn no_variables_means_no_credentials() {
    let environment = [("UNRELATED".into(), "x".into())];
    assert!(
        service_credentials(&[cw()], environment)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_credential_for_an_unconfigured_server_is_refused() {
    let one = vec![(format!("{PREFIX}_ISSUER"), ISSUER.into())];
    assert_eq!(
        refusal(&[other()], one),
        "FEDERATION_AUTH_CYBERWEALTH_ISSUER names no configured federation server; the form is \
         FEDERATION_AUTH_<SERVER>_ISSUER|_CLIENT_ID|_CLIENT_SECRET|_AUDIENCE|_SCOPE"
    );
}

#[test]
fn a_half_written_credential_is_refused() {
    for dropped in ["ISSUER", "CLIENT_ID", "CLIENT_SECRET"] {
        assert_eq!(
            refusal(&[cw()], environment_with(dropped, "")),
            format!("service credential for 'cyberwealth' is missing {PREFIX}_{dropped}")
        );
    }
}

#[test]
fn a_plain_http_issuer_is_refused() {
    for issuer in [
        "http://auth.example",
        "http://localhost.evil.example",
        "ftp://localhost",
        "nonsense",
    ] {
        assert_eq!(
            refusal(&[cw()], environment_with("ISSUER", issuer)),
            "service credential for 'cyberwealth': issuer is not https",
            "{issuer}"
        );
    }
}

#[test]
fn a_plain_http_target_is_refused() {
    let server = server("cyberwealth", "http://cw.example/mcp", 5.0);
    assert_eq!(
        refusal(&[server], environment()),
        "server 'cyberwealth' has a service credential but its target is not https"
    );
}

#[test]
fn localhost_may_use_plain_http() {
    let server = server("cyberwealth", "http://127.0.0.1:8000/mcp", 5.0);
    for issuer in ["http://localhost:9000", "http://[::1]:9000"] {
        let environment = environment_with("ISSUER", issuer);
        let found = service_credentials(std::slice::from_ref(&server), environment);
        assert!(found.unwrap().contains_key("cyberwealth"), "{issuer}");
    }
}

#[test]
fn the_secret_is_not_in_the_repr() {
    let credential = credential(ISSUER);
    let source = ServiceTokenSource::new(credential.clone());
    for shown in [format!("{credential:#?}"), format!("{source:#?}")] {
        assert!(shown.contains("cyberfriend"));
        assert!(!shown.contains(SECRET), "{shown}");
    }
}

fn form(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let own = |(name, value): &(&str, &str)| ((*name).to_owned(), (*value).to_owned());
    pairs.iter().map(own).collect()
}

#[tokio::test]
async fn a_token_is_minted_with_client_credentials_audience_and_scope() {
    let issuer = Issuer::default().serve().await;
    assert_eq!(source(&issuer).bearer().await.unwrap(), "token-1");

    let (sent, authorization) = issuer.grants().remove(0);
    let expected = [
        ("grant_type", "client_credentials"),
        ("audience", "cyberwealth"),
        ("scope", "cyberwealth:intel.read"),
    ];
    assert_eq!(sent, form(&expected));
    let basic = STANDARD.encode(format!("cyberfriend:{SECRET}"));
    assert_eq!(authorization.unwrap(), format!("Basic {basic}"));
}

/// RFC 6749 2.3.1.
#[tokio::test]
async fn each_half_of_the_basic_header_is_encoded_first() {
    let issuer = Issuer::default().serve().await;
    let odd = ServiceCredential {
        client_id: "a:b".into(),
        client_secret: "p/w +é".into(),
        ..credential(issuer.origin())
    };
    ServiceTokenSource::new(odd).bearer().await.unwrap();
    let basic = STANDARD.encode("a%3Ab:p%2Fw%20%2B%C3%A9");
    let (_, authorization) = issuer.grants().remove(0);
    assert_eq!(authorization.unwrap(), format!("Basic {basic}"));
}

#[tokio::test]
async fn client_secret_post_when_it_is_all_the_issuer_offers() {
    let issuer = Issuer {
        methods: vec!["client_secret_post"],
        ..Issuer::default()
    };
    let issuer = issuer.serve().await;
    source(&issuer).bearer().await.unwrap();
    let (sent, authorization) = issuer.grants().remove(0);
    assert_eq!(authorization, None);
    for pair in form(&[("client_id", "cyberfriend"), ("client_secret", SECRET)]) {
        assert!(sent.contains(&pair), "{pair:?}");
    }
}

/// A source whose time the test moves.
fn timed(issuer: &ServedIssuer) -> (ServiceTokenSource, impl Fn(u64) + use<>) {
    let now = Arc::new(Mutex::new(Duration::from_secs(1000)));
    let read = now.clone();
    let source = ServiceTokenSource::with_monotonic(
        credential(issuer.origin()),
        Arc::new(move || *read.lock().unwrap()),
    );
    let advance = move |seconds| *now.lock().unwrap() += Duration::from_secs(seconds);
    (source, advance)
}

#[tokio::test]
async fn a_token_is_reused_until_its_expiry_margin() {
    let issuer = Issuer::default().serve().await;
    let (source, advance) = timed(&issuer);
    assert_eq!(source.bearer().await.unwrap(), "token-1");
    advance(3600 - 61);
    assert_eq!(source.bearer().await.unwrap(), "token-1");
    assert_eq!(issuer.grants().len(), 1);

    advance(2); // Inside the 60 s margin.
    assert_eq!(source.bearer().await.unwrap(), "token-2");
}

#[tokio::test]
async fn a_missing_expires_in_gets_a_short_default_lifetime() {
    for expires_in in [None, Some(json!("3600")), Some(Value::Null)] {
        let issuer = Issuer {
            expires_in,
            ..Issuer::default()
        };
        let issuer = issuer.serve().await;
        let (source, advance) = timed(&issuer);
        source.bearer().await.unwrap();
        advance(239);
        assert_eq!(source.bearer().await.unwrap(), "token-1");
        advance(61);
        assert_eq!(source.bearer().await.unwrap(), "token-2");
    }
}

#[tokio::test]
async fn invalidating_the_cached_token_mints_another() {
    let issuer = Issuer::default().serve().await;
    let source = source(&issuer);
    let stale = source.bearer().await.unwrap();
    source.invalidate("some-other-token").await;
    assert_eq!(source.bearer().await.unwrap(), stale);
    source.invalidate(&stale).await;
    assert_eq!(source.bearer().await.unwrap(), "token-2");
}

/// One fetch at a time: calls that start together share the token.
#[tokio::test]
async fn concurrent_calls_mint_one_token() {
    let issuer = Issuer::default().serve().await;
    let source = source(&issuer);
    let (first, second) = tokio::join!(source.bearer(), source.bearer());
    assert_eq!(first.unwrap(), second.unwrap());
    assert_eq!(issuer.grants().len(), 1);
}

async fn unavailable(issuer: &ServedIssuer) -> ServiceTokenUnavailable {
    source(issuer).bearer().await.unwrap_err()
}

#[tokio::test]
async fn a_refused_grant_raises_and_logs_neither_secret_nor_token() {
    let logs = Logs::capture();
    let issuer = Issuer {
        refuse: true,
        ..Issuer::default()
    };
    let refused = unavailable(&issuer.serve().await).await;
    assert_eq!(
        refused.to_string(),
        "cyberwealth: token refused (invalid_client)"
    );
    let text = logs.text();
    assert!(text.contains("federation.service_token.refused"), "{text}");
    let basic = STANDARD.encode(format!("cyberfriend:{SECRET}"));
    for secret in [SECRET, &basic] {
        assert!(!text.contains(secret), "logged {secret}");
        assert!(!format!("{refused:?}").contains(secret));
    }
}

#[tokio::test]
async fn discovery_naming_another_issuer_is_refused() {
    let issuer = Issuer {
        named: Some("https://evil.example"),
        ..Issuer::default()
    };
    let issuer = issuer.serve().await;
    assert_eq!(
        unavailable(&issuer).await.reason,
        "discovery names a different issuer"
    );
    assert!(issuer.grants().is_empty());
}

#[tokio::test]
async fn an_unreachable_issuer_raises_unavailable() {
    // Nothing listens on a port that was just released.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let source = ServiceTokenSource::new(credential(&origin));
    assert_eq!(
        source.bearer().await.unwrap_err().reason,
        "issuer unreachable"
    );
}

/// The secret goes to the endpoint the issuer named, and does not follow a redirect.
#[tokio::test]
async fn the_token_endpoint_cannot_redirect_the_secret() {
    let elsewhere = serve(axum::Router::new(), Door::open()).await;
    let issuer = Issuer {
        redirect: Some(format!("{}/steal", elsewhere.origin)),
        ..Issuer::default()
    };
    let issuer = issuer.serve().await;
    assert_eq!(
        unavailable(&issuer).await.reason,
        "token refused (http 307)"
    );
    assert!(elsewhere.seen().is_empty());
}

fn intel_and_search() -> Vec<AllowedTool> {
    vec![
        declared("cyberwealth", "intel_server_info", ToolEffect::ReadOnly),
        declared("issues", "search", ToolEffect::ReadOnly),
    ]
}

#[tokio::test]
async fn the_bearer_is_set_and_a_401_is_retried_once_with_a_fresh_token() {
    for challenge in [false, true] {
        let issuer = Issuer::default().serve().await;
        let door = Door::accepting(["token-1", "token-2"], challenge);
        let cw = serve(stateless(), door.clone()).await;
        let sessions = AuthenticatedSessions::new([source(&issuer)]);
        let session = sessions
            .open(&server("cyberwealth", &cw.mcp(), 5.0))
            .await
            .unwrap();
        let before = cw.seen().len();

        door.revoke("token-1");
        let info = session
            .call_tool("intel_server_info", &Arguments::new())
            .await;
        assert_eq!(info.unwrap().text, "CyberWealth MCP 1.0");
        let sent = cw.authorizations().split_off(before);
        let expected = ["Bearer token-1", "Bearer token-2"].map(|b| Some(b.to_owned()));
        assert_eq!(sent, expected, "challenge: {challenge}");
    }
}

#[tokio::test]
async fn a_second_401_is_returned_rather_than_retried_again() {
    for challenge in [false, true] {
        let issuer = Issuer::default().serve().await;
        let door = Door::accepting(["token-1"], challenge);
        let cw = serve(stateless(), door.clone()).await;
        let sessions = AuthenticatedSessions::new([source(&issuer)]);
        let session = sessions
            .open(&server("cyberwealth", &cw.mcp(), 5.0))
            .await
            .unwrap();
        let before = cw.seen().len();

        door.revoke("token-1");
        let refused = session
            .call_tool("intel_server_info", &Arguments::new())
            .await;
        let refused = refused.unwrap_err();
        assert_eq!(cw.seen().len(), before + 2, "challenge: {challenge}");
        for shown in [format!("{refused:#}"), format!("{refused:?}")] {
            assert!(!shown.contains("token-"), "{shown}");
        }
    }
}

#[tokio::test]
async fn a_real_mcp_server_sees_the_bearer_and_the_other_server_does_not() {
    let issuer = Issuer::default().serve().await;
    let cw = serve(stateless(), Door::accepting(["token-1"], false)).await;
    let elsewhere = serve(stateless(), Door::open()).await;
    let config = config(
        vec![
            server("cyberwealth", &cw.mcp(), 5.0),
            server("issues", &elsewhere.mcp(), 5.0),
        ],
        vec![
            declared("cyberwealth", "intel_server_info", ToolEffect::ReadOnly),
            declared("issues", "search_issues", ToolEffect::ReadOnly),
        ],
    );
    let sessions = AuthenticatedSessions::new([source(&issuer)]);
    let federation = connect(config, &sessions, None).await.unwrap();
    assert_eq!(
        federation.registration().names(),
        names(["cyberwealth:intel_server_info", "issues:search_issues"])
    );
    let permit = permit(&federation, "cyberwealth:intel_server_info");
    let result = federation.call(&permit, &Arguments::new(), None).await;
    assert!(result.ok());
    assert_eq!(result.text, "CyberWealth MCP 1.0");
    assert!(!result.personal);

    let sent = cw.authorizations();
    assert!(!sent.is_empty());
    assert!(
        sent.iter()
            .all(|sent| sent.as_deref() == Some("Bearer token-1"))
    );
    let sent = elsewhere.authorizations();
    assert!(!sent.is_empty() && sent.iter().all(Option::is_none));
    // The issuer never got the bearer it minted, and minted one for everything.
    assert_eq!(issuer.grants().len(), 1);
    let discovery = &issuer.served.seen()[0];
    assert_eq!(discovery.authorization, None);
}

#[tokio::test]
async fn an_issuer_that_refuses_leaves_the_server_unreachable_not_the_boot() {
    let issuer = Issuer {
        refuse: true,
        ..Issuer::default()
    };
    let issuer = issuer.serve().await;
    let cw = serve(stateless(), Door::open()).await;
    let search = Arc::new(FakeSession::offering([read_tool("search", "")]));
    let fallback = Arc::new(Fakes::new([("issues", &search)]));
    let config = config(
        vec![server("cyberwealth", &cw.mcp(), 5.0), other()],
        intel_and_search(),
    );
    let sessions = AuthenticatedSessions::with_fallback([source(&issuer)], fallback.clone());
    let federation = connect(config, &sessions, None).await.unwrap();
    assert_eq!(
        federation.registration().unreachable_servers,
        ["cyberwealth"]
    );
    assert_eq!(federation.registration().names(), names(["issues:search"]));
    assert_eq!(*fallback.opened.lock().unwrap(), ["issues"]);
    // Without a token nothing is sent, not even a request without one.
    assert!(cw.seen().is_empty());
}

#[tokio::test]
async fn the_session_reads_visibility_from_structured_content() {
    let issuer = Issuer::default().serve().await;
    let cw = serve(stateless(), Door::open()).await;
    let session: Arc<dyn ToolSession> = AuthenticatedSessions::new([source(&issuer)])
        .open(&server("cyberwealth", &cw.mcp(), 5.0))
        .await
        .unwrap();
    let mine = session.call_tool("my_context", &Arguments::new()).await;
    let mine = mine.unwrap();
    assert!(mine.personal);
    assert_eq!(mine.text, "Household: Silva");
    let intel = session
        .call_tool("intel_server_info", &Arguments::new())
        .await;
    assert!(!intel.unwrap().personal);
}

fn ask(tool: &str, direct: bool) -> InvocationRequest {
    InvocationRequest {
        private: direct,
        direct,
        ..InvocationRequest::new(
            ALICE.clone(),
            "what is my household",
            format!("cyberwealth:{tool}"),
            Arguments::new(),
            ActionOrigin::RequesterRequest,
        )
    }
}

async fn personal_stack(response: Option<(&'static str, &str)>) -> (Stack, Arc<FakeSession>) {
    let session = Arc::new(FakeSession {
        responses: response
            .into_iter()
            .map(|(tool, text)| (tool, text.to_owned()))
            .collect(),
        ..FakeSession::offering([
            read_tool("my_context", ""),
            read_tool("intel_server_info", ""),
        ])
    });
    let allowlist = ["my_context", "intel_server_info"]
        .map(|tool| declared("cyberwealth", tool, ToolEffect::ReadOnly));
    let stack = build_stack(cw(), allowlist.into(), &session).await.unwrap();
    (stack, session)
}

fn last_outcome(stack: &Stack) -> AuditOutcome {
    stack.audit.entries().last().unwrap().outcome
}

#[test]
fn a_my_tool_is_personal_and_an_intel_tool_is_not() {
    assert!(AllowedTool::new("cyberwealth", "my_context").personal());
    assert!(!AllowedTool::new("cyberwealth", "intel_server_info").personal());
}

#[tokio::test]
async fn a_personal_tool_is_refused_in_a_channel_without_calling_the_server() {
    let (stack, session) = personal_stack(None).await;
    assert!(permit(&stack.federation, "cyberwealth:my_context").personal);
    let request = ask("my_context", false);
    let outcome = stack.invoker.invoke(&request, &stack.offer_all()).await;
    assert_eq!(
        outcome.unwrap().decision.refusal,
        Some(Refusal::PersonalOutsideDirect)
    );
    assert!(session.call_names().is_empty());
    assert_eq!(last_outcome(&stack), AuditOutcome::Refused);
}

/// Private but not direct: the rule is direct messages only.
#[tokio::test]
async fn an_ephemeral_reply_is_not_a_dm() {
    let (stack, session) = personal_stack(None).await;
    let request = InvocationRequest {
        private: true,
        ..ask("my_context", false)
    };
    let outcome = stack.invoker.invoke(&request, &stack.offer_all()).await;
    assert_eq!(
        outcome.unwrap().decision.refusal,
        Some(Refusal::PersonalOutsideDirect)
    );
    assert!(session.call_names().is_empty());
}

#[tokio::test]
async fn a_personal_tool_is_answered_in_a_dm() {
    let answer = "[personal] Household: Silva";
    let (stack, _) = personal_stack(Some(("my_context", answer))).await;
    let request = ask("my_context", true);
    let outcome = stack.invoker.invoke(&request, &stack.offer_all()).await;
    let outcome = outcome.unwrap();
    assert!(outcome.invoked());
    assert_eq!(outcome.result.unwrap().text, answer);
}

#[tokio::test]
async fn a_personal_result_from_any_tool_is_withheld_in_a_channel() {
    let balance = "[personal] balance 1,234.00 BRL";
    let (stack, session) = personal_stack(Some(("intel_server_info", balance))).await;
    let request = ask("intel_server_info", false);
    let outcome = stack.invoker.invoke(&request, &stack.offer_all()).await;
    let outcome = outcome.unwrap();

    assert_eq!(session.call_names(), ["intel_server_info"]);
    assert!(!outcome.invoked());
    assert_eq!(outcome.evidence(), None);
    assert!(!format!("{outcome:?}").contains("1,234.00"));
    let result = outcome.result.unwrap();
    assert_eq!(result.failure, Some(Failure::PersonalWithheld));
    assert_eq!(result.text, "");
    assert_eq!(
        result.notice().unwrap(),
        "cyberwealth returned personal data, which is only shown in a DM."
    );
    assert_eq!(last_outcome(&stack), AuditOutcome::Refused);
}

#[tokio::test]
async fn a_public_intel_result_is_used_in_a_channel() {
    let (stack, _) = personal_stack(Some(("intel_server_info", "CyberWealth MCP 1.0"))).await;
    let request = ask("intel_server_info", false);
    let outcome = stack.invoker.invoke(&request, &stack.offer_all()).await;
    let outcome = outcome.unwrap();
    assert!(outcome.invoked());
    assert_eq!(
        outcome.result.unwrap().attribution(),
        "cyberwealth (intel_server_info)"
    );
}

#[test]
fn is_personal() {
    let cases = [
        ("[personal] Household: Silva", None, true),
        ("  [personal] leading space", None, true),
        (
            "Household: Silva",
            Some(json!({"visibility": "personal"})),
            true,
        ),
        (
            "CyberWealth MCP 1.0",
            Some(json!({"visibility": "public"})),
            false,
        ),
        ("mentions [personal] later", None, false),
        ("plain", None, false),
        ("a list", Some(json!(["visibility", "personal"])), false),
    ];
    for (text, structured, expected) in cases {
        let personal = session::is_personal(text, structured.as_ref());
        assert_eq!(personal, expected, "{text}");
    }
}

/// A session factory that must not be reached.
struct Unused;

#[async_trait]
impl SessionFactory for Unused {
    async fn open(&self, server: &ServerConfig) -> anyhow::Result<Arc<dyn ToolSession>> {
        anyhow::bail!("{} was opened without its credential", server.name)
    }
}

#[tokio::test]
async fn a_credentialled_server_never_uses_the_plain_factory() {
    let issuer = Issuer::default().serve().await;
    let cw = serve(stateless(), Door::accepting(["token-1"], false)).await;
    let sessions = AuthenticatedSessions::with_fallback([source(&issuer)], Arc::new(Unused));
    let opened = sessions.open(&server("cyberwealth", &cw.mcp(), 5.0)).await;
    assert!(opened.is_ok());
}

#[test]
fn only_a_dm_audience_is_direct() {
    let audience = |mode| Audience {
        mode,
        members: [PersonRef::new("discord", 1)].into(),
        readable_channels: [].into(),
        destination: None,
    };
    assert!(audience(DeliveryMode::DirectMessage).is_direct());
    assert!(!audience(DeliveryMode::Ephemeral).is_direct());
    assert!(!audience(DeliveryMode::PublicChannel).is_direct());
}
