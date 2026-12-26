//! Console roles: one route table, deny by default, and tokens lowered by the issuer.
//!
//! The table is the boundary between read-only operators and the calls that purge a person or widen
//! what the agent reaches, so most of these walk every route the console has rather than a list
//! somebody remembered to update.
use std::collections::{BTreeSet, HashMap};

use axum::http::Method;
use cyberfriend_core::{app::authorization::ToolEffect, domain::identity::PersonRef};
use cyberfriend_server::admin::{
    access::{Access, WRITE_ACCESS, permits},
    auth::{Principal, Role, Via},
    routing::{Route, RouteKey},
    server::{Console, LINK_START, LOGOUT, ROUTE_ACCESS},
};
use serde_json::{Value, json};

use crate::console::{Offers, Setup, TestConsole, operator, tool};

const QUESTIONS_ROUTE: RouteKey = ("GET", "/api/usage/people/{id}/questions");
const OPT_OUTS: RouteKey = ("POST", "/api/optouts");

fn requires_admin() -> (u16, Value) {
    (403, json!({"error": "requires admin"}))
}

fn opt_out() -> Value {
    json!({"platform": "discord", "platform_user_id": 42})
}

fn table() -> HashMap<RouteKey, Access> {
    HashMap::from(ROUTE_ACCESS)
}

/// A console once an issuer is configured: Ana's token reads and changes nothing.
async fn as_operator() -> TestConsole {
    let setup = Setup {
        oidc_configured: true,
        ..Setup::default()
    };
    setup.build().await
}

/// What the console serves with the interface there and with the placeholder, which differ at `/`.
async fn mounted() -> [BTreeSet<RouteKey>; 2] {
    let console = TestConsole::new().await;
    [None, Some(std::env::temp_dir())].map(|directory| {
        let shape = Console {
            directory,
            ..Console::new(console.services.clone(), console.tokens.clone())
        };
        shape.routes().iter().flat_map(Route::keys).collect()
    })
}

// --- the table covers exactly what is served ---------------------------

#[tokio::test]
async fn every_mounted_route_has_a_row() {
    let table = table();
    for keys in mounted().await {
        let missing: Vec<_> = keys
            .iter()
            .filter(|key| !table.contains_key(*key))
            .collect();
        assert!(missing.is_empty(), "no row in ROUTE_ACCESS: {missing:?}");
    }
}

/// A row for a route that no longer exists hides what the table really covers.
#[tokio::test]
async fn every_row_names_a_mounted_route() {
    let mounted: BTreeSet<_> = mounted().await.into_iter().flatten().collect();
    let rows: BTreeSet<_> = ROUTE_ACCESS.iter().map(|(key, _)| *key).collect();
    assert_eq!(rows.len(), ROUTE_ACCESS.len(), "a row is there twice");
    let gone: Vec<_> = rows.difference(&mounted).collect();
    assert!(gone.is_empty(), "{gone:?}");
}

/// Signing out only narrows access and checks the CSRF header itself; starting a link is public like
/// every start of a sign-in and checks the origin itself. The user area's writes act on the signed-in
/// person's own data.
#[test]
fn no_write_is_below_admin() {
    for (key @ (method, path), access) in ROUTE_ACCESS {
        let is_exception = key == LOGOUT || key == LINK_START || path.starts_with("/me/");
        if method != "GET" && !is_exception {
            assert!(
                WRITE_ACCESS.contains(&access),
                "{method} {path} is {access:?}"
            );
        }
    }
}

#[test]
fn every_user_area_route_is_a_user_row_and_nothing_else_is() {
    let mut under = 0;
    for ((method, path), access) in ROUTE_ACCESS {
        let is_under = path.starts_with("/me");
        under += usize::from(is_under);
        assert_eq!(is_under, access == Access::User, "{method} {path}");
    }
    assert!(under > 0);
}

#[test]
fn nothing_under_the_api_is_public_or_a_user_route() {
    for ((method, path), access) in ROUTE_ACCESS {
        let is_exposed = matches!(access, Access::Public | Access::User);
        assert!(!(path.starts_with("/api") && is_exposed), "{method} {path}");
    }
}

#[test]
fn question_text_needs_an_admin_signed_in_as_a_person() {
    assert_eq!(table()[&QUESTIONS_ROUTE], Access::AdminOidc);
}

