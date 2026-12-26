//! The admin service: the console's API and its static interface.
//!
//! - **Fail closed.** Everything under `/api` is authenticated before a route is considered, and a
//!   route without a row in [`ROUTE_ACCESS`] is refused for everyone.
//! - **One answer to "which route".** Each request is matched once; both guards and the dispatch use
//!   that match.
//! - **Nothing here reads the corpus.** Any path under `/api` that no handler claims gets a refusal
//!   that says so.
use std::{collections::HashMap, path::PathBuf, sync::Arc};

use axum::{
    Router,
    extract::Request as Incoming,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::json;

use super::{
    access::Access,
    auth::{AdminGuard, OperatorTokens, SessionAuthenticator},
    console_files::ConsoleFiles,
    handlers::{
        changes, channels, feature_requests, federation, optouts, services::AdminServices,
        settings, status, support::Refused, tokens, usage,
    },
    headers::with_security_headers,
    http::{self, Request, html, plain, redirect},
    oidc::{self, service::SignIn},
    routing::{Found, Route, RouteKey, Routes},
    user::{self, auth::UserGuard, routes::UserArea},
};

/// The refusal for any unclaimed path under `/api`. A rule rather than "not found": a console that
/// could return content would be a second path to private channels, around every viewer check.
pub const NO_CORPUS: &str = "this console configures the agent; it returns no message, document or \
                             ask content, and there is no endpoint that would";

/// Served at `/` when the built interface is absent. A 404 there reads as a broken API rather than
/// as a missing build step.
const MISSING_CONSOLE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>CyberFriend admin</title></head>
<body style="font-family: system-ui; margin: 4rem auto; max-width: 40rem">
<h1>The API is running; the interface bundle is not here.</h1>
<p>The console's static files were not found. Build them and point
<code>ADMIN_CONSOLE_DIR</code> at the output, or use the API directly with a
bearer token issued by <code>cyberfriend admin issue-token</code>.</p>
</body></html>"#;

/// The access every `(method, path)` requires. Deny by default.
///
/// There is no per-method default, so a new route and its row are one diff. `tests/admin/admin_roles`
/// walks every route and fails on a missing row, on a write below admin, and on a row for a route
/// that no longer exists.
pub const ROUTE_ACCESS: [(RouteKey, Access); 48] = {
    use Access::{Admin, AdminOidc, Operator, Public, User};
    [
        // Probes and the interface bundle hold no configuration.
        (("GET", "/health"), Public),
        (("GET", "/ready"), Public),
        (("GET", "/"), Public),            // the "bundle missing" page
        (("GET", "/{path:path}"), Public), // the static bundle
        // Sign-in: how a session is obtained and ended. Logout only narrows access, checks the CSRF
        // header itself, and must work for an operator.
        (("GET", "/auth/config"), Public),
        (("GET", "/auth/login"), Public),
        (("GET", "/auth/callback"), Public),
        (LOGOUT, Public),
        // The user area. Starting a sign-in is open; `/me` needs the user cookie.
        (("GET", "/link"), Public),
        (LINK_START, Public),
        (("GET", "/auth/user/login"), Public),
        (("GET", "/auth/user/fresh"), Public),
        (("GET", "/me/session"), User),
        (("GET", "/me/privacy"), User),
        (("GET", "/me/feature-requests"), User),
        (("POST", "/me/feature-requests"), User),
        (("POST", "/me/unlink"), User),
        (("POST", "/me/erase"), User),
        (("POST", "/me/logout"), User),
        (("GET", "/api/session"), Operator),
        (("GET", "/api/status"), Operator),
        (("GET", "/api/audit"), Operator),
        (("GET", "/api/settings"), Operator),
        (("PUT", "/api/settings/{key}"), Admin),
        // Adding a server or allowing a tool widens what the agent reaches.
        (("GET", "/api/federation/servers"), Operator),
        (("POST", "/api/federation/servers"), Admin),
        (("DELETE", "/api/federation/servers/{name}"), Admin),
        (("GET", "/api/federation/allowlist"), Operator),
        (("POST", "/api/federation/allowlist"), Admin),
        (
            ("DELETE", "/api/federation/allowlist/{server}/{tool}"),
            Admin,
        ),
        (("GET", "/api/channels"), Operator),
        (("POST", "/api/channels"), Admin),
        (("DELETE", "/api/channels/{id}"), Admin),
        // Adding an opt-out purges a person's messages.
        (("GET", "/api/optouts"), Operator),
        (("POST", "/api/optouts"), Admin),
        (("DELETE", "/api/optouts/{platform}/{id}"), Admin),
        // MCP credentials: review and revoke only.
        (("GET", "/api/tokens"), Operator),
        (("DELETE", "/api/tokens/{id}"), Admin),
        (("GET", "/api/feature-requests"), Operator),
        (("PATCH", "/api/feature-requests/{id}"), Admin),
        // A person's own questions, never for a token.
        (("GET", "/api/usage/summary"), Operator),
        (("GET", "/api/usage/people/{id}/questions"), AdminOidc),
        // Anything unclaimed under `/api`. Its writes are admin like every other, so an operator's
        // POST is a 403 rather than a tour of which paths exist.
        (("GET", NO_CORPUS_PATH), Operator),
        (("POST", NO_CORPUS_PATH), Admin),
        (("PUT", NO_CORPUS_PATH), Admin),
        (("PATCH", NO_CORPUS_PATH), Admin),
        (("DELETE", NO_CORPUS_PATH), Admin),
        (("OPTIONS", NO_CORPUS_PATH), Admin),
    ]
};

pub const NO_CORPUS_PATH: &str = "/api/{rest:path}";

/// The only write on the console that is not admin.
pub const LOGOUT: RouteKey = ("POST", "/auth/logout");

/// The `/link` page's form: public, since it starts a sign-in, and same-origin only.
pub const LINK_START: RouteKey = ("POST", "/link");

/// What the console is made of.
pub struct Console {
    pub services: AdminServices,
    pub tokens: Arc<dyn OperatorTokens>,
    /// The built interface.
    pub directory: Option<PathBuf>,
    /// Lowers `cfa_` tokens from admin to operator. Implied by `sign_in`.
    pub oidc_configured: bool,
    pub sign_in: Option<Arc<SignIn>>,
    /// The web user area. It needs `sign_in`, whose client and callback it shares.
    pub user_area: Option<Arc<UserArea>>,
    pub access: HashMap<RouteKey, Access>,
}

impl Console {
    /// The console without sign-in, a user area or an interface.
    pub fn new(services: AdminServices, tokens: Arc<dyn OperatorTokens>) -> Self {
        Self {
            services,
            tokens,
            directory: None,
            oidc_configured: false,
            sign_in: None,
            user_area: None,
            access: ROUTE_ACCESS.into(),
        }
    }

    /// Every route, in the order they are matched.
    pub fn routes(&self) -> Vec<Route> {
        let services = Arc::new(self.services.clone());
        let mut routes = vec![
            Route::new(&services, &["GET"], "/health", health),
            Route::new(&services, &["GET"], "/ready", ready),
        ];
        routes.extend(oidc::routes::routes(
            self.sign_in.clone(),
            self.user_area.clone(),
        ));
        routes.extend(user::routes::routes(self.user_area.as_ref()));
        for handlers in [
            status::routes,
            settings::routes,
            federation::routes,
            channels::routes,
            optouts::routes,
            tokens::routes,
            changes::routes,
            feature_requests::routes,
            usage::routes,
        ] {
            routes.extend(handlers(&services));
        }
        // Every verb: a caller asking to rewrite the audit is told there is no such thing here,
        // rather than which methods exist.
        let verbs = &["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];
        routes.push(Route::new(&services, verbs, NO_CORPUS_PATH, no_corpus));
        routes.push(self.interface());
        routes
    }

    fn interface(&self) -> Route {
        let files = self.directory.as_deref().and_then(ConsoleFiles::open);
        let directory = self.directory.as_ref().map(|d| d.display().to_string());
        if let Some(files) = files {
            tracing::info!(directory, "admin.console_bundle");
            let files = Arc::new(files);
            return Route::new(&files, &[], "/{path:path}", |files, request| async move {
                files.serve(&request).await
            });
        }
        tracing::warn!(
            directory,
            hint = "the API is serving; build the interface and set ADMIN_CONSOLE_DIR",
            "admin.console_bundle_missing"
        );
        Route::new(&Arc::new(()), &["GET"], "/", |_, _| async {
            Ok(html(StatusCode::OK, MISSING_CONSOLE))
        })
    }
}

/// The console application: ports in, one service out.
pub fn build_app(console: Console) -> anyhow::Result<Router> {
    anyhow::ensure!(
        console.user_area.is_none() || console.sign_in.is_some(),
        "the user area signs in through the console's sign-in"
    );
    let routes = console.routes();
    let settings = console.sign_in.as_ref().map(|sign_in| sign_in.settings());
    let public_origin = settings.map(|settings| settings.public_origin());
    let issuer = settings.map(|settings| settings.issuer.clone());
    let sessions = console.sign_in.clone();
    let guarded = Guarded {
        routes: Routes::new(routes, console.access),
        admin: AdminGuard {
            tokens: console.tokens,
            oidc_configured: console.oidc_configured || sessions.is_some(),
            sessions: sessions.map(|sign_in| sign_in as Arc<dyn SessionAuthenticator>),
            public_origin: public_origin.clone(),
        },
        user: UserGuard {
            sign_in: console.user_area.map(|area| Arc::clone(&area.sign_in)),
            public_origin,
        },
    };
    Ok(with_security_headers(
        guarded.into_router(),
        issuer.as_deref(),
    )?)
}

/// Routes behind both guards.
pub struct Guarded {
    pub routes: Routes,
    pub admin: AdminGuard,
    pub user: UserGuard,
}

impl Guarded {
    pub fn into_router(self) -> Router {
        let guarded = Arc::new(self);
        Router::new().fallback(move |request: Incoming| {
            let guarded = Arc::clone(&guarded);
            async move {
                let path = request.uri().path().to_owned();
                // In a task of its own: a browser that goes away must not stop a purge half way, or
                // a refresh between spending one token and storing the next.
                let answer = tokio::spawn(async move { guarded.answer(request).await });
                let answer = answer.await.map_err(anyhow::Error::from).flatten();
                answer.unwrap_or_else(|error| failure(&path, error))
            }
        })
    }

    async fn answer(&self, request: Incoming) -> anyhow::Result<Response> {
        let (parts, body) = request.into_parts();
        let mut request = Request::new(parts, body);
        let found = self.routes.find(&request.method, &request.path);
        let rule = self.routes.rule(&request.method, found.as_ref());
        // Each guard accepts only its own cookie. The console's leaves the `user` rows to the other.
        if let Err(denied) = self.admin.admit(rule, &mut request).await? {
            return Ok(denied.response());
        }
        if let Err(denied) = self.user.admit(rule, &mut request).await? {
            return Ok(denied.response());
        }
        match found {
            Some(found) => dispatch(found, request).await,
            None => Ok(self.unclaimed(&request)),
        }
    }

    /// A path no route claims: a redirect if one claims it with or without a slash at the end.
    fn unclaimed(&self, request: &Request) -> Response {
        let other = match request.path.strip_suffix('/') {
            Some(_) => request.path.trim_end_matches('/').to_owned(),
            None => format!("{}/", request.path),
        };
        if request.path != "/" && self.routes.find(&Method::GET, &other).is_some() {
            let url = request.url_with_path(&other);
            return redirect(StatusCode::TEMPORARY_REDIRECT, &url);
        }
        plain(StatusCode::NOT_FOUND, "Not Found")
    }
}

async fn dispatch(found: Found, request: Request) -> anyhow::Result<Response> {
    match found.answer(request) {
        Some(answer) => answer.await,
        // Not reached with the console's own table: a method without a route has no row.
        None => Ok(plain(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")),
    }
}

/// A refusal says its rule. Anything else says nothing: it is for the log.
fn failure(path: &str, error: anyhow::Error) -> Response {
    match error.downcast::<Refused>() {
        Ok(refused) => refused.into_response(),
        Err(error) => {
            let error = format!("{error:#}");
            tracing::error!(path, error, "admin.handler_failed");
            plain(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
        }
    }
}

/// Liveness, without dependencies: a database blip must not restart the one surface an operator
/// would use to find out about it.
async fn health(_: Arc<AdminServices>, _: Request) -> anyhow::Result<Response> {
    Ok(http::json(StatusCode::OK, &json!({"status": "ok"})))
}

async fn ready(services: Arc<AdminServices>, _: Request) -> anyhow::Result<Response> {
    let reachable = services.status.snapshot().await.database_reachable;
    let (status, word) = if reachable {
        (StatusCode::OK, "ready")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "not_ready")
    };
    let body = json!({"status": word, "database_reachable": reachable});
    Ok(http::json(status, &body))
}

async fn no_corpus(_: Arc<AdminServices>, _: Request) -> anyhow::Result<Response> {
    Ok(http::json(
        StatusCode::NOT_FOUND,
        &json!({"error": NO_CORPUS}),
    ))
}
