//! The sign-in: begin, complete, authenticate a session, refresh it, end it.
//!
//! The callback, in order:
//!
//! 1. the login record for the state's hash must exist, be unexpired and unused, and is marked used
//!    in the same step;
//! 2. the login cookie must hash to the record's binding, so a callback URL replayed into another
//!    browser fails;
//! 3. the code is exchanged with the client secret and the PKCE verifier;
//! 4. the access token and the id token (nonce included) are verified;
//! 5. userinfo is fetched, and its `sub`, the id token's and the access token's must be equal before
//!    its email is read;
//! 6. the role decides: no roles claim, or neither console role, and no session is created.
//!
//! Every request on a session verifies the stored access token again and takes the roles from it.
//! Within 60 seconds of expiry it is refreshed first, under a per-session lock: refresh tokens rotate
//! with reuse detection, so two concurrent refreshes would present one token twice and the issuer
//! would revoke the family. The lock holds while the console runs one replica.
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, LazyLock, Mutex, PoisonError, Weak},
};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{app::clock::Clock, pytext};
use regex::Regex;
use serde_json::{Map, Value};

use super::{
    config::SignInSettings,
    crypto::{
        TokenCipher, UnreadableCiphertext, digest, pkce_challenge, random_value, same_digest,
    },
    provider::{
        AuthorizationRequest, OidcProvider, ProviderUnavailable, TokenRequestError, TokenResponse,
    },
    store::{ADMIN_PURPOSE, LoginRecord, LoginStore, RefreshedTokens, SessionRecord, SessionStore},
    verify::{
        AccessClaims, Expected, IdClaims, InvalidToken, VerifyError, verify_access_token,
        verify_id_token,
    },
};
use crate::admin::auth::{
    Denied, NO_CONSOLE_ACCESS, Principal, Role, SessionAuthenticator, UNAUTHENTICATED, Verdict, Via,
};

pub const LOGIN_LIFETIME: TimeDelta = TimeDelta::minutes(10);
pub const REFRESH_WINDOW: TimeDelta = TimeDelta::seconds(60);
pub const IDLE_TIMEOUT: TimeDelta = TimeDelta::hours(12);
/// How long a session lasts when the token response does not say.
pub const REFRESH_LIFETIME: TimeDelta = TimeDelta::days(30);

const MAX_EMAIL_CHARS: usize = 320;

/// Why a sign-in or a refresh was not accepted. For the log only: it never holds a token.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SignInError {
    #[error(transparent)]
    Invalid(#[from] InvalidToken),
    #[error(transparent)]
    Unavailable(#[from] ProviderUnavailable),
    /// The token endpoint refused the grant: its `error` code.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Unreadable(#[from] UnreadableCiphertext),
    #[error("{0}")]
    Rejected(&'static str),
}

impl From<VerifyError> for SignInError {
    fn from(error: VerifyError) -> Self {
        match error {
            VerifyError::Invalid(error) => error.into(),
            VerifyError::Unavailable(error) => error.into(),
        }
    }
}

impl From<TokenRequestError> for SignInError {
    fn from(error: TokenRequestError) -> Self {
        match error {
            TokenRequestError::Refused(code) => Self::Refused(code),
            TokenRequestError::Unavailable(error) => error.into(),
        }
    }
}

impl SignInError {
    /// The reason a refused sign-in is logged with: what kind of failure, then its detail.
    fn reason(&self) -> String {
        let kind = match self {
            Self::Invalid(_) => "InvalidToken",
            Self::Unavailable(_) => "ProviderUnavailable",
            Self::Refused(_) => "TokenRequestFailed",
            Self::Unreadable(_) => "UnreadableCiphertext",
            Self::Rejected(reason) => return (*reason).to_owned(),
        };
        format!("{kind}: {self}")
    }
}

/// Where to send the browser, and the value of the login cookie. No `Debug`: the value is a secret.
pub struct Begun {
    pub authorization_url: String,
    pub binding: String,
}

/// What a sign-in is for, and what it asks of the issuer. The console's own is the default.
#[derive(Clone, Copy, Debug)]
pub struct Beginning<'a> {
    /// Says which callback finishes it.
    pub purpose: &'a str,
    pub link_code_hash: Option<&'a str>,
    /// Seconds.
    pub max_age: Option<i64>,
    pub prompt: Option<&'a str>,
}

impl Default for Beginning<'_> {
    fn default() -> Self {
        Self {
            purpose: ADMIN_PURPOSE,
            link_code_hash: None,
            max_age: None,
            prompt: None,
        }
    }
}

