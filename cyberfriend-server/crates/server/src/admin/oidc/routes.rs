//! `/auth/config`, `/auth/login`, `/auth/callback`, `/auth/logout` and `GET /api/session`.
//!
//! The `/auth/*` routes are public rows: they are how a credential is obtained. With sign-in off they
//! answer 404. Their pages say as little as possible: a failed sign-in is one fixed page whatever
//! failed, and "no access" does not say whether the account exists.
use std::sync::Arc;

use axum::{http::StatusCode, response::Response};
use serde_json::{Value, json};

use super::{
    service::{Beginning, Begun, LOGIN_LIFETIME, SignIn, SignInResult},
    store::{ADMIN_PURPOSE, LoginRecord},
};
use crate::admin::{
    auth::{CROSS_SITE, LOGIN_COOKIE, SESSION_COOKIE, csrf_header_present, origin_allowed},
    http::{self, Request, cookie_value, no_store, redirect},
    routing::Route,
    user::routes::{UserArea, user_callback},
};

const PAGE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="referrer" content="no-referrer">
<title>CyberFriend console</title></head>
<body><h1>{heading}</h1><p>{body}</p><p><a href="{home}">Back to the console</a></p></body>
</html>"#;

type Page = (&'static str, &'static str);

const SIGN_IN_FAILED: Page = (
    "Sign-in did not complete.",
    "Start again from the console. A sign-in link works once, in the browser that opened it.",
);
const NO_ACCESS: Page = (
    "No access.",
    "This account has no access to the CyberFriend console.",
);

/// One redirect URI serves the console and the user area: the login record's purpose, written when
/// the sign-in began, decides which of the two finishes it.
struct Wiring {
    sign_in: Option<Arc<SignIn>>,
    user_area: Option<Arc<UserArea>>,
}

pub fn routes(sign_in: Option<Arc<SignIn>>, user_area: Option<Arc<UserArea>>) -> Vec<Route> {
    let wiring = Arc::new(Wiring { sign_in, user_area });
    vec![
        Route::new(&wiring, &["GET"], "/auth/config", config),
        Route::new(&wiring, &["GET"], "/auth/login", login),
        Route::new(&wiring, &["GET"], "/auth/callback", callback),
        Route::new(&wiring, &["POST"], "/auth/logout", logout),
        Route::new(&wiring, &["GET"], "/api/session", session),
    ]
}

/// Whether to offer a sign-in. Open, because the console asks before anybody is signed in.
async fn config(wiring: Arc<Wiring>, _: Request) -> anyhow::Result<Response> {
    Ok(answer(&json!({"sign_in": wiring.sign_in.is_some()})))
}

async fn login(wiring: Arc<Wiring>, _: Request) -> anyhow::Result<Response> {
    let Some(sign_in) = &wiring.sign_in else {
        return Ok(not_found());
    };
    let begun = sign_in.begin(Beginning::default()).await?;
    Ok(to_issuer(&begun, StatusCode::FOUND))
}

/// Sends the browser to the issuer, bound to the sign-in it started.
pub fn to_issuer(begun: &Begun, status: StatusCode) -> Response {
    let mut response = no_store(redirect(status, &begun.authorization_url));
    let lifetime = Some(LOGIN_LIFETIME.num_seconds());
    LOGIN_COOKIE.set(&mut response, &begun.binding, lifetime);
    response
}

async fn callback(wiring: Arc<Wiring>, request: Request) -> anyhow::Result<Response> {
    let Some(sign_in) = &wiring.sign_in else {
        return Ok(not_found());
    };
    let login = sign_in.consume(request.query("state").as_deref()).await?;
    match (&login, &wiring.user_area) {
        (Some(login), Some(area)) if login.purpose != ADMIN_PURPOSE => {
            user_callback(area, login, &request).await
        }
        _ => console_callback(sign_in, login.as_ref(), &request).await,
    }
}

async fn console_callback(
    sign_in: &SignIn,
    login: Option<&LoginRecord>,
    request: &Request,
) -> anyhow::Result<Response> {
    let code = request.query("code");
    let binding = cookie_value(&request.headers, LOGIN_COOKIE.name);
    let result = sign_in
        .complete_login(login, code.as_deref(), binding.as_deref())
        .await?;
    let settings = sign_in.settings();
    let home = format!("{}/", settings.public_url);
    let mut response = match result {
        SignInResult::SignedIn { session_id, .. } => {
            let mut response = redirect(StatusCode::FOUND, &settings.console_url());
            SESSION_COOKIE.set(&mut response, &session_id, None);
            response
        }
        SignInResult::NoAccess => page(StatusCode::FORBIDDEN, NO_ACCESS, &home),
        SignInResult::Failed(_) => page(StatusCode::BAD_REQUEST, SIGN_IN_FAILED, &home),
    };
    LOGIN_COOKIE.clear(&mut response);
    Ok(no_store(response))
}

async fn logout(wiring: Arc<Wiring>, request: Request) -> anyhow::Result<Response> {
    let Some(sign_in) = &wiring.sign_in else {
        return Ok(not_found());
    };
    let headers = &request.headers;
    let origin = sign_in.settings().public_origin();
    if !csrf_header_present(headers) || !origin_allowed(headers, Some(&origin)) {
        return Ok(CROSS_SITE.response());
    }
    let session_id = cookie_value(headers, SESSION_COOKIE.name);
    let end_session = sign_in.sign_out(session_id.as_deref()).await?;
    let mut response = answer(&json!({"end_session_url": end_session}));
    SESSION_COOKIE.clear(&mut response);
    Ok(response)
}

async fn session(_: Arc<Wiring>, request: Request) -> anyhow::Result<Response> {
    let principal = request.principal()?;
    let mut roles: Vec<&str> = principal.roles.iter().map(|role| role.as_str()).collect();
    roles.sort_unstable();
    Ok(answer(&json!({
        "subject": principal.subject,
        "display": principal.display,
        "roles": roles,
        "via": principal.via.as_str(),
    })))
}

fn answer(body: &Value) -> Response {
    no_store(http::json(StatusCode::OK, body))
}

fn not_found() -> Response {
    let body = json!({"error": "sign-in is not configured"});
    http::json(StatusCode::NOT_FOUND, &body)
}

fn page(status: StatusCode, (heading, body): Page, home: &str) -> Response {
    let page = PAGE.replace("{heading}", heading).replace("{body}", body);
    http::html(status, page.replace("{home}", home))
}
