//! A fake issuer on a local port, shaped like CyberdyneAuth or like Pyloros.
//!
//! Discovery, a key set of generated RSA keys, authorization code with PKCE (S256), rotating
//! refresh tokens with reuse detection (a spent refresh token revokes the family), userinfo and
//! revocation. Tokens are real RS256 tokens. The knobs for the negative cases are fields of
//! [`State`], reached through [`FakeOidc::with`].
#![allow(dead_code)]
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex, OnceLock},
};

use aws_lc_rs::{
    rand::SystemRandom,
    rsa::{KeyPair, KeySize},
    signature::{KeyPair as _, RSA_PKCS1_SHA256},
};
use axum::{
    Json, Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use base64::{
    Engine,
    prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD},
};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub const CLIENT_ID: &str = "cyberfriend";
pub const CLIENT_SECRET: &str = "fake-client-secret";
pub const AUDIENCE: &str = "cyberfriend";

/// One clock for the fake issuer and the code under test, moved by the test.
#[derive(Clone)]
pub struct Clock(Arc<Mutex<DateTime<Utc>>>);

impl Clock {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(Utc::now())))
    }

    pub fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }

    pub fn advance(&self, by: TimeDelta) {
        *self.0.lock().unwrap() += by;
    }
}

/// Which issuer to resemble.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    CyberdyneAuth,
    Pyloros,
}

impl Shape {
    /// Authorize, token, userinfo, revoke and logout, then the key set.
    fn paths(self) -> [&'static str; 6] {
        match self {
            Self::CyberdyneAuth => [
                "/authorize",
                "/token",
                "/userinfo",
                "/revoke",
                "/logout",
                "/jwks",
            ],
            Self::Pyloros => [
                "/api/v1/auth/oauth2/authorize",
                "/api/v1/auth/oauth2/token",
                "/api/v1/auth/oauth2/userinfo",
                "/api/v1/auth/oauth2/revoke",
                "/api/v1/auth/oauth2/logout",
                "/.well-known/jwks.json",
            ],
        }
    }

    fn auth_methods(self) -> &'static [&'static str] {
        match self {
            Self::CyberdyneAuth => &["client_secret_basic"],
            Self::Pyloros => &["client_secret_basic", "client_secret_post", "none"],
        }
    }
}

#[derive(Clone)]
pub struct FakeUser {
    pub email: String,
    /// `None`: no roles claim at all.
    pub roles: Option<Vec<String>>,
    pub email_verified: bool,
}

struct Code {
    sub: String,
    nonce: Option<String>,
    challenge: String,
    redirect_uri: String,
}

struct Refresh {
    sub: String,
    family: String,
    used: bool,
}

pub struct State {
    pub shape: Shape,
    /// What discovery and the tokens name. Also where the fake listens, unless a test changes it.
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub access_ttl: i64,
    pub users: BTreeMap<String, FakeUser>,
    /// Merged into every access or id token issued; null removes a claim.
    pub access_overrides: Value,
    pub id_overrides: Value,
    pub userinfo_sub: Option<String>,
    pub omit_nonce: bool,
    pub token_type: String,
    /// Pyloros always does; the contract allows either.
    pub id_token_on_refresh: bool,
    /// What discovery says instead of the shape's own methods.
    pub auth_methods: Option<Vec<String>>,
    /// Added to the key set as they are.
    pub extra_keys: Vec<Value>,
    /// Answers every request with a redirect to this URL.
    pub redirect_to: Option<String>,

    // What was asked of the fake, for assertions.
    pub grants: Vec<String>,
    /// The query of every authorization request, in order.
    pub authorizations: Vec<HashMap<String, String>>,
    pub jwks_fetches: usize,
    pub discoveries: usize,
    pub revoked: Vec<String>,

    clock: Clock,
    /// Every key id ever signed with; its place picks the RSA key.
    kids: Vec<String>,
    published: Vec<String>,
    codes: HashMap<String, Code>,
    refresh: HashMap<String, Refresh>,
    dead_families: BTreeSet<String>,
    access: HashMap<String, String>,
    counter: usize,
}

#[derive(Clone)]
pub struct FakeOidc {
    pub url: String,
    state: Arc<Mutex<State>>,
}

