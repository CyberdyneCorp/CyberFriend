//! The transport against real servers of each shape, and where a credential may not go.
use std::{collections::BTreeSet, sync::Arc};

use axum::{
    Router,
    http::{Method, StatusCode},
    response::Redirect,
    routing::any,
};
use cyberfriend_adapters::mcp_client::{
    client::connect,
    config::{AllowedTool, ServerConfig},
    personal_auth::{KeyedSessionFactory, KeyedSessions},
    service_auth::AuthenticatedSessions,
    session::{RemoteSessions, SessionFactory, ToolSession},
};
use serde_json::json;
use tracing_subscriber::filter::LevelFilter;

use super::{
    federation_service_auth::{SECRET, source},
    servers::{
        Door, Issuer, Served, redirecting, repeating, serve, stateless, stateless_2025,
        strict_sessions, with_sessions,
    },
    support::{Logs, arguments, config, names, server},
};

const KEY: &str = "cwk_0123456789abcdef0123456789abcdef";
const BEARER: &str = "Bearer cwk_0123456789abcdef0123456789abcdef";

async fn exercise(session: &dyn ToolSession) {
    let tools = session.list_tools().await.unwrap();
    let listed: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(listed.len(), 5, "{listed:?}");
    for query in ["auth", "login"] {
        let sent = arguments(json!({"q": query}));
        let result = session.call_tool("search_issues", &sent).await.unwrap();
        assert_eq!(result.text, format!("issue matching {query}\nsecond line"));
    }
    let mine = session.call_tool("my_context", &arguments(json!({}))).await;
    assert!(mine.unwrap().personal);
    session.close().await;
}

/// Uses a server from connecting to closing, with a key, and returns its record.
async fn used(app: Router) -> Served {
    let served = serve(app, Door::accepting([KEY], true)).await;
    let session = KeyedSessions
        .open(&server("probe", &served.mcp(), 5.0), KEY)
        .await;
    exercise(session.unwrap().as_ref()).await;
    let sent = served.authorizations();
    assert!(!sent.is_empty());
    assert!(
        sent.iter().all(|sent| sent.as_deref() == Some(BEARER)),
        "a request went without the bearer: {:?}",
        served.seen()
    );
    served
}

/// Mnemosyne's shape: `mcp-session-id` is never given, and GET is refused.
#[tokio::test]
async fn a_stateless_server_is_used_without_a_session() {
    for app in [stateless(), stateless_2025()] {
        let served = used(app).await;
        assert!(served.seen().iter().all(|seen| seen.session.is_none()));
        let get = reqwest::Client::new()
            .get(served.mcp())
            .header("accept", "text/event-stream")
            .bearer_auth(KEY);
        let refused = get.send().await.unwrap();
        assert_eq!(refused.status().as_u16(), 405);
        assert!(!refused.headers().contains_key("mcp-session-id"));
    }
}

/// The last two refuse a client that starts without a session: with an error that names no request,
/// as the Python SDK's server does, and with plain text.
#[tokio::test]
async fn a_server_with_sessions_is_given_its_session_back() {
    let uncorrelated = r#"{"jsonrpc":"2.0","id":"server-error","error":{"code":-32600,"message":"Bad Request: Missing session ID"}}"#;
    let servers = [
        with_sessions(),
        strict_sessions(uncorrelated),
        strict_sessions("missing session"),
    ];
    for app in servers {
        let served = used(app).await;
        let seen = served.seen();
        let sessions: BTreeSet<_> = seen
            .iter()
            .filter_map(|seen| seen.session.clone())
            .collect();
        assert_eq!(sessions.len(), 1, "{seen:?}");
        // The session is ended, with the credential like every other request.
        assert!(seen.iter().any(|seen| seen.method == Method::DELETE));
    }
}

#[tokio::test]
async fn servers_of_every_shape_federate_together() {
    let shapes = [
        ("mnemosyne", stateless()),
        ("older", stateless_2025()),
        ("stateful", with_sessions()),
    ];
    let mut servers = Vec::new();
    let mut allowed = Vec::new();
    for (name, app) in shapes {
        let served = serve(app, Door::open()).await;
        servers.push(server(name, &served.mcp(), 5.0));
        allowed.push(AllowedTool::new(name, "search_issues"));
    }
    let federation = connect(config(servers, allowed), &RemoteSessions, None);
    let federation = federation.await.unwrap();
    assert_eq!(
        federation.registration().names(),
        names([
            "mnemosyne:search_issues",
            "older:search_issues",
            "stateful:search_issues"
        ])
    );
    federation.aclose().await;
}

