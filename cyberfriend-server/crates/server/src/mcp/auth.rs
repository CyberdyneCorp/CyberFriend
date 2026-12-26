//! Authentication for the MCP surface: the credential decides the viewer.
//!
//! Two things happen here and nowhere else: a bearer token is exchanged for a person through a
//! mapping on the server, then for a [`Viewer`] through the ACL resolver, and that viewer is put
//! into the request, where the tools read it.
//!
//! Tools never receive the viewer as an argument, and the request has no field that names one. An
//! impersonation attempt therefore has nothing to aim at: extra arguments, extra headers and forged
//! bodies all reach code that does not read them.
use std::{fmt, sync::Arc};

use async_trait::async_trait;
use axum::{
    Router,
    extract::{Request, State},
    http::{
        Extensions, HeaderMap, StatusCode,
        header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE},
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::tokens::{IssuedToken, TokenDirectory, TokenRecord, TokenStore, hash_token},
    domain::identity::{PersonRef, Viewer},
    ports::acl::AclResolver,
    pytext::strip,
};
use sqlx::{PgExecutor, PgPool};

pub const PLATFORM: &str = "discord";

/// Every path that starts with this needs a credential.
pub const PROTECTED_PREFIX: &str = "/mcp";

/// No authenticated viewer in the request. An unauthenticated read must be impossible to express,
/// not merely unlikely to occur, so there is no permissive default.
#[derive(Debug, thiserror::Error)]
#[error("no authenticated viewer in this request")]
pub struct Unauthenticated;

/// The viewer the credential on this request established.
///
/// Fails only if the guard was taken out: that must refuse rather than serve the corpus to an
/// anonymous caller.
pub fn current_viewer(request: &Extensions) -> Result<&Viewer, Unauthenticated> {
    request.get().ok_or(Unauthenticated)
}

// --- storage ---------------------------------------------------------------------

/// An opted-out person never authenticates, whatever row exists. Opting out deletes their tokens,
/// but issuing one has no guard, so the check sits where the credential is honoured.
const LOOKUP_TOKEN: &str = "
SELECT t.platform, t.platform_user_id FROM mcp_token t
WHERE t.token_hash = $1 AND t.revoked_at IS NULL
  AND NOT EXISTS (
      SELECT 1 FROM person_platform_id p
      JOIN person_opt_out o ON o.person_id = p.person_id
      WHERE p.platform = t.platform AND p.platform_user_id = t.platform_user_id
  )";

const INSERT_TOKEN: &str = "
INSERT INTO mcp_token (token_hash, platform, platform_user_id, label)
VALUES ($1, $2, $3, $4)";

const REVOKE_PERSON_TOKENS: &str = "
UPDATE mcp_token SET revoked_at = now()
WHERE platform = $1 AND platform_user_id = $2 AND revoked_at IS NULL";

const ACTIVE_TOKENS: &str = "
SELECT token_hash, platform, platform_user_id, label, issued_at
FROM mcp_token WHERE revoked_at IS NULL ORDER BY issued_at";

/// The mapping from a token to a person, stored as hashes.
///
/// Every write is scoped to one person, so rotating or revoking a credential never touches anyone
/// else's: the property that decides whether rotation actually happens when it should.
///
/// The table comes from the migrations. A process that created it itself would hide a database
/// nobody migrated.
#[derive(Clone, Debug)]
pub struct PostgresTokenStore {
    pool: PgPool,
}

impl PostgresTokenStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

async fn insert(database: impl PgExecutor<'_>, issued: &IssuedToken) -> sqlx::Result<()> {
    sqlx::query(INSERT_TOKEN)
        .bind(&issued.token_hash)
        .bind(&issued.person.platform)
        .bind(issued.person.platform_user_id)
        .bind(&issued.label)
        .execute(database)
        .await?;
    Ok(())
}

async fn revoke(database: impl PgExecutor<'_>, person: &PersonRef) -> sqlx::Result<u64> {
    let revoked = sqlx::query(REVOKE_PERSON_TOKENS)
        .bind(&person.platform)
        .bind(person.platform_user_id)
        .execute(database)
        .await?;
    Ok(revoked.rows_affected())
}

#[async_trait]
impl TokenDirectory for PostgresTokenStore {
    async fn revoke(&self, person: &PersonRef) -> anyhow::Result<u64> {
        Ok(revoke(&self.pool, person).await?)
    }

    async fn active_tokens(&self) -> anyhow::Result<Vec<TokenRecord>> {
        let rows: Vec<(String, String, i64, String, DateTime<Utc>)> =
            sqlx::query_as(ACTIVE_TOKENS).fetch_all(&self.pool).await?;
        let records =
            rows.into_iter().map(
                |(token_hash, platform, user_id, label, issued_at)| TokenRecord {
                    person: PersonRef::new(platform, user_id),
                    token_hash,
                    label,
                    issued_at,
                    revoked_at: None,
                },
            );
        Ok(records.collect())
    }
}

