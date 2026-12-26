//! `/link`, `/auth/user/*` and `/me/*`: the web user area's routes.
//!
//! `/link` never starts a sign-in on a GET: it shows which Discord account the code would link to, and
//! only a same-origin POST of that page's form starts one. A person sent somebody else's link is told
//! whose it is before anything happens, and a link made anyway can be undone from `/me`.
//!
//! Every `/me` route finds the person from the signed-in account's link and from nothing else: none
//! reads a person or platform id from the request. With the user area off every route answers 404.
use std::sync::Arc;

use axum::{
    http::{Method, StatusCode, header},
    response::Response,
};
use cyberfriend_core::{
    app::{
        accounts::{code_digest, discord_label},
        feature_requests::{FeatureRequestService, SubmitResult},
        language::Language,
        privacy::{PrivacyReport, PrivacyService},
    },
    domain::identity::PersonRef,
    ports::{
        feature_requests::{SourceKind, SuggestionSource},
        privacy::ErasureMode,
    },
    pytext,
};
use serde_json::{Map, Value, json};

use super::{
    auth::USER_COOKIE,
    service::{LinkFailure, UserPurpose, UserSignIn, UserSignInResult},
};
use crate::admin::{
    auth::LOGIN_COOKIE,
    handlers::support::isoformat,
    http::{self, Request, cookie_value, header_values, latin1, no_store, redirect},
    oidc::{routes::to_issuer, store::LoginRecord},
    routing::Route,
};

pub const NOT_LINKED: &str = "No CyberFriend profile is linked to this account. Link one from Discord \
                          with /account.";
pub const ACCOUNT_NOT_DELETED: &str = "Your CyberdyneAuth account, with its name and email, is not \
    deleted: CyberdyneAuth cannot delete accounts on request yet. To have it deleted, ask a server \
    admin to request its deletion from the CyberdyneAuth team.";
const CONFIRM_WORD: &str = "DELETE";
/// Link codes are 43 characters; anything far longer is not one.
const MAX_CODE_CHARS: usize = 128;
const ME_HOME: &str = "/#/me";

const PAGE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="referrer" content="no-referrer">
<title>CyberFriend</title></head>
<body><h1>{heading}</h1><p>{body}</p><p><a href="{home}">Continue</a></p></body>
</html>"#;

type Page = (&'static str, &'static str);

const LINK_FAILED: Page = (
    "The link did not work.",
    "A link works once, for 15 minutes, in the browser that opened it. Ask for a new one in Discord \
     with /account link.",
);
const LINK_UNVERIFIED: Page = (
    "Your email is not verified yet.",
    "Accept the invitation CyberdyneAuth emailed you, then ask for a new link in Discord with \
     /account link.",
);
const LINK_REFUSED: Page = (
    "This account cannot be linked.",
    "Sign in with the email you gave in Discord. If this CyberdyneAuth account is already linked to \
     another Discord account, sign in to your CyberFriend data page, press Unlink there, and ask for \
     a new link in Discord.",
);
const CROSS_SITE_LINK: Page = (
    "The link was not started.",
    "Open the link from your Discord DM again and press the button on its page.",
);
const SIGN_IN_FAILED: Page = (
    "Sign-in did not complete.",
    "Start again. A sign-in link works once, in the browser that opened it.",
);

const CONFIRM_PAGE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="referrer" content="no-referrer">
<title>CyberFriend</title></head>
<body><h1>Link your CyberdyneAuth account?</h1>
<p>This link was requested in Discord by <strong>{discord}</strong>.</p>
<p>If you continue and sign in, your CyberdyneAuth account is linked to that
Discord account: the CyberFriend data page then shows and acts on its profile,
and what you suggest there is filed as it.</p>
<p><strong>Continue only if you asked for this link yourself.</strong> If
somebody sent it to you, close this page: nothing has been linked.</p>
<form method="post" action="/link">
<input type="hidden" name="code" value="{code}">
<button type="submit">Sign in and link to {discord}</button>
</form></body>
</html>"#;

