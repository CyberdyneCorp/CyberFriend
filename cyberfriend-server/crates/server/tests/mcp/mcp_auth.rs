//! Authentication: the credential decides the viewer, and nothing else can.
//!
//! These are the tests that matter for an endpoint anyone can reach. They assert a negative, that
//! no header, parameter or field offers a way to choose whose view one gets, so most of them are
//! attempts that must fail.
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::Request,
    http::{Extensions, StatusCode},
    routing::get as route,
};
use cyberfriend_core::{
    app::tokens::{InMemoryTokenStore, TokenDirectory, TokenStore, generate_token},
    domain::identity::PersonRef,
    testing::acl_resolver::FakeAcl,
};
use cyberfriend_server::mcp::auth::{
    Authenticator, bearer_token, current_viewer, require_credential,
};
use serde_json::{Value, json};

use crate::support::{
    Answer, GENERAL, LEADERSHIP, alice, bob, capture_logs, channels, get, logged,
};

fn acl() -> Arc<FakeAcl> {
    let acl = FakeAcl::letting(&alice(), channels([GENERAL]));
    acl.let_read(&bob(), channels([GENERAL, LEADERSHIP]));
    Arc::new(acl)
}

// --- the header ---------------------------------------------------------------------

#[test]
fn non_bearer_headers_yield_no_token() {
    assert_eq!(bearer_token(None), None);
    for header in ["", "Bearer", "Bearer ", "Basic abc", "Token abc", "  "] {
        assert_eq!(bearer_token(Some(header)), None, "{header:?}");
    }
}

#[test]
fn the_scheme_is_matched_case_insensitively() {
    for header in ["bearer cfm_x", "BEARER cfm_x", "Bearer  cfm_x  "] {
        assert_eq!(bearer_token(Some(header)), Some("cfm_x"), "{header:?}");
    }
}

// --- the authenticator ----------------------------------------------------------------

#[tokio::test]
async fn a_valid_token_yields_that_person_s_viewer() {
    let store = Arc::new(InMemoryTokenStore::default());
    let issued = store.issue(&alice(), "").await.unwrap();
    let authenticator = Authenticator::new(store, acl());
    let viewer = authenticator.viewer_for_token(&issued.token).await;
    let viewer = viewer.unwrap().unwrap();
    assert_eq!(viewer.person, alice());
    assert_eq!(viewer.visible_channels, channels([GENERAL]).into());
}

#[tokio::test]
async fn an_unknown_token_yields_no_viewer() {
    let authenticator = Authenticator::new(Arc::new(InMemoryTokenStore::default()), acl());
    let viewer = authenticator.viewer_for_token(&generate_token()).await;
    assert_eq!(viewer.unwrap(), None);
}

/// A token carries identity, never authorisation. Otherwise a revoked role would live on in every
/// credential already handed out.
#[tokio::test]
async fn permissions_come_from_the_acl_not_the_token() {
    let store = Arc::new(InMemoryTokenStore::default());
    let issued = store.issue(&bob(), "").await.unwrap();
    let acl = acl();
    let authenticator = Authenticator::new(store, acl.clone());
    acl.let_read(&bob(), []);
    let viewer = authenticator.viewer_for_token(&issued.token).await;
    assert!(viewer.unwrap().unwrap().visible_channels.is_empty());
}

/// "Who are you?" must not be answered with "nothing to see": that reports a permission problem as
/// a login problem.
#[tokio::test]
async fn a_person_with_no_visible_channels_still_authenticates() {
    let store = Arc::new(InMemoryTokenStore::default());
    let stranger = PersonRef::new("discord", 9999);
    let issued = store.issue(&stranger, "").await.unwrap();
    let authenticator = Authenticator::new(store, acl());
    let viewer = authenticator.viewer_for_token(&issued.token).await;
    assert!(viewer.unwrap().unwrap().visible_channels.is_empty());
}

// --- the guard ------------------------------------------------------------------------

async fn whoami(request: Request) -> Json<Value> {
    let viewer = current_viewer(request.extensions()).unwrap();
    let channels = viewer.visible_channels.iter();
    let channels: Vec<_> = channels.map(|c| c.platform_channel_id).collect();
    Json(json!({"person": viewer.person.to_string(), "channels": channels}))
}

/// An application that reports whichever viewer the guard found.
fn probe(authenticator: Authenticator) -> Router {
    let app = Router::new()
        .route("/mcp", route(whoami))
        .route("/health", route(|| async { "ok" }));
    require_credential(app, authenticator)
}

async fn probe_for(person: &PersonRef) -> (Router, String) {
    let store = Arc::new(InMemoryTokenStore::default());
    let issued = store.issue(person, "").await.unwrap();
    let bearer = format!("Bearer {}", issued.token);
    (probe(Authenticator::new(store, acl())), bearer)
}

fn assert_refused(answer: &Answer) {
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert!(answer.headers.contains_key("www-authenticate"));
}

#[tokio::test]
async fn a_credentialled_call_is_bound_to_its_own_person() {
    let (app, bearer) = probe_for(&alice()).await;
    let body = get(&app, "/mcp", &[("authorization", &bearer)])
        .await
        .json();
    assert_eq!(body["person"], alice().to_string());
    assert_eq!(body["channels"], json!([GENERAL]));
}

#[tokio::test]
async fn a_call_with_no_credential_is_refused() {
    let (app, _) = probe_for(&alice()).await;
    assert_refused(&get(&app, "/mcp", &[]).await);
}

