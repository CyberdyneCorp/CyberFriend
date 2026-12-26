//! User sign-in: `/link`, the plain and the fresh sign-in, and user sessions.
//!
//! Every user sign-in starts and ends like the console's (`oidc::service`). Then, by its purpose:
//!
//! - **link**: started by `/link` with `prompt=login`. The code's digest rides in the login record,
//!   so only the browser that opened the link can finish it. The link is made only when userinfo says
//!   the email is verified and it is the one the person consented with.
//! - **user**: any valid access token may open a user session. Roles are not consulted, because a
//!   plain user may have none.
//! - **fresh**: a sign-in with `max_age`. The id token must then carry an `auth_time` within it,
//!   which becomes the session's `fresh_auth_at`: "delete everything" needs a recent one.
//!
//! A session belongs to an account, not a person. Who the person is comes from the link on every
//! request, so an unlink or an erasure takes effect on the next one.
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{accounts::AccountLinking, clock::Clock},
    ports::accounts::LinkOutcome,
};
use serde_json::Value;

use super::store::{RefreshedUserTokens, UserSessionRecord, UserSessionStore};
use crate::admin::{
    auth::{UNAUTHENTICATED, Verdict},
    oidc::{
        crypto::{digest, random_value},
        service::{
            Beginning, Begun, IDLE_TIMEOUT, REFRESH_WINDOW, SessionCipher, SessionLocks, SignIn,
            SignInError, Verified, email_of, session_expiry,
        },
        store::LoginRecord,
        verify::InvalidToken,
    },
};

/// How long after a sign-in "delete everything" still counts it as fresh.
pub const FRESH_WINDOW: TimeDelta = TimeDelta::seconds(300);
/// How far in the future an `auth_time` may be and still be believed.
pub const CLOCK_SKEW: TimeDelta = TimeDelta::seconds(60);

/// What a user sign-in is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserPurpose {
    User,
    Link,
    Fresh,
}

impl UserPurpose {
    pub const ALL: [Self; 3] = [Self::User, Self::Link, Self::Fresh];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Link => "link",
            Self::Fresh => "fresh",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|purpose| purpose.as_str() == text)
    }
}

/// The signed-in account on a `/me` request. Not a person: see `AccountLinking::person_for`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserPrincipal {
    pub sub: String,
    pub email: Option<String>,
    pub session_hash: String,
    pub fresh_auth_at: Option<DateTime<Utc>>,
}

impl UserPrincipal {
    pub fn fresh(&self, now: DateTime<Utc>) -> bool {
        self.fresh_auth_at
            .is_some_and(|at| now - at <= FRESH_WINDOW)
    }
}

/// Why `/link` made no link. Each has its own page, and none reveals more than the person signed in
/// already knows about their own account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkFailure {
    Failed,
    Unverified,
    Refused,
}

impl LinkFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Unverified => "unverified",
            Self::Refused => "refused",
        }
    }
}

/// How a user sign-in ended. No `Debug`: the session id is a credential.
pub enum UserSignInResult {
    SignedIn { session_id: String },
    LinkRefused(LinkFailure),
    Failed(String),
}

/// Sign-in and sessions for the user area, over the console's OIDC client.
pub struct UserSignIn {
    sign_in: Arc<SignIn>,
    sessions: Arc<dyn UserSessionStore>,
    linking: AccountLinking,
    clock: Clock,
    cipher: SessionCipher,
    locks: SessionLocks,
}

impl UserSignIn {
    pub fn new(
        sign_in: Arc<SignIn>,
        sessions: Arc<dyn UserSessionStore>,
        linking: AccountLinking,
        clock: Clock,
    ) -> Self {
        Self {
            cipher: SessionCipher::new(sign_in.settings(), "user-"),
            sign_in,
            sessions,
            linking,
            clock,
            locks: SessionLocks::default(),
        }
    }

    pub fn sign_in(&self) -> &SignIn {
        &self.sign_in
    }

    pub fn linking(&self) -> &AccountLinking {
        &self.linking
    }

    pub fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    // --- starting ----------------------------------------------------------

    /// `/link` passes the code's digest and asks for a new login; the fresh sign-in asks for
    /// `max_age`.
    pub async fn begin(
        &self,
        purpose: UserPurpose,
        code_sha256: Option<&[u8]>,
    ) -> anyhow::Result<Begun> {
        let code_hash = code_sha256.map(hex::encode);
        let beginning = Beginning {
            purpose: purpose.as_str(),
            link_code_hash: code_hash.as_deref(),
            max_age: (purpose == UserPurpose::Fresh).then(|| FRESH_WINDOW.num_seconds()),
            prompt: (purpose == UserPurpose::Link).then_some("login"),
        };
        self.sign_in.begin(beginning).await
    }

    // --- the callback ------------------------------------------------------