/// What the user area is wired to. No defaults: half-wired fails to build.
pub struct UserArea {
    pub sign_in: Arc<UserSignIn>,
    pub privacy: PrivacyService,
    pub suggestions: FeatureRequestService,
}

/// One route of the user area, which answers 404 while the area is off.
fn route<F, Fut>(
    area: Option<&Arc<UserArea>>,
    methods: &'static [&'static str],
    path: &'static str,
    handler: F,
) -> Route
where
    F: Fn(Arc<UserArea>, Request) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = anyhow::Result<Response>> + Send + 'static,
{
    let area = Arc::new(area.cloned());
    Route::new(&area, methods, path, move |area, request| {
        let handler = handler.clone();
        async move {
            match &*area {
                Some(area) => handler(Arc::clone(area), request).await.map(no_store),
                None => Ok(not_enabled()),
            }
        }
    })
}

pub fn routes(area: Option<&Arc<UserArea>>) -> Vec<Route> {
    let suggestions = "/me/feature-requests";
    vec![
        route(area, &["GET"], "/link", link_page),
        route(area, &["POST"], "/link", link_start),
        route(area, &["GET"], "/auth/user/login", |area, _| {
            start(area, UserPurpose::User)
        }),
        route(area, &["GET"], "/auth/user/fresh", |area, _| {
            start(area, UserPurpose::Fresh)
        }),
        route(area, &["GET"], "/me/session", session),
        route(area, &["GET"], "/me/privacy", privacy),
        route(area, &["GET", "POST"], suggestions, suggestions_route),
        route(area, &["POST"], "/me/unlink", unlink),
        route(area, &["POST"], "/me/erase", erase),
        route(area, &["POST"], "/me/logout", logout),
    ]
}

// --- starting a sign-in ----------------------------------------------------

async fn start(area: Arc<UserArea>, purpose: UserPurpose) -> anyhow::Result<Response> {
    let begun = area.sign_in.begin(purpose, None).await?;
    Ok(to_issuer(&begun, StatusCode::FOUND))
}

/// `GET /link?code=`: names the Discord account, and starts nothing.
async fn link_page(area: Arc<UserArea>, request: Request) -> anyhow::Result<Response> {
    let Some(code) = usable_code(request.query("code")) else {
        return Ok(page(StatusCode::BAD_REQUEST, LINK_FAILED));
    };
    let holder = area.sign_in.linking().holder(&code_digest(&code)).await?;
    let Some(holder) = holder else {
        return Ok(page(StatusCode::BAD_REQUEST, LINK_FAILED));
    };
    // The code goes in last: neither value may hold the other's placeholder and be filled twice.
    let (before, after) = CONFIRM_PAGE.split_once("{code}").unwrap_or_default();
    let discord = escaped(&discord_label(&holder));
    let named = |part: &str| part.replace("{discord}", &discord);
    let body = [named(before), escaped(&code), named(after)].concat();
    Ok(http::html(StatusCode::OK, body))
}

/// `POST /link`: the confirmation page's form, from this origin only.
async fn link_start(area: Arc<UserArea>, mut request: Request) -> anyhow::Result<Response> {
    let origin = area.sign_in.sign_in().settings().public_origin();
    if !is_same_origin_form(&request, &origin) {
        return Ok(page(StatusCode::FORBIDDEN, CROSS_SITE_LINK));
    }
    let form = request.body().await?;
    // The first non-empty one.
    let mut codes = url::form_urlencoded::parse(&form)
        .filter(|(name, value)| name == "code" && !value.is_empty())
        .map(|(_, value)| value.into_owned());
    let Some(code) = usable_code(codes.next()) else {
        return Ok(page(StatusCode::BAD_REQUEST, LINK_FAILED));
    };
    let digest = code_digest(&code);
    let begun = area.sign_in.begin(UserPurpose::Link, Some(&digest)).await?;
    // The browser follows a POST's redirect with a GET.
    Ok(to_issuer(&begun, StatusCode::SEE_OTHER))
}