/// A callback that passed every check common to all sign-ins. No `Debug`: it holds the tokens.
pub struct Verified {
    pub tokens: TokenResponse,
    pub id_token: String,
    pub access: AccessClaims,
    pub identity: IdClaims,
    /// Userinfo, read only after the three subjects matched.
    pub info: Map<String, Value>,
    pub now: DateTime<Utc>,
}

/// How a console sign-in ended. No `Debug`: the session id is a credential.
pub enum SignInResult {
    SignedIn {
        session_id: String,
        principal: Principal,
    },
    /// Signed in at the issuer, but without a console role. No session was created.
    NoAccess,
    /// The reason is for the log; the browser is shown one fixed page.
    Failed(String),
}

/// The console roles, admin implying operator; `None` when the claim is absent.
pub fn console_roles(granted: Option<BTreeSet<Role>>) -> Option<BTreeSet<Role>> {
    let mut roles = granted?;
    if roles.contains(&Role::Admin) {
        roles.insert(Role::Operator);
    }
    Some(roles)
}

/// One lock per session, for as long as somebody holds it.
#[derive(Default)]
pub struct SessionLocks(Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>);

impl SessionLocks {
    pub fn of(&self, id_hash: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(lock) = locks.get(id_hash).and_then(Weak::upgrade) {
            return lock;
        }
        locks.retain(|_, lock| lock.strong_count() > 0);
        let lock = Arc::default();
        locks.insert(id_hash.to_owned(), Arc::downgrade(&lock));
        lock
    }
}

/// Seals a session's tokens, each bound to its row and column. `prefix` keeps the user area's
/// ciphertexts from opening as the console's.
pub struct SessionCipher {
    cipher: TokenCipher,
    prefix: &'static str,
}

impl SessionCipher {
    pub fn new(settings: &SignInSettings, prefix: &'static str) -> Self {
        Self {
            cipher: TokenCipher::new(&settings.session_key),
            prefix,
        }
    }

    fn context(&self, column: &str, id_hash: &str) -> String {
        format!("{}{column}:{id_hash}", self.prefix)
    }

    pub fn seal(&self, value: &str, column: &str, id_hash: &str) -> Vec<u8> {
        self.cipher.seal(value, &self.context(column, id_hash))
    }

    /// Nothing is stored for a token the issuer did not send, or sent empty.
    pub fn seal_optional(
        &self,
        value: Option<&str>,
        column: &str,
        id_hash: &str,
    ) -> Option<Vec<u8>> {
        let value = value.filter(|value| !value.is_empty())?;
        Some(self.seal(value, column, id_hash))
    }

    pub fn open(
        &self,
        sealed: &[u8],
        column: &str,
        id_hash: &str,
    ) -> Result<String, UnreadableCiphertext> {
        self.cipher.open(sealed, &self.context(column, id_hash))
    }
}

/// The console's sign-in, over a provider and two stores.
pub struct SignIn {
    settings: SignInSettings,
    provider: OidcProvider,
    logins: Arc<dyn LoginStore>,
    sessions: Arc<dyn SessionStore>,
    clock: Clock,
    cipher: SessionCipher,
    locks: SessionLocks,
}