    /// Finishes a user sign-in whose login record the callback consumed.
    pub async fn complete(
        &self,
        login: &LoginRecord,
        code: Option<&str>,
        binding: Option<&str>,
    ) -> anyhow::Result<UserSignInResult> {
        let Some(purpose) = UserPurpose::parse(&login.purpose) else {
            return Ok(failed("state"));
        };
        let verified = match self.sign_in.verify_callback(login, code, binding).await {
            Ok(verified) => verified,
            Err(reason) => return Ok(UserSignInResult::Failed(reason)),
        };
        let fresh_at = match fresh_auth(login, &verified) {
            Ok(fresh_at) => fresh_at,
            Err(reason) => return Ok(failed(reason)),
        };
        if purpose == UserPurpose::Link
            && let Some((failure, reason)) = self.link(login, &verified).await?
        {
            let failed_as = failure.as_str();
            tracing::info!(failure = failed_as, reason, "user.link_refused");
            return Ok(UserSignInResult::LinkRefused(failure));
        }
        let session_id = self.create_session(&verified, fresh_at).await?;
        Ok(UserSignInResult::SignedIn { session_id })
    }

    /// Makes the link, or says why not.
    async fn link(
        &self,
        login: &LoginRecord,
        verified: &Verified,
    ) -> anyhow::Result<Option<(LinkFailure, &'static str)>> {
        let Some(code_hash) = &login.link_code_hash else {
            return Ok(Some((LinkFailure::Failed, "no code")));
        };
        let is_verified = verified.info.get("email_verified") == Some(&Value::Bool(true));
        let Some(email) = email_of(&verified.info).filter(|_| is_verified) else {
            return Ok(Some((LinkFailure::Unverified, "email not verified")));
        };
        let issuer = self.sign_in.provider().issuer().await?;
        let (code, sub) = (hex::decode(code_hash)?, &verified.access.sub);
        let outcome = self.linking.link(&code, &email, issuer, sub).await?;
        let failure = match outcome {
            LinkOutcome::Linked => return Ok(None),
            LinkOutcome::BadCode => LinkFailure::Failed,
            LinkOutcome::OtherEmail | LinkOutcome::SubjectTaken => LinkFailure::Refused,
        };
        Ok(Some((failure, outcome.as_str())))
    }

    async fn create_session(
        &self,
        verified: &Verified,
        fresh_at: Option<DateTime<Utc>>,
    ) -> anyhow::Result<String> {
        let session_id = random_value();
        let id_hash = digest(&session_id);
        let (tokens, access, now) = (&verified.tokens, &verified.access, verified.now);
        let cipher = &self.cipher;
        let refresh_token = tokens.refresh_token.as_deref();
        let session = UserSessionRecord {
            sub: access.sub.clone(),
            email: email_of(&verified.info),
            access_token_enc: cipher.seal(&tokens.access_token, "access", &id_hash),
            refresh_token_enc: cipher.seal_optional(refresh_token, "refresh", &id_hash),
            id_token_enc: cipher.seal(&verified.id_token, "id", &id_hash),
            access_expires_at: access.expires_at,
            created_at: now,
            last_seen_at: now,
            expires_at: session_expiry(now, tokens),
            fresh_auth_at: fresh_at,
            revoked_at: None,
            id_hash,
        };
        self.sessions.create(session).await?;
        let fresh = fresh_at.is_some();
        tracing::info!(sub = access.sub, fresh, "user.signed_in");
        Ok(session_id)
    }

    // --- a request on a session --------------------------------------------

    /// The session's account, refreshed first when its token is nearly spent. Serialised per session
    /// as the console's is, and for the same reason.
    pub async fn authenticate(&self, session_id: &str) -> Verdict<UserPrincipal> {
        let id_hash = digest(session_id);
        let live = self.sessions.live(&id_hash, self.now(), IDLE_TIMEOUT);
        let Some(session) = live.await? else {
            return Ok(Err(UNAUTHENTICATED));
        };
        if session.access_expires_at - self.now() > REFRESH_WINDOW {
            return self.use_session(session).await;
        }
        let lock = self.locks.of(&id_hash);
        let _held = lock.lock().await;
        let live = self.sessions.live(&id_hash, self.now(), IDLE_TIMEOUT);
        let Some(session) = live.await? else {
            return Ok(Err(UNAUTHENTICATED));
        };
        if session.access_expires_at - self.now() > REFRESH_WINDOW {
            return self.use_session(session).await;
        }
        self.refresh(session).await
    }

    async fn use_session(&self, session: UserSessionRecord) -> Verdict<UserPrincipal> {
        let now = self.now();
        let sealed = &session.access_token_enc;
        let access = async {
            let token = self.cipher.open(sealed, "access", &session.id_hash)?;
            self.sign_in.verify_access(&token, now).await
        };
        match access.await {
            Ok(access) if access.sub == session.sub => {
                self.sessions.touch(&session.id_hash, now).await?;
                Ok(Ok(principal(session)))
            }
            Ok(_) => Ok(Err(UNAUTHENTICATED)),
            Err(error) => {
                tracing::info!(reason = %error, "user.session_token_refused");
                Ok(Err(UNAUTHENTICATED))
            }
        }
    }