#[tokio::test]
async fn a_route_without_a_row_is_refused_before_its_handler_runs() {
    let console = TestConsole::new().await;
    let without = console.rebuilt(|console| {
        console.access.remove(&OPT_OUTS).unwrap();
    });
    let call = without.post("/api/optouts").bearer(&console.credential);
    let answer = call.json(&opt_out()).send().await;
    assert_eq!(answer.both(), (403, json!({"error": "forbidden"})));
    assert!(console.optouts.purged.lock().is_empty());
}

// --- principals --------------------------------------------------------

fn principal(role: Role, via: Via) -> Principal {
    Principal {
        subject: "ana".into(),
        display: "ana".into(),
        roles: BTreeSet::from([role]),
        via,
    }
}

/// A break-glass token is never enough for `admin_oidc`, even when it is admin.
#[test]
fn personal_content_needs_an_admin_signed_in_as_a_person() {
    let row = Some(Access::AdminOidc);
    assert!(permits(&principal(Role::Admin, Via::Oidc), row));
    assert!(!permits(&principal(Role::Admin, Via::Token), row));
    assert!(!permits(&principal(Role::Operator, Via::Oidc), row));
}

#[tokio::test]
async fn an_admin_oidc_route_refuses_an_admin_token() {
    // No issuer: the token is admin.
    let console = TestConsole::new().await;
    let personal = console.rebuilt(|console| {
        console.access.insert(OPT_OUTS, Access::AdminOidc);
    });
    let call = personal.post("/api/optouts").bearer(&console.credential);
    let answer = call.json(&opt_out()).send().await;
    assert_eq!(answer.both(), requires_admin());
    assert!(console.optouts.purged.lock().is_empty());
}

#[test]
fn admin_implies_operator() {
    assert!(principal(Role::Admin, Via::Oidc).has(Role::Operator));
    assert!(!principal(Role::Operator, Via::Oidc).has(Role::Admin));
}

#[test]
fn a_token_is_admin_only_while_no_issuer_is_configured() {
    let ana = operator("ana");
    let before = Principal::for_token(&ana, false);
    let after = Principal::for_token(&ana, true);
    assert!(before.has(Role::Admin));
    assert!(after.has(Role::Operator) && !after.has(Role::Admin));
    assert_eq!((before.via, after.via), (Via::Token, Via::Token));
}

// --- an operator changes nothing ---------------------------------------

#[tokio::test]
async fn an_operator_cannot_opt_a_person_out() {
    let console = as_operator().await;
    let answer = console.post("/api/optouts", &opt_out()).send().await;
    assert_eq!(answer.both(), requires_admin());
    assert!(console.optouts.purged.lock().is_empty());
    assert!(console.recorded().await.is_empty());
}

#[tokio::test]
async fn an_operator_cannot_allow_a_federated_tool() {
    let offered = vec![tool("create_issue", ToolEffect::Mutating)];
    let setup = Setup {
        oidc_configured: true,
        offers: Offers::from([("issues".into(), offered)]),
        ..Setup::default()
    };
    let console = setup.build().await;
    let allowlist = "/api/federation/allowlist";
    let before = console.get(allowlist).send().await.json();
    let body = json!({"server": "issues", "tool": "create_issue", "read_only": true});
    let answer = console.post(allowlist, &body).send().await;
    assert_eq!(answer.both(), requires_admin());
    assert_eq!(console.get(allowlist).send().await.json(), before);
    assert!(console.recorded().await.is_empty());
}

#[tokio::test]
async fn the_same_token_is_admin_while_no_issuer_is_configured() {
    let console = TestConsole::new().await;
    let answer = console.post("/api/optouts", &opt_out()).send().await;
    assert_eq!(answer.status, 200);
    let purged = console.optouts.purged.get();
    assert_eq!(purged, [PersonRef::new("discord", 42)]);
}

/// A path with something in the place of each part it names.
fn concrete(path: &str) -> String {
    let parts = path
        .split('/')
        .map(|part| if part.starts_with('{') { "x" } else { part });
    parts.collect::<Vec<_>>().join("/")
}