impl SignIn {
    pub fn new(
        settings: SignInSettings,
        provider: OidcProvider,
        logins: Arc<dyn LoginStore>,
        sessions: Arc<dyn SessionStore>,
        clock: Clock,
    ) -> Self {
        Self {
            cipher: SessionCipher::new(&settings, ""),
            settings,
            provider,
            logins,
            sessions,
            clock,
            locks: SessionLocks::default(),
        }
    }

    pub fn settings(&self) -> &SignInSettings {
        &self.settings
    }

    pub fn provider(&self) -> &OidcProvider {
        &self.provider
    }

    // --- sign-in -----------------------------------------------------------

    pub async fn begin(&self, beginning: Beginning<'_>) -> anyhow::Result<Begun> {
        let (state, nonce) = (random_value(), random_value());
        let (verifier, binding) = (random_value(), random_value());
        let now = (self.clock)();
        let state_hash = digest(&state);
        let login = LoginRecord {
            nonce_hash: digest(&nonce),
            verifier_enc: self.cipher.seal(&verifier, "verifier", &state_hash),
            binding_hash: digest(&binding),
            expires_at: now + LOGIN_LIFETIME,
            purpose: beginning.purpose.to_owned(),
            link_code_hash: beginning.link_code_hash.map(str::to_owned),
            max_age: beginning.max_age,
            state_hash,
        };
        self.logins.begin(login, now).await?;
        let request = AuthorizationRequest {
            state: &state,
            nonce: &nonce,
            challenge: &pkce_challenge(&verifier),
            max_age: beginning.max_age,
            prompt: beginning.prompt,
        };
        Ok(Begun {
            authorization_url: self.provider.authorization_url(request).await?,
            binding,
        })
    }

    /// The unexpired, unused login for `state`, used up by this call.
    pub async fn consume(&self, state: Option<&str>) -> anyhow::Result<Option<LoginRecord>> {
        match state {
            Some(state) if !state.is_empty() => {
                self.logins.consume(&digest(state), (self.clock)()).await
            }
            _ => Ok(None),
        }
    }

    pub async fn complete(
        &self,
        state: Option<&str>,
        code: Option<&str>,
        binding: Option<&str>,
    ) -> anyhow::Result<SignInResult> {
        let login = self.consume(state).await?;
        self.complete_login(login.as_ref(), code, binding).await
    }

    /// Finishes a console sign-in whose login record `consume` returned.
    pub async fn complete_login(
        &self,
        login: Option<&LoginRecord>,
        code: Option<&str>,
        binding: Option<&str>,
    ) -> anyhow::Result<SignInResult> {
        let Some(login) = login.filter(|login| login.purpose == ADMIN_PURPOSE) else {
            return Ok(SignInResult::Failed(failed("state".into())));
        };
        let verified = match self.verify_callback(login, code, binding).await {
            Ok(verified) => verified,
            Err(reason) => return Ok(SignInResult::Failed(reason)),
        };
        let roles = console_roles(verified.access.roles.clone());
        let claim = roles.is_some();
        let Some(roles) = roles.filter(|roles| !roles.is_empty()) else {
            let sub = &verified.access.sub;
            tracing::info!(sub, claim, "admin.oidc.no_console_access");
            return Ok(SignInResult::NoAccess);
        };
        self.create_session(&verified, roles).await
    }

    /// Steps 2 to 5, for any purpose. The error is the reason, already logged.
    pub async fn verify_callback(
        &self,
        login: &LoginRecord,
        code: Option<&str>,
        binding: Option<&str>,
    ) -> Result<Verified, String> {
        if !binding.is_some_and(|b| !b.is_empty() && same_digest(b, &login.binding_hash)) {
            return Err(failed("binding".into()));
        }
        let Some(code) = code.filter(|code| !code.is_empty()) else {
            return Err(failed("code".into()));
        };
        let verified = self.verify(login, code, (self.clock)()).await;
        verified.map_err(|error| failed(error.reason()))
    }

