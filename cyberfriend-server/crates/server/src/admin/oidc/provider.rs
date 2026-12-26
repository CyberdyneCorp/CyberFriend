//! The issuer over HTTP: discovery, keys, tokens, userinfo, revocation.
//!
//! The issuer is CyberdyneAuth or Pyloros. Nothing here asks which: endpoints and client
//! authentication come from discovery, and fields only one of them sends are optional.
//!
//! Discovery is fetched once and cached. Its `issuer` must be the configured one (OIDC Discovery
//! 4.3), and it is discovery's value that tokens are checked against. The key set is cached by key
//! id and refetched when an unknown `kid` arrives, at most once a minute, so a token with a made-up
//! `kid` cannot make the console hammer the issuer.
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use cyberfriend_adapters::oidc_client::{
    Form, IssuerAnswer, IssuerHttp, Monotonic, client_auth, system_monotonic, token_auth_methods,
    with_query,
};
use serde_json::{Map, Value};
use tokio::sync::{Mutex, OnceCell, RwLock};
use url::Url;

use super::{
    config::SignInSettings,
    verify::{KeySource, VerificationKey},
};

const DISCOVERY_PATH: &str = "/.well-known/openid-configuration";
const JWKS_MIN_INTERVAL: Duration = Duration::from_secs(60);
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// The issuer could not be reached, or answered with something unusable.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ProviderUnavailable(String);

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TokenRequestError {
    /// The token endpoint refused the grant. Holds its `error` code only.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Unavailable(#[from] ProviderUnavailable),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: String,
    pub jwks_uri: String,
    pub end_session_endpoint: Option<String>,
    pub revocation_endpoint: Option<String>,
    pub token_auth_methods: Vec<String>,
}

/// What a grant returned. No `Debug`: it is nothing but tokens.
#[derive(Clone, PartialEq, Eq)]
pub struct TokenResponse {
    pub access_token: String,
    pub id_token: Option<String>,
    pub refresh_token: Option<String>,
    /// Seconds. Pyloros does not say.
    pub refresh_expires_in: Option<i64>,
}

/// What a sign-in asks the authorization endpoint for.
#[derive(Clone, Copy, Debug, Default)]
pub struct AuthorizationRequest<'a> {
    pub state: &'a str,
    pub nonce: &'a str,
    pub challenge: &'a str,
    /// Seconds.
    pub max_age: Option<i64>,
    pub prompt: Option<&'a str>,
}

#[derive(Default)]
struct KeySet {
    keys: BTreeMap<String, VerificationKey>,
    fetched_at: Option<Instant>,
}

impl KeySet {
    fn get(&self, kid: Option<&str>) -> Option<VerificationKey> {
        match kid {
            Some(kid) => self.keys.get(kid).cloned(),
            // No `kid`: acceptable only when there is exactly one key to mean.
            None if self.keys.len() == 1 => self.keys.values().next().cloned(),
            None => None,
        }
    }
}

/// The one object in the console that talks to the issuer.
pub struct OidcProvider {
    settings: SignInSettings,
    http: IssuerHttp,
    monotonic: Monotonic,
    discovery: OnceCell<Discovery>,
    keys: RwLock<KeySet>,
    /// Held while the key set is fetched, so requests waiting for one key cause one fetch.
    fetching_keys: Mutex<()>,
}

impl OidcProvider {
    /// `http` is usually built with [`TIMEOUT`].
    pub fn new(settings: SignInSettings, http: IssuerHttp) -> Self {
        Self {
            settings,
            http,
            monotonic: system_monotonic(),
            discovery: OnceCell::new(),
            keys: RwLock::default(),
            fetching_keys: Mutex::default(),
        }
    }

    pub fn with_clock(self, monotonic: Monotonic) -> Self {
        Self { monotonic, ..self }
    }

    pub async fn discovery(&self) -> Result<&Discovery, ProviderUnavailable> {
        self.discovery
            .get_or_try_init(|| self.fetch_discovery())
            .await
    }

    pub async fn issuer(&self) -> Result<&str, ProviderUnavailable> {
        Ok(&self.discovery().await?.issuer)
    }

    async fn fetch_discovery(&self) -> Result<Discovery, ProviderUnavailable> {
        let configured = self.settings.issuer.trim_end_matches('/');
        let doc = self
            .get_json(&format!("{configured}{DISCOVERY_PATH}"), None)
            .await?;
        let issuer = text(&doc, "issuer")?;
        if issuer.trim_end_matches('/') != configured {
            return Err(unavailable("discovery names a different issuer"));
        }
        Ok(Discovery {
            issuer,
            authorization_endpoint: text(&doc, "authorization_endpoint")?,
            token_endpoint: text(&doc, "token_endpoint")?,
            userinfo_endpoint: text(&doc, "userinfo_endpoint")?,
            jwks_uri: text(&doc, "jwks_uri")?,
            end_session_endpoint: optional_text(&doc, "end_session_endpoint"),
            revocation_endpoint: optional_text(&doc, "revocation_endpoint"),
            token_auth_methods: token_auth_methods(&doc),
        })
    }