/// A link code as sent, or `None` when it cannot be one.
fn usable_code(code: Option<String>) -> Option<String> {
    code.filter(|code| !code.is_empty() && pytext::len(code) <= MAX_CODE_CHARS)
}

/// Whether a form post came from this origin. A form cannot carry the console's CSRF header, and
/// every browser sends `Origin` on a form POST, so its absence is refused rather than excused as it
/// is for scripts. `Sec-Fetch-Site`, when sent, must agree.
fn is_same_origin_form(request: &Request, public_origin: &str) -> bool {
    let headers = &request.headers;
    let origins = header_values(headers, header::ORIGIN);
    let sites = header_values(headers, "sec-fetch-site");
    matches!(origins[..], [origin] if latin1(origin) == public_origin)
        && (sites.is_empty() || matches!(sites[..], [site] if site == "same-origin"))
}

/// `/auth/callback` for a login a user sign-in started.
pub async fn user_callback(
    area: &UserArea,
    login: &LoginRecord,
    request: &Request,
) -> anyhow::Result<Response> {
    let code = request.query("code");
    let binding = cookie_value(&request.headers, LOGIN_COOKIE.name);
    let result = area
        .sign_in
        .complete(login, code.as_deref(), binding.as_deref())
        .await?;
    let mut response = match result {
        UserSignInResult::SignedIn { session_id } => {
            let home = &area.sign_in.sign_in().settings().public_url;
            let mut response = redirect(StatusCode::FOUND, &format!("{home}{ME_HOME}"));
            USER_COOKIE.set(&mut response, &session_id, None);
            response
        }
        UserSignInResult::Failed(_) => page(StatusCode::BAD_REQUEST, SIGN_IN_FAILED),
        UserSignInResult::LinkRefused(failure) => {
            let text = match failure {
                LinkFailure::Failed => LINK_FAILED,
                LinkFailure::Unverified => LINK_UNVERIFIED,
                LinkFailure::Refused => LINK_REFUSED,
            };
            page(StatusCode::FORBIDDEN, text)
        }
    };
    LOGIN_COOKIE.clear(&mut response);
    Ok(no_store(response))
}

// --- /me -------------------------------------------------------------------

async fn person(area: &UserArea, request: &Request) -> anyhow::Result<Option<PersonRef>> {
    let user = request.user()?;
    area.sign_in.linking().person_for(&user.sub).await
}

async fn session(area: Arc<UserArea>, request: Request) -> anyhow::Result<Response> {
    let user = request.user()?;
    let profile = area.sign_in.linking().profile_for(&user.sub).await?;
    Ok(ok(&json!({
        "email": user.email,
        "linked": profile.is_some(),
        // An account linked by somebody else's code shows a name that is not theirs.
        "discord": profile.as_ref().map(discord_label),
        "fresh": user.fresh(area.sign_in.now()),
    })))
}

/// Undoes the link, as [Unlink] does in the DM. The session ends with it: it belongs to the account,
/// which no longer has a person.
async fn unlink(area: Arc<UserArea>, request: Request) -> anyhow::Result<Response> {
    let Some(person) = person(&area, &request).await? else {
        return Ok(not_linked());
    };
    let user = request.user()?;
    let refresh = area.sign_in.refresh_token_of(&user).await?;
    area.sign_in.linking().unlink(&person).await?;
    area.sign_in
        .end_subject(&user.sub, refresh.as_deref())
        .await?;
    Ok(signed_out(&json!({"unlinked": true})))
}

async fn privacy(area: Arc<UserArea>, request: Request) -> anyhow::Result<Response> {
    let Some(person) = person(&area, &request).await? else {
        return Ok(not_linked());
    };
    let report = area.privacy.report(&person).await?;
    Ok(ok(&privacy_json(&report)))
}