impl FakeOidc {
    /// Listens on a free local port until the test's runtime ends.
    pub async fn start(shape: Shape, clock: Clock) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let fake = Self {
            url: url.clone(),
            state: Arc::new(Mutex::new(State {
                shape,
                issuer: url,
                client_id: CLIENT_ID.into(),
                client_secret: CLIENT_SECRET.into(),
                access_ttl: 900,
                users: BTreeMap::new(),
                access_overrides: json!({}),
                id_overrides: json!({}),
                userinfo_sub: None,
                omit_nonce: false,
                token_type: "Bearer".into(),
                id_token_on_refresh: shape == Shape::Pyloros,
                auth_methods: None,
                extra_keys: vec![],
                redirect_to: None,
                grants: vec![],
                authorizations: vec![],
                jwks_fetches: 0,
                discoveries: 0,
                revoked: vec![],
                clock,
                kids: vec!["k1".into()],
                published: vec!["k1".into()],
                codes: HashMap::new(),
                refresh: HashMap::new(),
                dead_families: BTreeSet::new(),
                access: HashMap::new(),
                counter: 0,
            })),
        };
        let served = fake.clone();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| async move {
                served.with(|state| state.handle(&method, &uri, &headers, &body))
            },
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        fake
    }

    pub fn with<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        change(&mut self.state.lock().unwrap())
    }

    pub fn add(&self, sub: &str, email: &str, roles: Option<&[&str]>) {
        let user = FakeUser {
            email: email.into(),
            roles: roles.map(|roles| roles.iter().map(ToString::to_string).collect()),
            email_verified: true,
        };
        self.with(|state| state.users.insert(sub.into(), user));
    }

    /// Signs with a new key from now on.
    pub fn rotate_key(&self, publish: bool) -> String {
        self.with(|state| {
            let kid = format!("k{}", state.kids.len() + 1);
            state.kids.push(kid.clone());
            if publish {
                state.published.push(kid.clone());
            }
            kid
        })
    }

    pub fn sign(&self, claims: &Value) -> String {
        self.with(|state| state.sign(claims))
    }

    /// Signed with the current key under exactly this header.
    pub fn sign_with_header(&self, header: &Value, claims: &Value) -> String {
        self.with(|state| sign(state.signing_key(), header, claims))
    }

    /// The claims of an access token, with `overrides` merged in; null removes a claim.
    pub fn access_claims(&self, sub: &str, overrides: Value) -> Value {
        self.with(|state| state.access_claims(sub, &overrides))
    }

    pub fn mint_access(&self, sub: &str, overrides: Value) -> String {
        self.sign(&self.access_claims(sub, overrides))
    }

    pub fn id_claims(&self, sub: &str, nonce: Option<&str>, overrides: Value) -> Value {
        self.with(|state| state.id_claims(sub, nonce, &overrides))
    }

    pub fn mint_id(&self, sub: &str, nonce: Option<&str>, overrides: Value) -> String {
        self.sign(&self.id_claims(sub, nonce, overrides))
    }

    /// What the login page does for `sub`: returns the code and the state.
    pub fn authorize(&self, authorization_url: &str, sub: &str) -> (String, String) {
        let url = url::Url::parse(authorization_url).unwrap();
        let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
        self.with(|state| {
            assert_eq!(query["client_id"], state.client_id);
            assert_eq!(query["response_type"], "code");
            assert_eq!(query["code_challenge_method"], "S256");
            state.authorizations.push(query.clone());
            let code = state.unique("code");
            let granted = Code {
                sub: sub.into(),
                nonce: query.get("nonce").cloned(),
                challenge: query["code_challenge"].clone(),
                redirect_uri: query["redirect_uri"].clone(),
            };
            state.codes.insert(code.clone(), granted);
            (code, query["state"].clone())
        })
    }
}

impl State {
    fn unique(&mut self, kind: &str) -> String {
        self.counter += 1;
        format!("{kind}-{}", self.counter)
    }

    fn signing_key(&self) -> Arc<KeyPair> {
        rsa_key(self.kids.len() - 1)
    }

    fn sign(&self, claims: &Value) -> String {
        let header = json!({"typ": "JWT", "alg": "RS256", "kid": self.kids.last()});
        sign(self.signing_key(), &header, claims)
    }

    fn access_claims(&self, sub: &str, overrides: &Value) -> Value {
        let now = self.clock.now().timestamp();
        let mut claims = json!({
            "iss": self.issuer, "sub": sub, "aud": AUDIENCE, "iat": now,
            "exp": now + self.access_ttl, "type": "access", "client_id": self.client_id,
        });
        if self.shape == Shape::Pyloros {
            let more = json!({
                "jti": "7f1c9f0e-52d2-4b0e-9c5a-1f6f3b1d2a10",
                "sid": "0b0f5f1e-7f0e-4d0c-8a52-3c1a9ce4d001",
                "is_admin": false, "entitlements": [], "orgs": [], "org_roles": {},
                "permissions": [], "org_permissions": {}, "scope": "email openid profile",
                "auth_time": now, "amr": ["pwd"],
            });
            merge(&mut claims, &more);
        }
        if let Some(roles) = self.users.get(sub).and_then(|user| user.roles.as_ref()) {
            claims["roles"] = json!(roles);
        }
        merge(&mut claims, &self.access_overrides);
        merge(&mut claims, overrides);
        claims
    }

