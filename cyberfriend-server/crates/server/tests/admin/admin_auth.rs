//! Admin authentication: the credential names the operator, and nothing else does.
//!
//! Most of these assert a negative: that no header, parameter or body field offers a way to choose
//! whose name a change is recorded under, and that a refusal says nothing about why it refused.
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
    time::Duration,
};

use axum::{Router, http::StatusCode, response::Response};
use cyberfriend_core::{
    admin::{
        audit::SHELL_ACTOR,
        auth::{
            ADMIN_TOKEN_PREFIX, InMemoryOperatorTokens, Operator, OperatorTokens,
            generate_admin_token,
        },
    },
    app::tokens::{TOKEN_PREFIX, hash_token},
};
use cyberfriend_server::admin::{
    access::Access,
    auth::{AdminGuard, bearer_token},
    http::{Request, json},
    routing::{Route, Routes},
    server::Guarded,
    user::auth::UserGuard,
};
use serde_json::json as value;
use tokio::sync::Notify;

use crate::{browser::Browser, console::operator};

/// A console-shaped application: one protected route that says who is acting.
pub fn whoami_console(tokens: Arc<dyn OperatorTokens>) -> Router {
    // Reads the principal, never the request. There is no other way to learn who is acting.
    let whoami = |_, request: Request| async move {
        let subject = request.principal()?.subject.clone();
        Ok(json(StatusCode::OK, &value!({"operator": subject})))
    };
    let health = |_, _| async { Ok(json(StatusCode::OK, &value!({"status": "ok"}))) };
    let state = Arc::new(());
    let routes = vec![
        Route::new(&state, &["GET", "POST"], "/api/whoami", whoami),
        Route::new(&state, &["GET"], "/health", health),
    ];
    let access = HashMap::from([
        (("GET", "/api/whoami"), Access::Operator),
        (("POST", "/api/whoami"), Access::Admin),
        (("GET", "/health"), Access::Public),
    ]);
    let guarded = Guarded {
        routes: Routes::new(routes, access),
        admin: AdminGuard {
            tokens,
            oidc_configured: false,
            sessions: None,
            public_origin: None,
        },
        user: UserGuard {
            sign_in: None,
            public_origin: None,
        },
    };
    guarded.into_router()
}

struct Console {
    tokens: Arc<InMemoryOperatorTokens>,
    client: Browser,
}

fn console() -> Console {
    let tokens = Arc::new(InMemoryOperatorTokens::default());
    Console {
        client: Browser::new(whoami_console(tokens.clone())),
        tokens,
    }
}

impl Console {
    async fn issue(&self, name: &str) -> String {
        let issued = self.tokens.issue(&operator(name), "laptop").await;
        issued.unwrap().token
    }

    async fn holder(&self, token: &str) -> Option<String> {
        let holder = self.tokens.operator_for_token(token).await.unwrap();
        holder.map(|holder| holder.to_string())
    }

    fn below(&self, prefix: &str) -> Browser {
        Browser::new(Router::new().nest_service(prefix, self.client.app.clone()))
    }
}

// --- operator names ----------------------------------------------------

#[test]
fn a_reasonable_operator_name_is_accepted() {
    for name in ["ana", "ben.smith", "ops-2", "a", "x_9"] {
        assert_eq!(Operator::new(name).unwrap().name(), name);
    }
}

#[test]
fn an_unusable_operator_name_is_refused() {
    let too_long = "a".repeat(65);
    // Case is normalised by the operator, not silently by us.
    for name in ["", " ", "Ana", "ana smith", "ana\n", "-leading", &too_long] {
        assert!(Operator::new(name).is_err(), "{name:?}");
    }
}

/// ':' is what separates a person from the CLI in the change record.
#[test]
fn an_operator_name_cannot_forge_the_shell_actor() {
    assert!(SHELL_ACTOR.contains(':'));
    assert!(Operator::new(SHELL_ACTOR).is_err());
}

// --- header parsing ----------------------------------------------------