    async fn verify(
        &self,
        login: &LoginRecord,
        code: &str,
        now: DateTime<Utc>,
    ) -> Result<Verified, SignInError> {
        let sealed = &login.verifier_enc;
        let verifier = self.cipher.open(sealed, "verifier", &login.state_hash)?;
        let tokens = self.provider.exchange_code(code, &verifier).await?;
        let access = self.verify_access(&tokens.access_token, now).await?;
        let id_token = tokens
            .id_token
            .clone()
            .ok_or(SignInError::Rejected("no id token"))?;
        let expected = self.expected(now).await?;
        let identity = verify_id_token(&id_token, expected, Some(&login.nonce_hash)).await?;
        let info = self.provider.userinfo(&tokens.access_token).await?;
        let known_as = info.get("sub").and_then(Value::as_str);
        if known_as != Some(&identity.sub) || identity.sub != access.sub {
            return Err(SignInError::Rejected("subjects disagree"));
        }
        Ok(Verified {
            tokens,
            id_token,
            access,
            identity,
            info,
            now,
        })
    }

    async fn create_session(
        &self,
        verified: &Verified,
        roles: BTreeSet<Role>,
    ) -> anyhow::Result<SignInResult> {
        let session_id = random_value();
        let id_hash = digest(&session_id);
        let (tokens, access, now) = (&verified.tokens, &verified.access, verified.now);
        let email = email_of(&verified.info);
        let cipher = &self.cipher;
        let refresh_token = tokens.refresh_token.as_deref();
        let session = SessionRecord {
            sub: access.sub.clone(),
            email: email.clone(),
            roles: role_names(&roles),
            access_token_enc: cipher.seal(&tokens.access_token, "access", &id_hash),
            refresh_token_enc: cipher.seal_optional(refresh_token, "refresh", &id_hash),
            id_token_enc: cipher.seal(&verified.id_token, "id", &id_hash),
            access_expires_at: access.expires_at,
            created_at: now,
            last_seen_at: now,
            expires_at: session_expiry(now, tokens),
            revoked_at: None,
            id_hash,
        };
        let names = session.roles.clone();
        self.sessions.create(session).await?;
        tracing::info!(sub = access.sub, roles = ?names, "admin.oidc.signed_in");
        Ok(SignInResult::SignedIn {
            session_id,
            principal: principal(&access.sub, email.as_deref(), roles),
        })
    }

    // --- a request on a session --------------------------------------------

    async fn use_session(&self, session: &SessionRecord, now: DateTime<Utc>) -> Verdict<Principal> {
        let id_hash = &session.id_hash;
        let access = async {
            let token = self
                .cipher
                .open(&session.access_token_enc, "access", id_hash)?;
            self.verify_access(&token, now).await
        };
        let access = match access.await {
            Ok(access) => access,
            Err(error) => {
                tracing::info!(reason = %error, "admin.oidc.session_token_refused");
                return Ok(Err(UNAUTHENTICATED));
            }
        };
        let roles = console_roles(access.roles).filter(|roles| !roles.is_empty());
        let Some(roles) = roles.filter(|_| access.sub == session.sub) else {
            return Ok(Err(UNAUTHENTICATED));
        };
        self.sessions.touch(id_hash, now).await?;
        Ok(Ok(principal(&session.sub, session.email.as_deref(), roles)))
    }

    async fn refresh(&self, session: &SessionRecord, now: DateTime<Utc>) -> Verdict<Principal> {
        let sub = &session.sub;
        let denied = match self.spend(session, now).await {
            Ok((tokens, access)) => match roles_after_refresh(&access, sub) {
                Ok(roles) => return self.keep(session, &tokens, &access, roles, now).await,
                Err(denied) => denied,
            },
            Err(error) => {
                tracing::info!(sub, reason = %error, "admin.oidc.refresh_failed");
                UNAUTHENTICATED
            }
        };
        self.sessions.revoke(&session.id_hash, now).await?;
        Ok(Err(denied))
    }