async fn suggestions_route(area: Arc<UserArea>, mut request: Request) -> anyhow::Result<Response> {
    let Some(person) = person(&area, &request).await? else {
        return Ok(not_linked());
    };
    if request.method == Method::GET {
        let mine = area.suggestions.list_own(&person).await?;
        let mine = mine.iter().map(|suggestion| {
            json!({
                "id": suggestion.id,
                "text": suggestion.text,
                "status": suggestion.status.as_str(),
                "created_at": isoformat(suggestion.created_at),
            })
        });
        return Ok(ok(&mine.collect()));
    }
    let body = json_body(&mut request).await?;
    let Some(text) = body.get("text").and_then(Value::as_str) else {
        return Ok(refused(StatusCode::BAD_REQUEST, "send {\"text\": \"...\"}"));
    };
    let source = SuggestionSource {
        kind: SourceKind::Web,
        platform: "web".into(),
        guild_id: None,
        channel_id: None,
    };
    let result = area
        .suggestions
        .submit(&person, text, source, "", Language::English)
        .await?;
    Ok(submitted(result))
}

fn submitted(result: SubmitResult) -> Response {
    // Anything not listed is a refusal of the text itself.
    let (status, id) = match result {
        SubmitResult::Recorded { request_id } => (StatusCode::CREATED, request_id),
        SubmitResult::AlreadyRecorded { request_id } => (StatusCode::OK, request_id),
        SubmitResult::Limited => (StatusCode::TOO_MANY_REQUESTS, None),
        _ => (StatusCode::UNPROCESSABLE_ENTITY, None),
    };
    let message = match result {
        SubmitResult::Recorded { .. } => "Thanks, your suggestion was recorded.",
        SubmitResult::AlreadyRecorded { .. } => "You already suggested this; it is recorded once.",
        SubmitResult::Empty => "The suggestion is empty.",
        SubmitResult::TooLong => "A suggestion can be at most 1000 characters.",
        SubmitResult::ContainsContact(_) => {
            "Suggestions can't include an email address, a phone number, a wallet address or other \
             contact details. Please remove it and try again."
        }
        SubmitResult::Limited => "You've made 5 suggestions in the last 24 hours. Try again later.",
        SubmitResult::OptedOut => {
            "You asked me to stop archiving you, so suggestions aren't stored."
        }
    };
    let body = json!({"outcome": result.as_str(), "id": id, "message": message});
    http::json(status, &body)
}

async fn erase(area: Arc<UserArea>, mut request: Request) -> anyhow::Result<Response> {
    let Some(person) = person(&area, &request).await? else {
        return Ok(not_linked());
    };
    let body = json_body(&mut request).await?;
    let mode = body.get("mode").and_then(Value::as_str);
    let Some(mode) = mode.and_then(ErasureMode::parse) else {
        let rule = "mode must be 'erase' or 'erase_and_opt_out'";
        return Ok(refused(StatusCode::BAD_REQUEST, rule));
    };
    if body.get("confirm").and_then(Value::as_str) != Some(CONFIRM_WORD) {
        let rule = format!("type {CONFIRM_WORD} to confirm");
        return Ok(refused(StatusCode::BAD_REQUEST, &rule));
    }
    let user = request.user()?;
    if !user.fresh(area.sign_in.now()) {
        let body = json!({
            "error": "sign in again first: deleting everything needs a sign-in from the last five \
                      minutes",
            "reauth": "/auth/user/fresh",
        });
        return Ok(http::json(StatusCode::FORBIDDEN, &body));
    }
    // Read before the erasure: its purge deletes this session's row.
    let refresh = area.sign_in.refresh_token_of(&user).await?;
    let erased = area.privacy.erase(&person, mode).await?;
    area.sign_in
        .end_subject(&user.sub, refresh.as_deref())
        .await?;
    Ok(signed_out(&json!({
        "mode": erased.mode.as_str(),
        "counts": erased.counts,
        "identity_account": ACCOUNT_NOT_DELETED,
    })))
}

