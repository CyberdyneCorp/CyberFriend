//! The `/me` guard: a user session, and nothing else, reaches a user route.
//!
//! The mirror of `AdminGuard`. That one reads only the console's cookie or a bearer token and never
//! grants a `user` row; this one reads only the user cookie and grants nothing but `user` rows.
//!
//! Everything under `/me` is guarded here, and refused there without a `user` row, so the static
//! bundle's catch-all cannot open the prefix. A request with an `Authorization` header is refused: no
//! bearer token is a user credential.
use std::sync::Arc;

use axum::http::header;

use super::service::{UserPrincipal, UserSignIn};
use crate::admin::{
    access::{Access, Rule},
    auth::{CROSS_SITE, NO_RULE, UNAUTHENTICATED, Verdict, same_site},
    http::{Cookie, Request, cookie_value},
};

/// The user area's session: an opaque id.
pub const USER_COOKIE: Cookie = Cookie {
    name: "__Host-cf_user",
    same_site: "strict",
};

pub const USER_PREFIX: &str = "/me";

pub struct UserGuard {
    /// `None` when the user area is off, which refuses everything it guards.
    pub sign_in: Option<Arc<UserSignIn>>,
    pub public_origin: Option<String>,
}

impl UserGuard {
    /// Lets the request through, with its account set if this guards the route, or refuses it.
    pub async fn admit(&self, rule: Rule, request: &mut Request) -> Verdict<()> {
        if !guards(rule, &request.path) {
            return Ok(Ok(()));
        }
        let outcome = match self.authenticate(request).await? {
            Ok(_) if rule.access != Some(Access::User) => Err(NO_RULE),
            outcome => outcome,
        };
        Ok(match outcome {
            Ok(user) => {
                request.user = Some(Arc::new(user));
                Ok(())
            }
            Err(denied) => {
                let status = denied.status.as_u16();
                tracing::info!(path = request.path, status, "user.refused");
                Err(denied)
            }
        })
    }

    async fn authenticate(&self, request: &Request) -> Verdict<UserPrincipal> {
        if request.headers.contains_key(header::AUTHORIZATION) {
            return Ok(Err(UNAUTHENTICATED));
        }
        let session_id = cookie_value(&request.headers, USER_COOKIE.name);
        let (Some(sign_in), Some(session_id)) = (&self.sign_in, session_id) else {
            return Ok(Err(UNAUTHENTICATED));
        };
        if !same_site(request, self.public_origin.as_deref()) {
            return Ok(Err(CROSS_SITE));
        }
        sign_in.authenticate(&session_id).await
    }
}

fn guards(rule: Rule, path: &str) -> bool {
    let below = path.strip_prefix(USER_PREFIX);
    let is_below = below.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    is_below || rule.access == Some(Access::User)
}
