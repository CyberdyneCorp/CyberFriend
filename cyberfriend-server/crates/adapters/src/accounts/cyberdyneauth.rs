//! The provisioning contract CyberdyneAuth and Pyloros share, behind `AccountProvisioner`.
//!
//! Two calls, both to the configured issuer:
//!
//! 1. A `client_credentials` token for the provisioning client, scope `users:provision` only, from
//!    the token endpoint the issuer's discovery document names. The discovery `issuer` must be the
//!    configured one, as in the console's sign-in. The token is kept until shortly before it
//!    expires; a 401 from the endpoint drops it and the call is tried once more.
//! 2. `POST {issuer}/api/v1/users/provision` with `{email, name?, locale?}`: exactly the fields of
//!    `ProvisioningRequest`, absent ones left out.
//!
//! The answers the contract allows:
//!
//! - 202: accepted, whatever the issuer did with it. The body has nothing to learn from, so it is
//!   not looked at.
//! - 429: the per-client limit, `RateLimited`.
//! - 422: the name was refused, `InvalidName`.
//! - anything else, or no answer: `Unavailable`.
//!
//! Nothing here logs the email, the name or a token: only statuses.
use std::{
    fmt,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use cyberfriend_core::ports::accounts::{
    AccountProvisioner, ProvisioningFailed, ProvisioningRequest,
};
use serde_json::{Map, Value, json};
use tokio::sync::OnceCell;

use crate::oidc_client::{
    IssuerAnswer, IssuerHttp, Monotonic, client_auth, system_monotonic, token_auth_methods,
};

const DISCOVERY_PATH: &str = "/.well-known/openid-configuration";
const PROVISION_PATH: &str = "/api/v1/users/provision";
const SCOPE: &str = "users:provision";
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// A token this close to expiring is renewed rather than sent.
const TOKEN_EXPIRY_MARGIN_SECONDS: f64 = 30.0;
/// Assumed when the token response carries no `expires_in`.
const DEFAULT_TOKEN_LIFETIME_SECONDS: f64 = 60.0;

/// The provisioning client: not the console's sign-in client.
#[derive(Clone)]
pub struct ProvisioningClient {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
}

impl fmt::Debug for ProvisioningClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProvisioningClient")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

struct Endpoint {
    token_endpoint: String,
    auth_methods: Vec<String>,
}

#[derive(Clone)]
struct Token {
    value: String,
    obtained_at: Instant,
    lifetime_seconds: f64,
}

impl Token {
    fn is_fresh(&self, now: Instant) -> bool {
        let age = now.saturating_duration_since(self.obtained_at);
        self.lifetime_seconds - TOKEN_EXPIRY_MARGIN_SECONDS > age.as_secs_f64()
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Token")
            .field("lifetime_seconds", &self.lifetime_seconds)
            .finish_non_exhaustive()
    }
}

/// `AccountProvisioner` over the contract above.
pub struct CyberdyneAuthProvisioner {
    client: ProvisioningClient,
    http: IssuerHttp,
    monotonic: Monotonic,
    endpoint: OnceCell<Endpoint>,
    token: Mutex<Option<Token>>,
}

impl fmt::Debug for CyberdyneAuthProvisioner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CyberdyneAuthProvisioner")
            .field("client", &self.client)
            .field("token", &*self.kept_token())
            .finish_non_exhaustive()
    }
}

impl CyberdyneAuthProvisioner {
    /// `http` is usually built with [`TIMEOUT`].
    pub fn new(mut client: ProvisioningClient, http: IssuerHttp) -> Self {
        client
            .issuer
            .truncate(client.issuer.trim_end_matches('/').len());
        Self {
            client,
            http,
            monotonic: system_monotonic(),
            endpoint: OnceCell::new(),
            token: Mutex::new(None),
        }
    }

    pub fn with_clock(self, monotonic: Monotonic) -> Self {
        Self { monotonic, ..self }
    }

    fn kept_token(&self) -> MutexGuard<'_, Option<Token>> {
        self.token.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn provision(
        &self,
        request: &ProvisioningRequest,
    ) -> Result<IssuerAnswer, ProvisioningFailed> {
        let token = self.access_token().await?;
        let url = format!("{}{PROVISION_PATH}", self.client.issuer);
        self.http
            .post_json(&url, &provision_body(request), &token)
            .await
            .map_err(unreachable)
    }