/// The guard must look at the path the routes look at. If it saw the prefix and they did not, the
/// tools would run without a viewer.
#[tokio::test]
async fn a_prefixed_mount_still_refuses_an_anonymous_call() {
    let (app, _) = probe_for(&alice()).await;
    let behind = Router::new().nest("/agent", app);
    assert_refused(&get(&behind, "/agent/mcp", &[]).await);
}

#[tokio::test]
async fn a_credential_is_still_bound_behind_a_prefixed_mount() {
    let (app, bearer) = probe_for(&alice()).await;
    let behind = Router::new().nest("/agent", app);
    let answer = get(&behind, "/agent/mcp", &[("authorization", &bearer)]).await;
    assert_eq!(answer.json()["person"], alice().to_string());
}

/// The endpoint must not tell anyone which tokens exist.
#[tokio::test]
async fn missing_and_invalid_credentials_are_answered_identically() {
    let store = Arc::new(InMemoryTokenStore::default());
    let revoked = store.issue(&alice(), "").await.unwrap();
    store.revoke(&alice()).await.unwrap();
    let app = probe(Authenticator::new(store, acl()));

    let absent = get(&app, "/mcp", &[]).await;
    assert_refused(&absent);
    for (what, header) in [
        ("unknown", format!("Bearer {}", generate_token())),
        ("revoked", format!("Bearer {}", revoked.token)),
        ("malformed", "Basic hunter2".to_owned()),
        ("empty", "Bearer ".to_owned()),
    ] {
        let answer = get(&app, "/mcp", &[("authorization", &header)]).await;
        assert_eq!(answer.status, absent.status, "{what}");
        assert_eq!(answer.headers, absent.headers, "{what}");
        assert_eq!(answer.body, absent.body, "{what}");
    }
}

#[tokio::test]
async fn a_revoked_credential_stops_working_immediately() {
    let store = Arc::new(InMemoryTokenStore::default());
    let issued = store.issue(&alice(), "").await.unwrap();
    let app = probe(Authenticator::new(store.clone(), acl()));
    let bearer = format!("Bearer {}", issued.token);
    let header = [("authorization", bearer.as_str())];
    assert_eq!(get(&app, "/mcp", &header).await.status, StatusCode::OK);
    store.revoke(&alice()).await.unwrap();
    assert_refused(&get(&app, "/mcp", &header).await);
}

/// The probe of an orchestrator holds no token and learns no content.
#[tokio::test]
async fn health_is_reachable_without_a_credential() {
    let (app, _) = probe_for(&alice()).await;
    assert_eq!(get(&app, "/health", &[]).await.status, StatusCode::OK);
}

/// Alice's token, with Bob named in every header we could think of.
#[tokio::test]
async fn no_header_can_select_a_different_viewer() {
    let (app, bearer) = probe_for(&alice()).await;
    let named = bob().platform_user_id.to_string();
    for header in [
        "x-viewer",
        "x-viewer-id",
        "x-on-behalf-of",
        "x-person-id",
        "x-discord-user-id",
        "x-forwarded-user",
        "x-impersonate",
    ] {
        let headers = [("authorization", bearer.as_str()), (header, &named)];
        let body = get(&app, "/mcp", &headers).await.json();
        assert_eq!(body["person"], alice().to_string(), "{header}");
        assert_eq!(body["channels"], json!([GENERAL]), "{header}");
    }
}

#[tokio::test]
async fn query_parameters_cannot_select_a_viewer() {
    let (app, bearer) = probe_for(&alice()).await;
    let named = bob().platform_user_id;
    let path = format!("/mcp?viewer={named}&person_id={named}");
    let body = get(&app, &path, &[("authorization", &bearer)]).await.json();
    assert_eq!(body["person"], alice().to_string());
}

/// A proxy in front may read the other of the two and disagree with us about who called.
#[tokio::test]
async fn two_credentials_on_one_request_are_refused() {
    let store = Arc::new(InMemoryTokenStore::default());
    let mut bearers = Vec::new();
    for person in [alice(), bob()] {
        let issued = store.issue(&person, "").await.unwrap();
        bearers.push(format!("Bearer {}", issued.token));
    }
    let app = probe(Authenticator::new(store, acl()));
    let headers = [
        ("authorization", bearers[0].as_str()),
        ("authorization", bearers[1].as_str()),
    ];
    assert_refused(&get(&app, "/mcp", &headers).await);
}

/// Outside an authenticated request there is no viewer, and no default.
#[test]
fn current_viewer_refuses_to_invent_one() {
    assert!(current_viewer(&Extensions::new()).is_err());
}

/// Every path under the prefix is guarded, also one that no route serves.
#[tokio::test]
async fn unknown_paths_below_the_prefix_are_guarded_too() {
    let (app, _) = probe_for(&alice()).await;
    for path in ["/mcp/", "/mcp/tools", "/mcpx"] {
        assert_refused(&get(&app, path, &[]).await);
    }
}

#[tokio::test]
async fn a_refusal_is_logged_with_its_path_and_nothing_presented() {
    capture_logs();
    let (app, _) = probe_for(&alice()).await;
    let token = generate_token();
    let bearer = format!("Bearer {token}");
    let path = format!("/mcp?token={token}");
    assert_refused(&get(&app, &path, &[("authorization", &bearer)]).await);
    let logged = logged();
    assert!(logged.contains("mcp.unauthenticated"), "{logged}");
    assert!(!logged.contains(&token), "{logged}");
}
