//! Console authentication: the credential names the principal, and nothing else does.
//!
//! - **Only the credential decides.** No header, query parameter or body field selects an operator,
//!   so an asserted identity has nothing to aim at.
//! - **One refusal, four causes.** Missing, malformed, unknown and revoked credentials get
//!   byte-identical answers. A refusal that says which one it was enumerates who holds a token.
//! - **The credential also decides the role.** A `cfa_` token is admin while no identity provider is
//!   configured, and operator (read-only) once one is: admin then comes only from the provider's
//!   role, which is named, managed and revocable there.
//! - **A bearer header wins.** A request with `Authorization` is judged by it alone, and its cookies
//!   are removed before anything else sees it. A request on a session cookie must carry the
//!   console's CSRF header on anything that is not a read, and every non-read with an `Origin` must
//!   come from the console's own.
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use axum::{
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
pub use cyberfriend_core::admin::auth::*;

use super::{
    access::{Access, Rule, permits},
    http::{Cookie, Request, content, cookie_value, header_values, latin1, with_header},
};

/// No authenticated principal is in scope. An unattributed change must be impossible to express.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("no authenticated principal in this request")]
pub struct Unauthenticated;

/// How the principal authenticated: a session at the identity provider, or a `cfa_` token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    Oidc,
    Token,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Oidc => "oidc",
            Self::Token => "token",
        }
    }
}

/// Who is acting on this request, and with which roles.
///
/// `subject` is the stable identity (the operator's name, or the OIDC `sub`) and `display` is what a
/// screen shows. Only made from a verified credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Principal {
    pub subject: String,
    pub display: String,
    pub roles: BTreeSet<Role>,
    pub via: Via,
}

impl Principal {
    /// Admin implies operator.
    pub fn has(&self, role: Role) -> bool {
        self.roles.contains(&role) || self.roles.contains(&Role::Admin)
    }

    /// Admin until an issuer is configured, then operator only: a leaked token reads counts and
    /// configuration and changes nothing. Unsetting the issuer rolls back.
    pub fn for_token(operator: &Operator, oidc_configured: bool) -> Self {
        let mut roles = BTreeSet::from([Role::Operator]);
        if !oidc_configured {
            roles.insert(Role::Admin);
        }
        Self {
            subject: operator.name().to_owned(),
            display: operator.name().to_owned(),
            roles,
            via: Via::Token,
        }
    }

    /// Who the change record names. A signed-in person is `oidc:<sub>`, which no operator's name can
    /// be, with the email kept beside it.
    pub fn actor(&self) -> Actor {
        match self.via {
            Via::Token => Actor {
                name: self.subject.clone(),
                display: None,
            },
            Via::Oidc => Actor {
                name: format!("{OIDC_ACTOR_PREFIX}{}", self.subject),
                display: (self.display != self.subject).then(|| self.display.clone()),
            },
        }
    }
}

// --- request authentication --------------------------------------------

/// The console's session: an opaque id.
pub const SESSION_COOKIE: Cookie = Cookie {
    name: "__Host-cf_admin",
    same_site: "strict",
};

/// Binds a sign-in to the browser that started it. Lax, not Strict: the callback is a cross-site
/// navigation from the issuer, and a Strict cookie is not sent on one.
pub const LOGIN_COOKIE: Cookie = Cookie {
    name: "__Host-cf_login",
    same_site: "lax",
};

/// Required, with the value `1`, on every request on a session that is not a read. A cross-site form
/// cannot set it, and a cross-site `fetch` with it needs a preflight this server never grants.
pub const CSRF_HEADER: &str = "x-cyberfriend-console";

/// A refusal decided while authenticating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Denied {
    pub status: StatusCode,
    pub body: &'static str,
}

impl Denied {
    const fn forbidden(body: &'static str) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            body,
        }
    }

    pub fn response(self) -> Response {
        let response = content(self.status, "application/json", self.body);
        if self.status == StatusCode::UNAUTHORIZED {
            let realm = "Bearer realm=\"chatmemory-admin\"";
            return with_header(response, header::WWW_AUTHENTICATE, realm);
        }
        response
    }
}