    async fn may_refetch_keys(&self) -> bool {
        let Some(fetched_at) = self.keys.read().await.fetched_at else {
            return true;
        };
        (self.monotonic)().saturating_duration_since(fetched_at) >= JWKS_MIN_INTERVAL
    }

    async fn fetch_keys(&self) -> Result<(), ProviderUnavailable> {
        let doc = self
            .get_json(&self.discovery().await?.jwks_uri, None)
            .await?;
        let entries = doc.get("keys").and_then(Value::as_array);
        *self.keys.write().await = KeySet {
            keys: signing_keys(entries.map_or(&[], Vec::as_slice)),
            fetched_at: Some((self.monotonic)()),
        };
        Ok(())
    }

    // --- the flow ---

    pub async fn authorization_url(
        &self,
        request: AuthorizationRequest<'_>,
    ) -> Result<String, ProviderUnavailable> {
        let redirect_uri = self.settings.redirect_uri();
        let max_age = request.max_age.map(|seconds| seconds.to_string());
        let mut params = vec![
            ("response_type", "code"),
            ("client_id", &self.settings.client_id),
            ("redirect_uri", &redirect_uri),
            ("scope", &self.settings.scopes),
            ("state", request.state),
            ("nonce", request.nonce),
            ("code_challenge", request.challenge),
            ("code_challenge_method", "S256"),
        ];
        params.extend(max_age.as_deref().map(|value| ("max_age", value)));
        params.extend(request.prompt.map(|value| ("prompt", value)));
        let endpoint = &self.discovery().await?.authorization_endpoint;
        Ok(with_query(endpoint, &params))
    }

    pub async fn exchange_code(
        &self,
        code: &str,
        verifier: &str,
    ) -> Result<TokenResponse, TokenRequestError> {
        self.request_tokens(vec![
            ("grant_type", "authorization_code".into()),
            ("code", code.into()),
            ("redirect_uri", self.settings.redirect_uri()),
            ("code_verifier", verifier.into()),
        ])
        .await
    }

    pub async fn refresh(&self, refresh_token: &str) -> Result<TokenResponse, TokenRequestError> {
        self.request_tokens(vec![
            ("grant_type", "refresh_token".into()),
            ("refresh_token", refresh_token.into()),
        ])
        .await
    }

    pub async fn userinfo(
        &self,
        access_token: &str,
    ) -> Result<Map<String, Value>, ProviderUnavailable> {
        let endpoint = &self.discovery().await?.userinfo_endpoint;
        self.get_json(endpoint, Some(access_token)).await
    }

    /// Best effort: the session is already revoked on our side.
    pub async fn revoke(&self, refresh_token: &str) {
        let form = vec![
            ("token", refresh_token.into()),
            ("token_type_hint", "refresh_token".into()),
        ];
        if let Err(error) = self.request_revocation(form).await {
            tracing::warn!(%error, "admin.oidc.revoke_failed");
        }
    }

    async fn request_revocation(&self, form: Form) -> Result<(), ProviderUnavailable> {
        let discovery = self.discovery().await?;
        if let Some(endpoint) = &discovery.revocation_endpoint {
            self.post(endpoint, form, discovery).await?;
        }
        Ok(())
    }

    /// Where to send the browser to end its session at the issuer, if the issuer has such a page.
    pub async fn end_session_url(&self, id_token_hint: Option<&str>) -> Option<String> {
        let endpoint = self.discovery().await.ok()?.end_session_endpoint.as_ref()?;
        let after = self.settings.post_logout_redirect_uri();
        let mut params = vec![
            ("client_id", self.settings.client_id.as_str()),
            ("post_logout_redirect_uri", &after),
        ];
        let hint = id_token_hint.filter(|hint| !hint.is_empty());
        params.extend(hint.map(|hint| ("id_token_hint", hint)));
        Some(with_query(endpoint, &params))
    }

    // --- HTTP ---