    fn id_claims(&self, sub: &str, nonce: Option<&str>, overrides: &Value) -> Value {
        let now = self.clock.now().timestamp();
        let mut claims = json!({
            "iss": self.issuer, "sub": sub, "aud": self.client_id, "iat": now,
            "exp": now + 3600, "auth_time": now,
        });
        if self.shape == Shape::Pyloros {
            merge(
                &mut claims,
                &json!({"amr": ["pwd"], "email_verified": true}),
            );
        }
        if let Some(nonce) = nonce.filter(|_| !self.omit_nonce) {
            claims["nonce"] = json!(nonce);
        }
        merge(&mut claims, &self.id_overrides);
        merge(&mut claims, overrides);
        claims
    }

    fn handle(&mut self, method: &Method, uri: &Uri, headers: &HeaderMap, body: &[u8]) -> Response {
        if let Some(url) = &self.redirect_to {
            let location = [("location", url.clone())];
            return (StatusCode::TEMPORARY_REDIRECT, location).into_response();
        }
        let [_, token, userinfo, revoke, _, jwks] = self.shape.paths();
        let form: HashMap<String, String> =
            url::form_urlencoded::parse(body).into_owned().collect();
        match (method.as_str(), uri.path()) {
            ("GET", "/.well-known/openid-configuration") => self.discovery(),
            ("GET", path) if path == jwks => self.key_set(),
            ("GET", path) if path == userinfo => self.userinfo(headers),
            ("POST", path) if path == token => self.token(headers, &form),
            ("POST", path) if path == revoke => self.revoke(headers, &form),
            _ => refusal(404, "not_found"),
        }
    }

    fn discovery(&mut self) -> Response {
        self.discoveries += 1;
        let at = |path: &str| format!("{}{path}", self.issuer);
        let [authorize, token, userinfo, revoke, logout, jwks] = self.shape.paths();
        let own: Vec<String> = self
            .shape
            .auth_methods()
            .iter()
            .map(ToString::to_string)
            .collect();
        let methods = self.auth_methods.clone().unwrap_or(own);
        let doc = json!({
            "issuer": self.issuer,
            "authorization_endpoint": at(authorize),
            "token_endpoint": at(token),
            "userinfo_endpoint": at(userinfo),
            "jwks_uri": at(jwks),
            "end_session_endpoint": at(logout),
            "revocation_endpoint": at(revoke),
            "token_endpoint_auth_methods_supported": methods,
            "code_challenge_methods_supported": ["S256"],
        });
        Json(doc).into_response()
    }

    fn key_set(&mut self) -> Response {
        self.jwks_fetches += 1;
        let place = |kid: &String| self.kids.iter().position(|k| k == kid).unwrap();
        let mut keys = self.extra_keys.clone();
        keys.extend(
            self.published
                .iter()
                .map(|kid| jwk(&rsa_key(place(kid)), kid)),
        );
        Json(json!({"keys": keys})).into_response()
    }

    fn client_ok(&self, headers: &HeaderMap, form: &HashMap<String, String>) -> bool {
        let pair = format!("{}:{}", self.client_id, self.client_secret);
        let basic = format!("Basic {}", BASE64_STANDARD.encode(pair));
        let by_header = headers
            .get("authorization")
            .is_some_and(|sent| *sent == basic);
        let by_form = form.get("client_id") == Some(&self.client_id)
            && form.get("client_secret") == Some(&self.client_secret);
        by_header || (by_form && self.offers_post())
    }

    fn offers_post(&self) -> bool {
        match &self.auth_methods {
            Some(methods) => methods.iter().any(|m| m == "client_secret_post"),
            None => self.shape == Shape::Pyloros,
        }
    }