#[async_trait]
impl TokenStore for PostgresTokenStore {
    async fn person_for_token(&self, token: &str) -> anyhow::Result<Option<PersonRef>> {
        let found: Option<(String, i64)> = sqlx::query_as(LOOKUP_TOKEN)
            .bind(hash_token(token))
            .fetch_optional(&self.pool)
            .await?;
        Ok(found.map(|(platform, user_id)| PersonRef::new(platform, user_id)))
    }

    async fn issue(&self, person: &PersonRef, label: &str) -> anyhow::Result<IssuedToken> {
        let issued = IssuedToken::mint(person.clone(), label);
        insert(&self.pool, &issued).await?;
        Ok(issued)
    }

    /// In one transaction, so a crash between the two steps cannot leave the person with no working
    /// credential and no record of why.
    async fn rotate(&self, person: &PersonRef, label: &str) -> anyhow::Result<IssuedToken> {
        let issued = IssuedToken::mint(person.clone(), label);
        let mut transaction = self.pool.begin().await?;
        revoke(&mut *transaction, person).await?;
        insert(&mut *transaction, &issued).await?;
        transaction.commit().await?;
        Ok(issued)
    }
}

// --- request authentication --------------------------------------------------------

/// Turns a credential into a viewer. The only path to a viewer there is.
#[derive(Clone)]
pub struct Authenticator {
    tokens: Arc<dyn TokenStore>,
    acl: Arc<dyn AclResolver>,
}

impl fmt::Debug for Authenticator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Authenticator")
    }
}

impl Authenticator {
    pub fn new(tokens: Arc<dyn TokenStore>, acl: Arc<dyn AclResolver>) -> Self {
        Self { tokens, acl }
    }

    /// Permissions are resolved now, not stored with the token: a revoked role takes effect on the
    /// next call.
    pub async fn viewer_for_token(&self, token: &str) -> anyhow::Result<Option<Viewer>> {
        match self.tokens.person_for_token(token).await? {
            Some(person) => Ok(Some(self.acl.resolve_viewer(&person).await?)),
            None => Ok(None),
        }
    }

    async fn viewer_for(&self, headers: &HeaderMap) -> anyhow::Result<Option<Viewer>> {
        match presented_token(headers) {
            Some(token) => self.viewer_for_token(&token).await,
            None => Ok(None),
        }
    }
}

/// The bearer credential in the value of an `Authorization` header.
pub fn bearer_token(header: Option<&str>) -> Option<&str> {
    let (scheme, value) = header?.split_once(' ')?;
    let value = strip(value);
    (scheme.eq_ignore_ascii_case("bearer") && !value.is_empty()).then_some(value)
}

/// The credential of a request that carries exactly one.
///
/// Of two, a proxy in front may have read the other one and would disagree with us about who
/// called. An ambiguous caller is refused, not guessed at.
fn presented_token(headers: &HeaderMap) -> Option<String> {
    let mut presented = headers.get_all(AUTHORIZATION).iter();
    let only = presented.next().filter(|_| presented.next().is_none())?;
    // Latin-1, as HTTP defines header bytes: a refused credential is no reason for another answer.
    let text: String = only.as_bytes().iter().copied().map(char::from).collect();
    bearer_token(Some(&text)).map(str::to_owned)
}

/// Puts `app` behind the credential: whatever starts with [`PROTECTED_PREFIX`] is refused without
/// one, and gets the viewer with one.
///
/// Compares the path that `app` itself routes on, so the guard and the routes agree also when
/// `app` is mounted below a prefix.
pub fn require_credential(app: Router, authenticator: Authenticator) -> Router {
    app.layer(middleware::from_fn_with_state(authenticator, guard))
}

async fn guard(
    State(authenticator): State<Authenticator>,
    mut request: Request,
    next: Next,
) -> Response {
    if !request.uri().path().starts_with(PROTECTED_PREFIX) {
        // An orchestrator that probes health holds no credential, and learns no message content.
        return next.run(request).await;
    }
    match authenticator.viewer_for(request.headers()).await {
        Ok(Some(viewer)) => {
            request.extensions_mut().insert(viewer);
            next.run(request).await
        }
        Ok(None) => unauthorized(request.uri().path()),
        Err(error) => {
            tracing::error!(error = format!("{error:#}"), "mcp.authentication_failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
        }
    }
}

/// The same bytes for a missing, malformed, unknown and revoked credential, so the endpoint cannot
/// tell anyone who holds a token.
fn unauthorized(path: &str) -> Response {
    tracing::info!(path, "mcp.unauthenticated");
    let headers = [
        (CONTENT_TYPE, "application/json"),
        (WWW_AUTHENTICATE, "Bearer realm=\"chatmemory\""),
    ];
    let body = r#"{"error":"unauthorized"}"#;
    (StatusCode::UNAUTHORIZED, headers, body).into_response()
}