/// A header that is absent never reaches this; `missing_malformed_...` covers it.
#[test]
fn a_credential_that_is_not_a_bearer_token_yields_nothing() {
    let headers = [
        "",
        "Bearer",
        "Bearer ",
        "Basic cfa_x",
        "cfa_x",
        "bearer",
        "Token cfa_x",
    ];
    for header in headers {
        assert_eq!(bearer_token(header), None, "{header:?}");
    }
}

#[test]
fn the_scheme_is_matched_case_insensitively() {
    assert_eq!(bearer_token("bEaReR cfa_abc"), Some("cfa_abc"));
}

// --- the credential decides --------------------------------------------

#[tokio::test]
async fn a_valid_credential_acts_as_the_operator_it_names() {
    let console = console();
    let token = console.issue("ana").await;
    let answer = console
        .client
        .get("/api/whoami")
        .bearer(&token)
        .send()
        .await;
    assert_eq!(answer.both(), (200, value!({"operator": "ana"})));
}

#[tokio::test]
async fn two_operators_are_told_apart_by_their_credentials() {
    let console = console();
    for name in ["ana", "ben"] {
        let token = console.issue(name).await;
        let answer = console
            .client
            .get("/api/whoami")
            .bearer(&token)
            .send()
            .await;
        assert_eq!(answer.json(), value!({"operator": name}));
    }
}

/// A probe holds no credential and the endpoint exposes no configuration.
#[tokio::test]
async fn health_stays_open() {
    assert_eq!(console().client.get("/health").send().await.status, 200);
}

// --- the guard and the routes must match the same path -----------------
//
// The console may be deployed under a prefix. A guard that read another path than the routes do
// would stop matching exactly where they keep matching, and every /api route would answer
// anonymously.

/// A proxy that keeps the prefix without stripping it reaches no route, and `/api` below it is not
/// `/api`: nothing answers.
#[tokio::test]
async fn a_console_behind_a_root_path_still_refuses_an_anonymous_call() {
    let console = console();
    let below = console.below("/console");
    assert_eq!(below.get("/console/api/whoami").send().await.status, 401);
    let unstripped = console.client.get("/console/api/whoami").send().await;
    assert_eq!(unstripped.status, 404);
}

#[tokio::test]
async fn a_console_mounted_under_a_prefix_still_refuses_an_anonymous_call() {
    let deeper = Router::new().nest_service("/outer", console().below("/console").app);
    let browser = Browser::new(deeper);
    let answer = browser.get("/outer/console/api/whoami").send().await;
    assert_eq!(answer.status, 401);
}

/// The guard must not simply refuse everything behind a prefix either.
#[tokio::test]
async fn a_credential_still_names_its_operator_behind_a_root_path() {
    let console = console();
    let token = console.issue("ana").await;
    let below = console.below("/console");
    let answer = below.get("/console/api/whoami").bearer(&token).send().await;
    assert_eq!(answer.both(), (200, value!({"operator": "ana"})));
}

#[tokio::test]
async fn health_stays_open_behind_a_root_path() {
    let below = console().below("/console");
    assert_eq!(below.get("/console/health").send().await.status, 200);
}

// --- one refusal, four causes ------------------------------------------