    fn token(&mut self, headers: &HeaderMap, form: &HashMap<String, String>) -> Response {
        if !self.client_ok(headers, form) {
            return refusal(401, "invalid_client");
        }
        let field = |name: &str| form.get(name).cloned().unwrap_or_default();
        let grant = field("grant_type");
        self.grants.push(grant.clone());
        match grant.as_str() {
            "authorization_code" => {
                let code = self.codes.remove(&field("code"));
                let challenge =
                    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(field("code_verifier")));
                let code = code.filter(|code| {
                    code.redirect_uri == field("redirect_uri") && code.challenge == challenge
                });
                match code {
                    Some(code) => {
                        let family = self.unique("family");
                        self.issue(&code.sub, code.nonce.as_deref(), family)
                    }
                    None => refusal(400, "invalid_grant"),
                }
            }
            "refresh_token" => self.refresh_grant(&field("refresh_token")),
            _ => refusal(400, "unsupported_grant_type"),
        }
    }

    fn refresh_grant(&mut self, token: &str) -> Response {
        let dead = &mut self.dead_families;
        let live = self
            .refresh
            .get_mut(token)
            .filter(|r| !dead.contains(&r.family));
        let Some(found) = live else {
            return refusal(400, "invalid_grant");
        };
        if found.used {
            dead.insert(found.family.clone());
            return refusal(400, "invalid_grant");
        }
        found.used = true;
        let (sub, family) = (found.sub.clone(), found.family.clone());
        self.issue(&sub, None, family)
    }

    fn issue(&mut self, sub: &str, nonce: Option<&str>, family: String) -> Response {
        let access = self.sign(&self.access_claims(sub, &json!({})));
        let refresh = self.unique("refresh");
        let kept = Refresh {
            sub: sub.into(),
            family,
            used: false,
        };
        self.refresh.insert(refresh.clone(), kept);
        self.access.insert(access.clone(), sub.into());
        let mut body = json!({
            "access_token": access, "token_type": self.token_type,
            "expires_in": self.access_ttl, "refresh_token": refresh,
        });
        match self.shape {
            Shape::CyberdyneAuth => body["refresh_expires_in"] = json!(30 * 86400),
            Shape::Pyloros => body["scope"] = json!("email openid profile"),
        }
        if nonce.is_some() || self.id_token_on_refresh {
            body["id_token"] = json!(self.sign(&self.id_claims(sub, nonce, &json!({}))));
        }
        Json(body).into_response()
    }

    fn userinfo(&self, headers: &HeaderMap) -> Response {
        let sent = headers.get("authorization").and_then(|v| v.to_str().ok());
        let token = sent.and_then(|v| v.strip_prefix("Bearer "));
        let Some(sub) = token.and_then(|token| self.access.get(token)) else {
            return refusal(401, "invalid_token");
        };
        let user = &self.users[sub];
        let named = self.userinfo_sub.as_ref().unwrap_or(sub);
        let body =
            json!({"sub": named, "email": user.email, "email_verified": user.email_verified});
        Json(body).into_response()
    }

    fn revoke(&mut self, headers: &HeaderMap, form: &HashMap<String, String>) -> Response {
        if !self.client_ok(headers, form) {
            return refusal(401, "invalid_client");
        }
        let token = form.get("token").cloned().unwrap_or_default();
        if let Some(found) = self.refresh.get(&token) {
            self.dead_families.insert(found.family.clone());
        }
        self.revoked.push(token);
        StatusCode::OK.into_response()
    }
}

fn refusal(status: u16, error: &str) -> Response {
    let status = StatusCode::from_u16(status).unwrap();
    (status, Json(json!({"error": error}))).into_response()
}

/// Sets every field of `more` on `claims`; null removes the field.
fn merge(claims: &mut Value, more: &Value) {
    let claims: &mut Map<String, Value> = claims.as_object_mut().unwrap();
    for (name, value) in more.as_object().unwrap() {
        if value.is_null() {
            claims.remove(name);
        } else {
            claims.insert(name.clone(), value.clone());
        }
    }
}

/// Generated once per test process: RSA generation is the slow part.
pub fn rsa_key(index: usize) -> Arc<KeyPair> {
    static KEYS: OnceLock<Mutex<Vec<Arc<KeyPair>>>> = OnceLock::new();
    let mut keys = KEYS.get_or_init(Mutex::default).lock().unwrap();
    while keys.len() <= index {
        keys.push(Arc::new(KeyPair::generate(KeySize::Rsa2048).unwrap()));
    }
    keys[index].clone()
}

pub fn jwk(key: &KeyPair, kid: &str) -> Value {
    let encode = |bytes: &[u8]| BASE64_URL_SAFE_NO_PAD.encode(bytes);
    let public = key.public_key();
    json!({
        "kty": "RSA", "kid": kid, "use": "sig", "alg": "RS256",
        "n": encode(public.modulus().big_endian_without_leading_zero()),
        "e": encode(public.exponent().big_endian_without_leading_zero()),
    })
}

pub fn unsigned(header: &Value, claims: &Value) -> String {
    let encode = |part: &Value| BASE64_URL_SAFE_NO_PAD.encode(part.to_string());
    format!("{}.{}", encode(header), encode(claims))
}

fn sign(key: Arc<KeyPair>, header: &Value, claims: &Value) -> String {
    let signed = unsigned(header, claims);
    let mut signature = vec![0; key.public_modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        signed.as_bytes(),
        &mut signature,
    )
    .unwrap();
    format!("{signed}.{}", BASE64_URL_SAFE_NO_PAD.encode(signature))
}