    /// Spends the session's refresh token.
    async fn spend(
        &self,
        session: &SessionRecord,
        now: DateTime<Utc>,
    ) -> Result<(TokenResponse, AccessClaims), SignInError> {
        let sealed = session.refresh_token_enc.as_deref();
        let sealed = sealed.ok_or(InvalidToken("no refresh token"))?;
        let refresh_token = self.cipher.open(sealed, "refresh", &session.id_hash)?;
        self.rotate(&refresh_token, &session.sub, now).await
    }

    /// Stores what a refresh returned, and serves the request with it.
    async fn keep(
        &self,
        session: &SessionRecord,
        tokens: &TokenResponse,
        access: &AccessClaims,
        roles: BTreeSet<Role>,
        now: DateTime<Utc>,
    ) -> Verdict<Principal> {
        let (cipher, id_hash) = (&self.cipher, &session.id_hash);
        let new_refresh = tokens.refresh_token.as_deref().filter(|t| !t.is_empty());
        let id_token = tokens.id_token.as_deref();
        let refreshed = RefreshedTokens {
            roles: role_names(&roles),
            access_token_enc: cipher.seal(&tokens.access_token, "access", id_hash),
            // Rotating: the new one replaces the spent one. An issuer that does not rotate keeps the
            // one we hold.
            refresh_token_enc: cipher
                .seal_optional(new_refresh, "refresh", id_hash)
                .or_else(|| session.refresh_token_enc.clone()),
            id_token_enc: cipher
                .seal_optional(id_token, "id", id_hash)
                .unwrap_or_else(|| session.id_token_enc.clone()),
            access_expires_at: access.expires_at,
            expires_at: new_refresh.map_or(session.expires_at, |_| session_expiry(now, tokens)),
        };
        let sub = &session.sub;
        if self.sessions.refreshed(id_hash, refreshed, now).await? {
            return Ok(Ok(principal(sub, session.email.as_deref(), roles)));
        }
        // Signed out while the refresh was in flight. Sign-out revoked the refresh token we had just
        // spent; the one we were given is live.
        tracing::info!(sub, "admin.oidc.refresh_after_sign_out");
        if let Some(token) = new_refresh {
            self.provider.revoke(token).await;
        }
        Ok(Err(UNAUTHENTICATED))
    }

    /// Spends a refresh token. The new access token is verified, and so is a new id token if one
    /// came, which must be for `sub`.
    pub async fn rotate(
        &self,
        refresh_token: &str,
        sub: &str,
        now: DateTime<Utc>,
    ) -> Result<(TokenResponse, AccessClaims), SignInError> {
        let tokens = self.provider.refresh(refresh_token).await?;
        let access = self.verify_access(&tokens.access_token, now).await?;
        if let Some(id_token) = &tokens.id_token {
            let identity = verify_id_token(id_token, self.expected(now).await?, None).await?;
            if identity.sub != sub {
                return Err(InvalidToken("sub").into());
            }
        }
        Ok((tokens, access))
    }

    // --- sign-out ----------------------------------------------------------

    /// Revokes the session, then the refresh token. Returns the issuer's page that ends its session.
    pub async fn sign_out(&self, session_id: Option<&str>) -> anyhow::Result<Option<String>> {
        let Some(session_id) = session_id.filter(|id| !id.is_empty()) else {
            return Ok(None);
        };
        let id_hash = digest(session_id);
        let revoked = self.sessions.revoke(&id_hash, (self.clock)());
        let Some(session) = revoked.await? else {
            return Ok(None);
        };
        tracing::info!(sub = session.sub, "admin.oidc.signed_out");
        let mut id_token = self.cipher.open(&session.id_token_enc, "id", &id_hash).ok();
        if let (Some(_), Some(sealed)) = (&id_token, &session.refresh_token_enc) {
            match self.cipher.open(sealed, "refresh", &id_hash) {
                Ok(refresh_token) => self.provider.revoke(&refresh_token).await,
                Err(_) => id_token = None,
            }
        }
        Ok(self.provider.end_session_url(id_token.as_deref()).await)
    }