pub const UNAUTHENTICATED: Denied = Denied {
    status: StatusCode::UNAUTHORIZED,
    body: r#"{"error":"unauthorized"}"#,
};
pub const NO_CONSOLE_ACCESS: Denied = Denied::forbidden(r#"{"error":"no console access"}"#);
pub const CROSS_SITE: Denied = Denied::forbidden(r#"{"error":"cross-site request refused"}"#);
pub const REQUIRES_ADMIN: Denied = Denied::forbidden(r#"{"error":"requires admin"}"#);
/// The access table has no row for the route.
pub const NO_RULE: Denied = Denied::forbidden(r#"{"error":"forbidden"}"#);

/// A decision about a caller. The outer error is a store that could not be asked.
pub type Verdict<T> = anyhow::Result<Result<T, Denied>>;

/// Turns a session cookie into a principal, refreshed if due.
#[async_trait]
pub trait SessionAuthenticator: Send + Sync {
    async fn authenticate(&self, session_id: &str) -> Verdict<Principal>;
}

pub fn bearer_token(header: &str) -> Option<&str> {
    let (scheme, value) = header.split_once(' ')?;
    let value = value.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !value.is_empty()).then_some(value)
}

/// An `Origin`, when sent, must be the console's own. Scripts send none. Without sign-in no public
/// origin is known, and any single one is accepted.
pub fn origin_allowed(headers: &HeaderMap, public_origin: Option<&str>) -> bool {
    match header_values(headers, header::ORIGIN)[..] {
        [] => true,
        [origin] => public_origin.is_none_or(|public| latin1(origin) == public),
        _ => false,
    }
}

pub fn csrf_header_present(headers: &HeaderMap) -> bool {
    matches!(header_values(headers, CSRF_HEADER)[..], [value] if value == "1")
}

/// Whether a request on a session cookie may do what it asks: a read, or a write the console's own
/// page sent.
pub fn same_site(request: &Request, public_origin: Option<&str>) -> bool {
    let headers = &request.headers;
    request.is_read() || (csrf_header_present(headers) && origin_allowed(headers, public_origin))
}

/// Authenticates console requests and holds them to their route's role.
pub struct AdminGuard {
    pub tokens: Arc<dyn OperatorTokens>,
    /// Whether sign-in is configured, which lowers tokens to operator.
    pub oidc_configured: bool,
    pub sessions: Option<Arc<dyn SessionAuthenticator>>,
    /// The only `Origin` a non-read may come from.
    pub public_origin: Option<String>,
}

/// Everything below is authenticated before anything else is asked, whatever claims the path.
pub const API_PREFIX: &str = "/api";

impl AdminGuard {
    /// Lets the request through, with its principal set if the route needs one, or refuses it.
    pub async fn admit(&self, rule: Rule, request: &mut Request) -> Verdict<()> {
        if is_open(rule, &request.path) {
            return Ok(Ok(()));
        }
        let principal = match self.authenticate(request).await? {
            Ok(principal) => principal,
            Err(denied) => {
                let status = denied.status.as_u16();
                tracing::info!(path = request.path, status, "admin.refused");
                return Ok(Err(denied));
            }
        };
        if !permits(&principal, rule.access) {
            let required = rule.access.map(Access::as_str);
            tracing::info!(
                path = request.path,
                principal = principal.subject,
                required,
                "admin.forbidden"
            );
            let denied = rule.access.map_or(NO_RULE, |_| REQUIRES_ADMIN);
            return Ok(Err(denied));
        }
        request.principal = Some(principal);
        Ok(Ok(()))
    }

    async fn authenticate(&self, request: &mut Request) -> Verdict<Principal> {
        let presented: Vec<String> = header_values(&request.headers, header::AUTHORIZATION)
            .into_iter()
            .map(latin1)
            .collect();
        if presented.is_empty() {
            return self.by_session(request).await;
        }
        // The session is not read, refreshed or used as a fallback beside a bearer.
        request.headers.remove(header::COOKIE);
        let Some(principal) = self.by_bearer(&presented).await? else {
            return Ok(Err(UNAUTHENTICATED));
        };
        let origin = self.public_origin.as_deref();
        if !request.is_read() && !origin_allowed(&request.headers, origin) {
            return Ok(Err(CROSS_SITE));
        }
        Ok(Ok(principal))
    }

    /// Exactly one. With two, a proxy in front that reads the other one would disagree about who
    /// acted, and attribution is the product here.
    async fn by_bearer(&self, presented: &[String]) -> anyhow::Result<Option<Principal>> {
        let [only] = presented else {
            return Ok(None);
        };
        let Some(token) = bearer_token(only) else {
            return Ok(None);
        };
        let operator = self.tokens.operator_for_token(token).await?;
        Ok(operator.map(|operator| Principal::for_token(&operator, self.oidc_configured)))
    }

    async fn by_session(&self, request: &Request) -> Verdict<Principal> {
        let session_id = cookie_value(&request.headers, SESSION_COOKIE.name);
        let (Some(sessions), Some(session_id)) = (&self.sessions, session_id) else {
            return Ok(Err(UNAUTHENTICATED));
        };
        // Before the session is touched: a cross-site request must not even cause a refresh.
        if !same_site(request, self.public_origin.as_deref()) {
            return Ok(Err(CROSS_SITE));
        }
        sessions.authenticate(&session_id).await
    }
}

/// Whether the console leaves the request alone: a public row, a path no route claims, or a row of
/// the user area, which its own guard protects. Never below the prefix: the bundle's mount claims
/// `/api` and `/apix` too, and its public row must not open them.
fn is_open(rule: Rule, path: &str) -> bool {
    let left_open = matches!(rule.access, Some(Access::Public | Access::User));
    !path.starts_with(API_PREFIX) && (left_open || !rule.matched)
}