#[tokio::test]
async fn with_an_issuer_a_token_is_refused_on_every_admin_route() {
    let console = as_operator().await;
    let admin_rows = ROUTE_ACCESS.into_iter();
    let admin_rows = admin_rows.filter(|(_, access)| WRITE_ACCESS.contains(access));
    let mut seen = 0;
    for ((method, path), _) in admin_rows {
        seen += 1;
        let call = console
            .client
            .call(method.parse().unwrap(), &concrete(path));
        let answer = call.bearer(&console.credential).send().await;
        assert_eq!(answer.both(), requires_admin(), "{method} {path}");
    }
    assert!(seen > 10);
    assert!(console.optouts.purged.lock().is_empty());
    assert!(console.recorded().await.is_empty());
}

/// What an operator reads today. Fixed rather than derived from the table, so a read raised to admin
/// fails here instead of locking every operator out of the screen.
const OPERATOR_READS: [&str; 11] = [
    "/api/audit",
    "/api/channels",
    "/api/feature-requests",
    "/api/federation/allowlist",
    "/api/federation/servers",
    "/api/optouts",
    "/api/session",
    "/api/settings",
    "/api/status",
    "/api/tokens",
    "/api/usage/summary",
];

#[test]
fn the_operator_reads_are_exactly_the_screens_operators_use() {
    let reads = ROUTE_ACCESS.into_iter().filter(|((method, path), access)| {
        *method == "GET" && *access == Access::Operator && !path.contains('{')
    });
    let reads: BTreeSet<_> = reads.map(|((_, path), _)| path).collect();
    assert_eq!(reads, BTreeSet::from(OPERATOR_READS));
}

#[tokio::test]
async fn with_an_issuer_a_token_still_reads() {
    let console = as_operator().await;
    for path in OPERATOR_READS {
        assert_eq!(console.get(path).send().await.status, 200, "{path}");
    }
    let head = console.client.call(Method::HEAD, "/api/status");
    let head = head.bearer(&console.credential).send().await;
    assert_eq!(head.status, 200);
}

// --- the 401 does not change -------------------------------------------

/// Role checks come after authentication, so they add no oracle to the 401.
#[tokio::test]
async fn the_refusal_without_a_credential_is_byte_identical_everywhere() {
    let requests = [
        (Method::GET, "/api/status"),
        (Method::POST, "/api/optouts"),
        (Method::DELETE, "/api/tokens/7"),
        (Method::GET, "/api/messages"),
        (Method::PATCH, "/api/status"),
    ];
    for console in [TestConsole::new().await, as_operator().await] {
        for (method, path) in requests.clone() {
            let call = console.client.call(method.clone(), path);
            let answer = call.bearer("cfa_unknown").send().await;
            assert_eq!(answer.status, 401, "{method} {path}");
            assert_eq!(answer.text, r#"{"error":"unauthorized"}"#);
            let realm = "Bearer realm=\"chatmemory-admin\"";
            assert_eq!(answer.header("www-authenticate"), realm);
            assert_eq!(answer.header("content-type"), "application/json");
        }
    }
}

// --- outside /api, and the prefix itself -------------------------------

/// No row, no access: a public GET row does not open the route's other verbs.
#[tokio::test]
async fn a_wrong_method_on_a_probe_is_refused_not_405() {
    let console = TestConsole::new().await;
    let anonymous = console.client.post("/health").send().await;
    assert_eq!(anonymous.status, 401);
    let realm = "Bearer realm=\"chatmemory-admin\"";
    assert_eq!(anonymous.header("www-authenticate"), realm);
    let with_token = console.client.post("/health").bearer(&console.credential);
    let refused = (403, json!({"error": "forbidden"}));
    assert_eq!(with_token.send().await.both(), refused);
}

/// The interface claims `/api` and `/apix` too; they stay authenticated.
#[tokio::test]
async fn the_bundle_is_public_and_the_prefix_is_not() {
    let bundle = crate::console_files::Bundle::new("roles", &[("index.html", "console")]);
    let console = TestConsole::new().await;
    let client = console.rebuilt(|console| console.directory = Some(bundle.path.clone()));
    assert_eq!(client.get("/index.html").send().await.status, 200);
    assert_eq!(client.post("/index.html").send().await.status, 401);
    for path in [
        "/api",
        "/apix",
        "/api/",
        "/api/messages",
        "/%61pi",
        "/api%2Fstatus",
    ] {
        assert_eq!(client.get(path).send().await.status, 401, "{path}");
    }
}