async fn logout(area: Arc<UserArea>, request: Request) -> anyhow::Result<Response> {
    let session_id = cookie_value(&request.headers, USER_COOKIE.name);
    area.sign_in.sign_out(session_id.as_deref()).await?;
    Ok(signed_out(&json!({"signed_out": true})))
}

// --- helpers ---------------------------------------------------------------

/// The inventory as a direct message shows it, and what the deployment keeps and for how long.
fn privacy_json(report: &PrivacyReport) -> Value {
    let held = &report.inventory;
    let retention = &report.retention;
    let facts = held.facts.iter();
    let facts = facts.map(|f| json!({"kind": f.kind.as_str(), "value": f.value}));
    let tasks = held.tasks.iter().map(|task| {
        json!({
            "id": task.id,
            "question": task.question,
            "interval_hours": task.interval_hours,
            "disabled": task.disabled,
        })
    });
    let alerts = held.alerts.iter().map(|alert| {
        json!({
            "id": alert.id,
            "kind": alert.kind,
            "chain": alert.chain,
            "address": alert.address,
            "asset": alert.asset,
        })
    });
    let suggestions = held.suggestions.iter();
    let suggestions = suggestions.map(|s| json!({"id": s.id, "text": s.text, "status": s.status}));
    let tokens = held.tokens.iter();
    let tokens = tokens.map(|t| json!({"label": t.label, "issued_at": isoformat(t.issued_at)}));
    let by_kind = held.media.by_kind.iter();
    let by_kind: Map<String, Value> = by_kind.map(|(k, n)| (k.clone(), json!(n))).collect();
    json!({
        "known": held.known,
        "archiving": held.archiving,
        "platforms": held.platforms,
        "facts": facts.collect::<Value>(),
        "memory": {
            "direct_turns": held.memory.direct_turns,
            "direct_summaries": held.memory.direct_summaries,
            "channel_turns": held.memory.channel_turns,
            "channel_summaries": held.memory.channel_summaries,
        },
        "recent_questions": held.recent_questions,
        "tasks": tasks.collect::<Value>(),
        "alerts": alerts.collect::<Value>(),
        "notifications": {
            "enabled": held.notifications.enabled,
            "queued": held.notifications.queued,
        },
        "voice_seconds_this_month": held.voice_seconds_this_month,
        "media": {"by_kind": by_kind, "with_text": held.media.with_text},
        "suggestions": suggestions.collect::<Value>(),
        "tokens": tokens.collect::<Value>(),
        "traces": held.traces,
        "retention": {
            "tracing": retention.tracing,
            "trace_retention_days": retention.trace_retention_days,
            "memory_retention_days": retention.memory_retention_days,
            // Null: no database backups are kept.
            "backup_retention_days": retention.backup_retention_days,
        },
        "identity_account": ACCOUNT_NOT_DELETED,
    })
}

/// The body's JSON object; anything else reads as an empty one.
async fn json_body(request: &mut Request) -> anyhow::Result<Map<String, Value>> {
    let raw = request.body().await?;
    Ok(serde_json::from_slice(&raw).unwrap_or_default())
}

fn ok(body: &Value) -> Response {
    http::json(StatusCode::OK, body)
}

/// An answer that also ends the browser's session.
fn signed_out(body: &Value) -> Response {
    let mut response = ok(body);
    USER_COOKIE.clear(&mut response);
    response
}

fn refused(status: StatusCode, detail: &str) -> Response {
    http::json(status, &json!({"error": detail}))
}

fn not_linked() -> Response {
    refused(StatusCode::NOT_FOUND, NOT_LINKED)
}

fn not_enabled() -> Response {
    refused(StatusCode::NOT_FOUND, "the user area is not enabled")
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn page(status: StatusCode, (heading, body): Page) -> Response {
    let page = PAGE.replace("{heading}", heading).replace("{body}", body);
    http::html(status, page.replace("{home}", ME_HOME))
}