/// Neither the credential nor the message goes to another origin.
#[tokio::test]
async fn a_redirect_target_receives_nothing() {
    let statuses = [
        StatusCode::MOVED_PERMANENTLY,
        StatusCode::FOUND,
        StatusCode::SEE_OTHER,
        StatusCode::TEMPORARY_REDIRECT,
        StatusCode::PERMANENT_REDIRECT,
    ];
    for status in statuses {
        let elsewhere = serve(stateless(), Door::open()).await;
        let cw = serve(redirecting(status, elsewhere.mcp()), Door::open()).await;
        let target = server("cyberwealth", &cw.mcp(), 5.0);

        assert!(KeyedSessions.open(&target, KEY).await.is_err(), "{status}");
        let issuer = Issuer::default().serve().await;
        let sessions = AuthenticatedSessions::new([source(&issuer)]);
        assert!(sessions.open(&target).await.is_err(), "{status}");
        assert!(RemoteSessions.open(&target).await.is_err(), "{status}");

        assert!(!cw.seen().is_empty());
        assert!(elsewhere.seen().is_empty(), "{status}");
    }
}

/// Such as `/mcp` to `/mcp/`, which servers do.
#[tokio::test]
async fn a_redirect_within_the_server_is_followed() {
    let app = Router::new()
        .route("/old", any(|| async { Redirect::temporary("/mcp") }))
        .merge(stateless());
    let served = serve(app, Door::accepting([KEY], false)).await;
    let target = format!("{}/old", served.origin);
    let session = KeyedSessions
        .open(&server("probe", &target, 5.0), KEY)
        .await;
    exercise(session.unwrap().as_ref()).await;
    let sent = served.authorizations();
    assert!(sent.iter().all(|sent| sent.as_deref() == Some(BEARER)));
}

/// A target's own user information is sent as Python sends it: only when no bearer is.
#[tokio::test]
async fn a_bearer_takes_the_place_of_user_information() {
    let served = serve(stateless(), Door::open()).await;
    let target = secret_target(&served);
    let session = KeyedSessions.open(&target, KEY).await.unwrap();
    exercise(session.as_ref()).await;
    let sent = served.authorizations();
    assert!(sent.iter().all(|sent| sent.as_deref() == Some(BEARER)));

    let before = sent.len();
    exercise(RemoteSessions.open(&target).await.unwrap().as_ref()).await;
    let basic = Some("Basic dXNlcjpwYTU1d29yZA==");
    let sent = served.authorizations().split_off(before);
    assert!(!sent.is_empty() && sent.iter().all(|sent| sent.as_deref() == basic));
}

/// Two connections at once, each with its own credential.
#[tokio::test]
async fn a_credential_reaches_its_own_server_only() {
    let mine = serve(stateless(), Door::accepting([KEY], false)).await;
    let other = serve(stateless(), Door::accepting(["other"], false)).await;
    let mine_config = server("mine", &mine.mcp(), 5.0);
    let other_config = server("other", &other.mcp(), 5.0);
    let (first, second) = tokio::join!(
        KeyedSessions.open(&mine_config, KEY),
        KeyedSessions.open(&other_config, "other")
    );
    exercise(first.unwrap().as_ref()).await;
    exercise(second.unwrap().as_ref()).await;
    assert!(
        mine.authorizations()
            .iter()
            .all(|sent| sent.as_deref() == Some(BEARER))
    );
    assert!(
        other
            .authorizations()
            .iter()
            .all(|sent| sent.as_deref() == Some("Bearer other"))
    );
}

/// A target may hold an API key in its path, query or user information.
fn secret_target(served: &Served) -> ServerConfig {
    let authority = served.origin.strip_prefix("http://").unwrap();
    let target = format!("http://user:pa55word@{authority}/mcp?api_key=qu3rykey");
    server("probe", &target, 5.0)
}

#[test]
fn a_server_config_does_not_show_what_its_target_holds() {
    let target = "https://user:pa55word@mcp.example:8443/s3cret-path?api_key=qu3rykey";
    let shown = format!("{:?}", server("probe", target, 5.0));
    assert!(shown.contains("https://mcp.example:8443"), "{shown}");
    for secret in ["user", "pa55word", "s3cret", "qu3rykey"] {
        assert!(!shown.contains(secret), "{shown}");
    }
    let shown = format!("{:?}", server("probe", "not a url qu3rykey", 5.0));
    assert!(!shown.contains("qu3rykey"), "{shown}");
}