    // --- helpers -----------------------------------------------------------

    async fn expected(&self, now: DateTime<Utc>) -> Result<Expected<'_>, ProviderUnavailable> {
        Ok(Expected {
            keys: &self.provider,
            issuer: self.provider.issuer().await?,
            client_id: &self.settings.client_id,
            now,
        })
    }

    pub async fn verify_access(
        &self,
        token: &str,
        now: DateTime<Utc>,
    ) -> Result<AccessClaims, SignInError> {
        let expected = self.expected(now).await?;
        Ok(verify_access_token(token, expected).await?)
    }
}

#[async_trait]
impl SessionAuthenticator for SignIn {
    async fn authenticate(&self, session_id: &str) -> Verdict<Principal> {
        let id_hash = digest(session_id);
        let now = (self.clock)();
        let Some(session) = self.sessions.live(&id_hash, now, IDLE_TIMEOUT).await? else {
            return Ok(Err(UNAUTHENTICATED));
        };
        if session.access_expires_at - now > REFRESH_WINDOW {
            return self.use_session(&session, now).await;
        }
        let lock = self.locks.of(&id_hash);
        let _held = lock.lock().await;
        // Read again under the lock: the request that held it may have refreshed already, and its
        // refresh token is now spent.
        let now = (self.clock)();
        let Some(session) = self.sessions.live(&id_hash, now, IDLE_TIMEOUT).await? else {
            return Ok(Err(UNAUTHENTICATED));
        };
        if session.access_expires_at - now > REFRESH_WINDOW {
            return self.use_session(&session, now).await;
        }
        self.refresh(&session, now).await
    }
}

/// The roles a refreshed token leaves the session with, or how the session ends.
fn roles_after_refresh(access: &AccessClaims, sub: &str) -> Result<BTreeSet<Role>, Denied> {
    let (denied, reason) = match console_roles(access.roles.clone()) {
        Some(roles) if access.sub == sub && !roles.is_empty() => return Ok(roles),
        Some(_) if access.sub == sub => (NO_CONSOLE_ACCESS, "no console role"),
        _ => (UNAUTHENTICATED, "no roles claim"),
    };
    tracing::info!(sub, reason, "admin.oidc.refresh_denied");
    Err(denied)
}

fn failed(reason: String) -> String {
    tracing::info!(reason, "admin.oidc.sign_in_refused");
    reason
}

fn principal(sub: &str, email: Option<&str>, roles: BTreeSet<Role>) -> Principal {
    Principal {
        subject: sub.to_owned(),
        display: email.unwrap_or(sub).to_owned(),
        roles,
        via: Via::Oidc,
    }
}

fn role_names(roles: &BTreeSet<Role>) -> Vec<String> {
    let mut names: Vec<String> = roles.iter().map(|role| role.as_str().to_owned()).collect();
    names.sort_unstable();
    names
}

/// Userinfo's email, if it is one line of printable text. Read only after the subjects matched.
pub fn email_of(info: &Map<String, Value>) -> Option<String> {
    static PRINTABLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A(?: |[^\p{C}\p{Z}])+\z").expect("valid pattern"));
    let email = info.get("email")?.as_str()?;
    let is_usable = PRINTABLE.is_match(email) && pytext::len(email) <= MAX_EMAIL_CHARS;
    is_usable.then(|| email.to_owned())
}

/// When a session ends however much it is used: with its refresh token.
pub fn session_expiry(now: DateTime<Utc>, tokens: &TokenResponse) -> DateTime<Utc> {
    let seconds = tokens.refresh_expires_in.filter(|seconds| *seconds > 0);
    let stated = seconds
        .and_then(TimeDelta::try_seconds)
        .and_then(|lifetime| now.checked_add_signed(lifetime));
    stated.unwrap_or_else(|| now + REFRESH_LIFETIME)
}