/// A refusal that says which one you got enumerates who holds a credential.
#[tokio::test]
async fn missing_malformed_unknown_and_revoked_are_indistinguishable() {
    let console = console();
    let unknown = format!("Bearer {}", generate_admin_token());
    let revoked = format!("Bearer {}", console.issue("ana").await);
    console.tokens.revoke(&operator("ana")).await.unwrap();
    let cases: [(&str, &[&str]); 6] = [
        ("missing", &[]),
        ("malformed", &["Basic abc"]),
        ("empty bearer", &["Bearer "]),
        ("unknown", &[&unknown]),
        ("revoked", &[&revoked]),
        ("two credentials", &[&revoked, &unknown]),
    ];
    for (case, headers) in cases {
        let mut call = console.client.get("/api/whoami");
        for header in headers {
            call = call.header(("Authorization", header));
        }
        let answer = call.send().await;
        assert_eq!(answer.status, 401, "{case}");
        assert_eq!(answer.text, r#"{"error":"unauthorized"}"#, "{case}");
        let realm = "Bearer realm=\"chatmemory-admin\"";
        assert_eq!(answer.header("www-authenticate"), realm, "{case}");
        assert_eq!(answer.header("content-type"), "application/json", "{case}");
        assert_eq!(answer.header("content-length"), "24", "{case}");
        assert_eq!(answer.headers.len(), 3, "{case}: {:?}", answer.headers);
    }
}

/// Reading the first or the last is a choice, and a proxy in front may make the opposite one, which
/// would attribute a change to the wrong person.
#[tokio::test]
async fn two_credentials_on_one_request_are_refused_not_resolved() {
    let console = console();
    let (live, other) = (console.issue("ana").await, console.issue("ben").await);
    let call = console.client.get("/api/whoami").bearer(&live);
    assert_eq!(call.bearer(&other).send().await.status, 401);
}

// --- a request cannot name the operator it acts as ---------------------

#[tokio::test]
async fn naming_an_operator_in_the_request_has_no_effect() {
    let console = console();
    let token = console.issue("ana").await;
    let mut call = console.client.post("/api/whoami?operator=ben&as=ben");
    for name in ["X-Operator", "X-Admin-Operator", "X-Forwarded-User"] {
        call = call.header((name, "ben"));
    }
    let body = value!({"operator": "ben", "acting_as": "ben"});
    let answer = call.bearer(&token).json(&body).send().await;
    assert_eq!(answer.json(), value!({"operator": "ana"}));
}

#[tokio::test]
async fn naming_an_operator_without_a_credential_still_refuses() {
    let console = console();
    console.issue("ana").await;
    let call = console.client.post("/api/whoami?operator=ana");
    let call = call.header(("X-Operator", "ana"));
    let answer = call.json(&value!({"operator": "ana"})).send().await;
    assert_eq!(answer.status, 401);
}

/// Structural, because the tests above cover only the names we guess. Identity comes from
/// `Authorization` or the session cookie; `Origin` and the CSRF header can only refuse a request.
#[test]
fn the_middleware_reads_no_header_but_the_credentials_and_origin() {
    let source = include_str!("../../src/admin/auth.rs");
    let read: BTreeSet<_> = source.split("header_values(").skip(1).collect();
    let read = read.into_iter().map(|call| {
        let (_, name) = call.split_once(", ").unwrap();
        name.split(')').next().unwrap()
    });
    let expected = ["CSRF_HEADER", "header::AUTHORIZATION", "header::ORIGIN"];
    assert_eq!(read.collect::<BTreeSet<_>>(), BTreeSet::from(expected));
    let cookies = source.matches("cookie_value(").count();
    assert_eq!(cookies, 1, "only the session cookie is read");
    for other in ["headers.get", ".query(", ".body(", ".param(", "raw_query"] {
        assert!(!source.contains(other), "the guard reads {other}");
    }
}

/// Impersonation needs an entry point. A token is the only thing a guard can ask about.
#[test]
fn the_authenticator_offers_no_way_to_ask_for_an_operator_by_name() {
    let source = include_str!("../../src/admin/auth.rs");
    let asked: BTreeSet<_> = source.split("self.tokens.").skip(1).collect();
    let asked = asked.iter().map(|call| call.split('(').next().unwrap());
    assert_eq!(asked.collect::<Vec<_>>(), ["operator_for_token"]);
    let (_, guard) = source.split_once("impl AdminGuard {").unwrap();
    let public = guard.matches("pub async fn").count() + guard.matches("pub fn").count();
    assert_eq!(public, 1, "`admit` is the only way in");
}

// --- revocation is per operator ----------------------------------------

#[tokio::test]
async fn revoking_one_operator_leaves_every_other_credential_working() {
    let console = console();
    let ana = console.issue("ana").await;
    let (ben, ben_desktop) = (console.issue("ben").await, console.issue("ben").await);
    assert_eq!(console.tokens.revoke(&operator("ana")).await.unwrap(), 1);
    assert_eq!(console.holder(&ana).await, None);
    assert_eq!(console.holder(&ben).await.as_deref(), Some("ben"));
    assert_eq!(console.holder(&ben_desktop).await.as_deref(), Some("ben"));
}

#[tokio::test]
async fn revoking_an_operator_withdraws_all_of_their_credentials() {
    let console = console();
    let (first, second) = (console.issue("ben").await, console.issue("ben").await);
    let ben = operator("ben");
    assert_eq!(console.tokens.revoke(&ben).await.unwrap(), 2);
    assert_eq!(console.holder(&first).await, None);
    assert_eq!(console.holder(&second).await, None);
    assert_eq!(console.tokens.live_credentials(&ben).await.unwrap(), 0);
}

#[tokio::test]
async fn revoking_an_operator_who_holds_nothing_is_not_an_error() {
    let revoked = console().tokens.revoke(&operator("ana")).await;
    assert_eq!(revoked.unwrap(), 0);
}

// --- the credential is never stored ------------------------------------

#[tokio::test]
async fn only_the_hash_is_stored() {
    let console = console();
    let token = console.issue("ana").await;
    let stored = console.tokens.active_tokens().await.unwrap();
    let hashes: Vec<_> = stored.iter().map(|r| r.token_hash.as_str()).collect();
    assert_eq!(hashes, [hash_token(&token)]);
    assert!(!format!("{stored:?}").contains(&token));
}

/// A token pasted into the wrong surface, or found in a log, is identifiable.
#[test]
fn a_console_credential_is_distinguishable_from_an_mcp_one() {
    assert!(generate_admin_token().starts_with(ADMIN_TOKEN_PREFIX));
    assert_ne!(ADMIN_TOKEN_PREFIX, TOKEN_PREFIX);
}

#[test]
fn two_credentials_are_never_the_same() {
    let tokens: BTreeSet<_> = (0..64).map(|_| generate_admin_token()).collect();
    assert_eq!(tokens.len(), 64);
}

// --- nobody in scope fails closed --------------------------------------

/// A handler reached without a guard having named anybody refuses rather than defaulting.
#[test]
fn current_operator_refuses_rather_than_defaulting() {
    let request = axum::http::Request::new(axum::body::Body::empty());
    let (parts, body) = request.into_parts();
    let request = Request::new(parts, body);
    assert!(request.principal().is_err());
    assert!(request.user().is_err());
}

/// A purge must not stop half way, nor a refresh between spending one token and storing the next.
#[tokio::test]
async fn a_browser_that_goes_away_does_not_stop_what_it_asked_for() {
    #[derive(Default)]
    struct Purge {
        started: Notify,
        may_finish: Notify,
        finished: Notify,
    }
    let purge = Arc::new(Purge::default());
    let route = Route::new(&purge, &["POST"], "/purge", |purge, _| async move {
        purge.started.notify_one();
        purge.may_finish.notified().await;
        purge.finished.notify_one();
        Ok(Response::default())
    });
    let access = HashMap::from([(("POST", "/purge"), Access::Public)]);
    let app = Guarded {
        routes: Routes::new(vec![route], access),
        admin: AdminGuard {
            tokens: Arc::new(InMemoryOperatorTokens::default()),
            oidc_configured: false,
            sessions: None,
            public_origin: None,
        },
        user: UserGuard {
            sign_in: None,
            public_origin: None,
        },
    };
    let browser = Browser::new(app.into_router());
    tokio::select! {
        _ = browser.post("/purge").send() => panic!("answered before it finished"),
        () = purge.started.notified() => {} // and the request is dropped
    }
    purge.may_finish.notify_one();
    let finished = tokio::time::timeout(Duration::from_secs(5), purge.finished.notified());
    finished.await.expect("the purge went on");
}