    async fn refresh(&self, session: UserSessionRecord) -> Verdict<UserPrincipal> {
        let now = self.now();
        let (sub, id_hash) = (&session.sub, &session.id_hash);
        let (refreshed, new_refresh) = match self.rotate(&session, now).await {
            Ok(rotated) => rotated,
            Err(error) => {
                tracing::info!(sub, reason = %error, "user.refresh_failed");
                self.sessions.revoke(id_hash, now).await?;
                return Ok(Err(UNAUTHENTICATED));
            }
        };
        if !self.sessions.refreshed(id_hash, refreshed, now).await? {
            // Signed out meanwhile: the token we were just given is live, and nobody holds it.
            if let Some(token) = new_refresh {
                self.sign_in.provider().revoke(&token).await;
            }
            return Ok(Err(UNAUTHENTICATED));
        }
        Ok(Ok(principal(session)))
    }

    /// The tokens to store, and the new refresh token.
    async fn rotate(
        &self,
        session: &UserSessionRecord,
        now: DateTime<Utc>,
    ) -> Result<(RefreshedUserTokens, Option<String>), SignInError> {
        let (cipher, id_hash) = (&self.cipher, &session.id_hash);
        let sealed = session.refresh_token_enc.as_deref();
        let sealed = sealed.ok_or(InvalidToken("no refresh token"))?;
        let refresh_token = cipher.open(sealed, "refresh", id_hash)?;
        let rotated = self.sign_in.rotate(&refresh_token, &session.sub, now);
        let (tokens, access) = rotated.await?;
        if access.sub != session.sub {
            return Err(InvalidToken("sub").into());
        }
        let new_refresh = tokens.refresh_token.clone().filter(|t| !t.is_empty());
        let refreshed = RefreshedUserTokens {
            access_token_enc: cipher.seal(&tokens.access_token, "access", id_hash),
            refresh_token_enc: cipher
                .seal_optional(new_refresh.as_deref(), "refresh", id_hash)
                .or_else(|| session.refresh_token_enc.clone()),
            id_token_enc: cipher
                .seal_optional(tokens.id_token.as_deref(), "id", id_hash)
                .unwrap_or_else(|| session.id_token_enc.clone()),
            access_expires_at: access.expires_at,
            expires_at: match new_refresh {
                Some(_) => session_expiry(now, &tokens),
                None => session.expires_at,
            },
        };
        Ok((refreshed, new_refresh))
    }

    // --- ending ------------------------------------------------------------

    /// Revokes the session here, then its refresh token at the issuer.
    pub async fn sign_out(&self, session_id: Option<&str>) -> anyhow::Result<()> {
        let Some(session_id) = session_id.filter(|id| !id.is_empty()) else {
            return Ok(());
        };
        let id_hash = digest(session_id);
        let revoked = self.sessions.revoke(&id_hash, self.now());
        if let Some(session) = revoked.await?
            && let Some(token) = self.refresh_token(&session)
        {
            self.sign_in.provider().revoke(&token).await;
        }
        Ok(())
    }

    /// Ends every session of an account, and revokes the refresh token that was read before.
    pub async fn end_subject(&self, sub: &str, refresh_token: Option<&str>) -> anyhow::Result<()> {
        self.sessions.revoke_subject(sub, self.now()).await?;
        if let Some(token) = refresh_token {
            self.sign_in.provider().revoke(token).await;
        }
        Ok(())
    }

    /// The session's refresh token, to be read before an erasure deletes the row.
    pub async fn refresh_token_of(
        &self,
        principal: &UserPrincipal,
    ) -> anyhow::Result<Option<String>> {
        let live = self
            .sessions
            .live(&principal.session_hash, self.now(), IDLE_TIMEOUT);
        Ok(live.await?.and_then(|session| self.refresh_token(&session)))
    }

    fn refresh_token(&self, session: &UserSessionRecord) -> Option<String> {
        let sealed = session.refresh_token_enc.as_deref()?;
        let token = self.cipher.open(sealed, "refresh", &session.id_hash).ok()?;
        (!token.is_empty()).then_some(token)
    }
}

/// The verified `auth_time` when `max_age` was asked for, else `None`.
fn fresh_auth(
    login: &LoginRecord,
    verified: &Verified,
) -> Result<Option<DateTime<Utc>>, &'static str> {
    let Some(max_age) = login.max_age else {
        return Ok(None);
    };
    let auth_time = verified.identity.auth_time;
    let auth_time = auth_time.ok_or("no auth_time after max_age")?;
    let age = verified.now - auth_time;
    let is_recent = age <= TimeDelta::try_seconds(max_age).unwrap_or(FRESH_WINDOW);
    if !is_recent || age < -CLOCK_SKEW {
        return Err("auth_time outside max_age");
    }
    Ok(Some(auth_time))
}

fn principal(session: UserSessionRecord) -> UserPrincipal {
    UserPrincipal {
        sub: session.sub,
        email: session.email,
        session_hash: session.id_hash,
        fresh_auth_at: session.fresh_auth_at,
    }
}

fn failed(reason: &str) -> UserSignInResult {
    tracing::info!(reason, "user.sign_in_refused");
    UserSignInResult::Failed(reason.to_owned())
}