/// The careless server repeats what it was sent in its body and its challenge.
#[tokio::test]
async fn no_error_or_log_shows_a_credential_or_a_target() {
    let logs = Logs::capture();
    let issuer = Issuer::default().serve().await;
    let echo = |status: StatusCode| {
        Router::new().fallback(any(move |request: axum::extract::Request| async move {
            let sent = format!("{} {:?}", request.uri(), request.headers());
            (status, sent)
        }))
    };
    let mut errors = Vec::new();
    let refusing = serve(stateless(), Door::accepting([], false)).await;
    let challenging = serve(stateless(), Door::accepting([], true)).await;
    let failing = serve(echo(StatusCode::INTERNAL_SERVER_ERROR), Door::open()).await;
    let forbidding = serve(echo(StatusCode::FORBIDDEN), Door::open()).await;
    let nonsense = serve(echo(StatusCode::OK), Door::open()).await;
    for served in [&refusing, &challenging, &failing, &forbidding, &nonsense] {
        let target = ServerConfig {
            name: "cyberwealth".into(),
            ..secret_target(served)
        };
        let sessions = AuthenticatedSessions::new([source(&issuer)]);
        errors.push(sessions.open(&target).await.err().unwrap());
        errors.push(KeyedSessions.open(&target, KEY).await.err().unwrap());
        errors.push(RemoteSessions.open(&target).await.err().unwrap());
    }
    // And calls that succeed.
    let working = serve(stateless(), Door::open()).await;
    let session = KeyedSessions.open(&secret_target(&working), KEY).await;
    exercise(session.unwrap().as_ref()).await;
    // Nothing listens on a port that was just released.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let down = format!(
        "http://{}/mcp?api_key=qu3rykey",
        listener.local_addr().unwrap()
    );
    drop(listener);
    errors.push(
        RemoteSessions
            .open(&server("down", &down, 5.0))
            .await
            .err()
            .unwrap(),
    );

    let shown = logs.text();
    assert!(shown.contains("rmcp"), "the SDK was not captured");
    assert!(shown.contains("federation.service_token.rejected"));
    assert_hides_secrets(shown, &errors);
}

/// At its lowest level the SDK logs whole messages, results included, so that level is never to be
/// enabled for it. This is about every other one.
#[tokio::test]
async fn a_server_that_repeats_the_bearer_in_an_error_is_not_quoted() {
    let logs = Logs::down_to(LevelFilter::DEBUG);
    let mut errors = Vec::new();
    let repeating_start = serve(repeating(&["initialize"]), Door::open()).await;
    let target = secret_target(&repeating_start);
    errors.push(KeyedSessions.open(&target, KEY).await.err().unwrap());
    let repeating_use = serve(repeating(&["tools/list", "tools/call"]), Door::open()).await;
    let session = KeyedSessions
        .open(&secret_target(&repeating_use), KEY)
        .await;
    let session = session.unwrap();
    errors.push(session.list_tools().await.unwrap_err());
    let called = session.call_tool("my_context", &arguments(json!({}))).await;
    errors.push(called.unwrap_err());
    assert!(logs.text().contains("rmcp"), "the SDK was not captured");
    assert_hides_secrets(logs.text(), &errors);
}

fn assert_hides_secrets(mut shown: String, errors: &[anyhow::Error]) {
    for error in errors {
        shown.push_str(&format!("{error:#}\n{error:?}\n"));
    }
    for secret in [KEY, SECRET, "token-", "pa55word", "dXNlcjpw", "qu3rykey"] {
        let line = shown.lines().find(|line| line.contains(secret));
        assert_eq!(line, None, "{secret} is shown");
    }
}

#[tokio::test]
async fn no_request_names_the_page_it_came_from() {
    let app = Router::new()
        .route("/old", any(|| async { Redirect::temporary("/mcp") }))
        .merge(stateless());
    let served = serve(app, Door::open()).await;
    let target = format!("{}/old?api_key=qu3rykey", served.origin);
    let session: Arc<dyn ToolSession> = RemoteSessions
        .open(&server("probe", &target, 5.0))
        .await
        .unwrap();
    exercise(session.as_ref()).await;
    assert!(served.seen().iter().all(|seen| seen.referer.is_none()));
}