    async fn access_token(&self) -> Result<String, ProvisioningFailed> {
        let now = (self.monotonic)();
        if let Some(token) = self.kept_token().as_ref().filter(|t| t.is_fresh(now)) {
            return Ok(token.value.clone());
        }
        let endpoint = self.endpoint.get_or_try_init(|| self.discover()).await?;
        let (form, authorization) = client_auth(
            vec![
                ("grant_type", "client_credentials".into()),
                ("scope", SCOPE.into()),
            ],
            &self.client.client_id,
            &self.client.client_secret,
            &endpoint.auth_methods,
        );
        let answer = self
            .http
            .post_form(&endpoint.token_endpoint, &form, authorization)
            .await
            .map_err(unreachable)?;
        if answer.status != 200 {
            tracing::warn!(
                status = answer.status,
                "accounts.provisioning_token_refused"
            );
            return Err(unavailable("token request refused"));
        }
        let token = bearer(&answer.json_object().unwrap_or_default(), now)?;
        let value = token.value.clone();
        *self.kept_token() = Some(token);
        Ok(value)
    }

    async fn discover(&self) -> Result<Endpoint, ProvisioningFailed> {
        let url = format!("{}{DISCOVERY_PATH}", self.client.issuer);
        let answer = self.http.get(&url, None).await.map_err(unreachable)?;
        let doc = match answer.status {
            200 => answer.json_object().unwrap_or_default(),
            _ => Map::new(),
        };
        let issuer = doc.get("issuer").and_then(Value::as_str);
        if issuer.map(|i| i.trim_end_matches('/')) != Some(&self.client.issuer) {
            return Err(unavailable("discovery names a different issuer"));
        }
        let Some(token_endpoint) = text(&doc, "token_endpoint") else {
            return Err(unavailable("discovery names no token endpoint"));
        };
        Ok(Endpoint {
            token_endpoint,
            auth_methods: token_auth_methods(&doc),
        })
    }
}

#[async_trait]
impl AccountProvisioner for CyberdyneAuthProvisioner {
    async fn request_account(
        &self,
        request: &ProvisioningRequest,
    ) -> Result<(), ProvisioningFailed> {
        let mut answer = self.provision(request).await?;
        if answer.status == 401 {
            // Revoked or rotated early: one fresh token, then the answer stands.
            *self.kept_token() = None;
            answer = self.provision(request).await?;
        }
        require_accepted(answer.status)
    }
}

/// `{email, name?, locale?}`: the request's fields, absent ones left out.
pub fn provision_body(request: &ProvisioningRequest) -> Value {
    let mut body = json!({"email": request.email});
    for (field, value) in [("name", &request.name), ("locale", &request.locale)] {
        if let Some(value) = value.as_deref().filter(|v| !v.is_empty()) {
            body[field] = value.into();
        }
    }
    body
}

fn require_accepted(status: u16) -> Result<(), ProvisioningFailed> {
    if status == 202 {
        return Ok(());
    }
    tracing::info!(status, "accounts.provisioning_answer");
    Err(match status {
        429 => ProvisioningFailed::RateLimited("per-client limit".into()),
        422 => ProvisioningFailed::InvalidName("name refused".into()),
        _ => unavailable(&format!("unexpected status {status}")),
    })
}

fn bearer(body: &Map<String, Value>, now: Instant) -> Result<Token, ProvisioningFailed> {
    let Some(value) = text(body, "access_token") else {
        return Err(unavailable("token response has no access token"));
    };
    let token_type = body.get("token_type").and_then(Value::as_str);
    if !token_type.is_some_and(|t| t.eq_ignore_ascii_case("bearer")) {
        return Err(unavailable("token response is not a bearer token"));
    }
    let lifetime = body.get("expires_in").and_then(Value::as_f64);
    Ok(Token {
        value,
        obtained_at: now,
        lifetime_seconds: lifetime.unwrap_or(DEFAULT_TOKEN_LIFETIME_SECONDS),
    })
}

/// A field that is a string and not empty.
fn text(body: &Map<String, Value>, name: &str) -> Option<String> {
    let value = body.get(name).and_then(Value::as_str);
    value.filter(|v| !v.is_empty()).map(str::to_owned)
}

fn unavailable(reason: &str) -> ProvisioningFailed {
    ProvisioningFailed::Unavailable(reason.to_owned())
}

fn unreachable(_: reqwest::Error) -> ProvisioningFailed {
    unavailable("provisioning endpoint unreachable")
}