    async fn request_tokens(&self, form: Form) -> Result<TokenResponse, TokenRequestError> {
        let discovery = self.discovery().await?;
        let answer = self
            .post(&discovery.token_endpoint, form, discovery)
            .await?;
        let body = json(&answer)?;
        if answer.status != 200 {
            let error = body.get("error").and_then(Value::as_str);
            return Err(TokenRequestError::Refused(
                error.unwrap_or("refused").to_owned(),
            ));
        }
        let token_type = body.get("token_type").and_then(Value::as_str);
        if !token_type.is_some_and(|t| t.eq_ignore_ascii_case("bearer")) {
            return Err(unavailable("token response is not a bearer token").into());
        }
        Ok(TokenResponse {
            access_token: text(&body, "access_token")?,
            id_token: optional_text(&body, "id_token"),
            refresh_token: optional_text(&body, "refresh_token"),
            refresh_expires_in: body.get("refresh_expires_in").and_then(Value::as_i64),
        })
    }

    /// Sends a form as the console's client.
    async fn post(
        &self,
        endpoint: &str,
        form: Form,
        discovery: &Discovery,
    ) -> Result<IssuerAnswer, ProviderUnavailable> {
        let (form, authorization) = client_auth(
            form,
            &self.settings.client_id,
            &self.settings.client_secret,
            &discovery.token_auth_methods,
        );
        let answer = self.http.post_form(endpoint, &form, authorization).await;
        answer.map_err(|_| unavailable(format!("{} unreachable", path_of(endpoint))))
    }

    async fn get_json(
        &self,
        url: &str,
        bearer: Option<&str>,
    ) -> Result<Map<String, Value>, ProviderUnavailable> {
        let answer = self.http.get(url, bearer).await;
        let answer = answer.map_err(|_| unavailable(format!("{} unreachable", path_of(url))))?;
        if answer.status != 200 {
            let status = answer.status;
            return Err(unavailable(format!("{} answered {status}", path_of(url))));
        }
        json(&answer)
    }
}

#[async_trait]
impl KeySource for OidcProvider {
    async fn key_for(
        &self,
        kid: Option<&str>,
    ) -> Result<Option<VerificationKey>, ProviderUnavailable> {
        if let Some(key) = self.keys.read().await.get(kid) {
            return Ok(Some(key));
        }
        let _one_at_a_time = self.fetching_keys.lock().await;
        let mut key = self.keys.read().await.get(kid);
        if key.is_none() && self.may_refetch_keys().await {
            self.fetch_keys().await?;
            key = self.keys.read().await.get(kid);
        }
        if key.is_none() {
            tracing::info!(kid, "admin.oidc.unknown_kid");
        }
        Ok(key)
    }
}

/// The RS256 keys of a key set by key id. Entries that cannot be used are left out.
fn signing_keys(entries: &[Value]) -> BTreeMap<String, VerificationKey> {
    let named = |(index, entry): (usize, &Value)| {
        let kid = entry.get("kid").and_then(Value::as_str);
        let kid = kid.map_or_else(|| format!("#{index}"), str::to_owned);
        Some((kid, signing_key(entry)?))
    };
    entries.iter().enumerate().filter_map(named).collect()
}

fn signing_key(entry: &Value) -> Option<VerificationKey> {
    let says = |name: &str, expected: &str| entry.get(name).is_none_or(|v| v == expected);
    if entry.get("kty")? != "RSA" || !says("use", "sig") || !says("alg", "RS256") {
        return None;
    }
    let number = |name: &str| {
        let encoded = entry.get(name)?.as_str()?.trim_end_matches('=');
        let bytes = BASE64_URL_SAFE_NO_PAD.decode(encoded).ok()?;
        // Some issuers send the sign byte of the DER form.
        let zeros = bytes.iter().take_while(|byte| **byte == 0).count();
        Some(bytes[zeros..].to_vec())
    };
    let components = RsaPublicKeyComponents {
        n: number("n")?,
        e: number("e")?,
    };
    let key = components.to_parsed_public_key(&RSA_PKCS1_2048_8192_SHA256);
    key.ok().map(Arc::new)
}

fn json(answer: &IssuerAnswer) -> Result<Map<String, Value>, ProviderUnavailable> {
    answer
        .json_object()
        .ok_or_else(|| unavailable("answer is not a JSON object"))
}

fn text(doc: &Map<String, Value>, name: &str) -> Result<String, ProviderUnavailable> {
    optional_text(doc, name).ok_or_else(|| unavailable(format!("{name} missing")))
}

/// A field that is a string and not empty.
fn optional_text(doc: &Map<String, Value>, name: &str) -> Option<String> {
    let value = doc.get(name).and_then(Value::as_str);
    value.filter(|v| !v.is_empty()).map(str::to_owned)
}

fn unavailable(reason: impl Into<String>) -> ProviderUnavailable {
    ProviderUnavailable(reason.into())
}

/// The path alone: enough to tell the endpoints apart, and never a query or a password.
fn path_of(url: &str) -> String {
    Url::parse(url).map_or_else(|_| "endpoint".to_owned(), |url| url.path().to_owned())
}
