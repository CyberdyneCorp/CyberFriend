//! Token verification, exactly as the issuer's contract states it.
//!
//! Access token: RS256 against the issuer's key set, `iss` equal to discovery's, `exp` in the
//! future, `type == "access"`, `aud == "cyberfriend"`. Id token: RS256, `iss`, `aud == client_id`,
//! `exp`, not `type == "access"`, and at sign-in the nonce that sign-in issued. People are keyed on
//! `sub`.
//!
//! Times are checked against the `now` the caller passes, without leeway, so the session code and
//! these rules agree about what "now" is.
//!
//! Roles come from the verified access token only. The claim is a list of `"<client_id>:<role>"`.
//! An absent claim, or one that is not a list, is *unknown* and returned as `None`, which every
//! caller treats as a denial. A claim with neither console role is an empty set: a different
//! refusal, but still one.
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use aws_lc_rs::signature::ParsedPublicKey;
use base64::{
    Engine, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use super::{config::ACCESS_AUDIENCE, crypto::same_digest, provider::ProviderUnavailable};
use crate::admin::auth::Role;

const ALGORITHM: &str = "RS256";
/// OIDC Core: `sub` is at most 255 ASCII characters.
const MAX_SUBJECT_BYTES: usize = 255;
/// The end of year 9999, which is as far as the stored timestamps go.
const LAST_MOMENT: f64 = 253_402_300_799.0;

type Claims = Map<String, Value>;

/// An RSA public key bound to RS256: it cannot verify a signature of another algorithm.
pub type VerificationKey = Arc<ParsedPublicKey>;

/// A token failed one rule. The message is the rule's name, never the token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidToken(pub &'static str);

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum VerifyError {
    #[error(transparent)]
    Invalid(#[from] InvalidToken),
    /// The issuer's keys could not be fetched, so the token could not be judged.
    #[error(transparent)]
    Unavailable(#[from] ProviderUnavailable),
}

/// The issuer's signing keys, by key id.
#[async_trait]
pub trait KeySource: Send + Sync {
    /// The public key for `kid`, refetching the key set once on a miss.
    async fn key_for(
        &self,
        kid: Option<&str>,
    ) -> Result<Option<VerificationKey>, ProviderUnavailable>;
}

/// What a token is checked against.
#[derive(Clone, Copy)]
pub struct Expected<'a> {
    pub keys: &'a dyn KeySource,
    /// Discovery's `issuer`.
    pub issuer: &'a str,
    pub client_id: &'a str,
    pub now: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessClaims {
    pub sub: String,
    /// `None`: the roles claim is absent, so the roles are unknown, and denied.
    pub roles: Option<BTreeSet<Role>>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdClaims {
    pub sub: String,
    pub expires_at: DateTime<Utc>,
    pub auth_time: Option<DateTime<Utc>>,
}

pub async fn verify_access_token(
    token: &str,
    expected: Expected<'_>,
) -> Result<AccessClaims, VerifyError> {
    let verified = verified(token, expected, ACCESS_AUDIENCE).await?;
    if !is_access_token(&verified.claims) {
        return Err(InvalidToken("type").into());
    }
    Ok(AccessClaims {
        roles: roles_from(&verified.claims, expected.client_id),
        sub: verified.sub,
        expires_at: verified.expires_at,
    })
}

/// `nonce_hash` is the sign-in's; `None` only for an id token that came from a refresh.
pub async fn verify_id_token(
    token: &str,
    expected: Expected<'_>,
    nonce_hash: Option<&str>,
) -> Result<IdClaims, VerifyError> {
    let verified = verified(token, expected, expected.client_id).await?;
    let claims = &verified.claims;
    // The client id is `cyberfriend`, the access audience too, so `aud` alone cannot tell the two
    // apart: an access token is never an id token.
    if is_access_token(claims) {
        return Err(InvalidToken("type").into());
    }
    if let Some(expected) = nonce_hash {
        let nonce = claims.get("nonce").and_then(Value::as_str);
        if !nonce.is_some_and(|nonce| same_digest(nonce, expected)) {
            return Err(InvalidToken("nonce").into());
        }
    }
    let auth_time = match claims.get("auth_time").and_then(Value::as_f64) {
        Some(seconds) => Some(moment(seconds).ok_or(InvalidToken("auth_time"))?),
        None => None,
    };
    Ok(IdClaims {
        auth_time,
        sub: verified.sub,
        expires_at: verified.expires_at,
    })
}

pub fn roles_from(claims: &Claims, client_id: &str) -> Option<BTreeSet<Role>> {
    let granted = claims.get("roles")?.as_array()?;
    let has = |role: &Role| {
        let name = format!("{client_id}:{}", role.as_str());
        granted.iter().any(|claim| *claim == name)
    };
    Some(Role::ALL.into_iter().filter(has).collect())
}

fn is_access_token(claims: &Claims) -> bool {
    claims.get("type").is_some_and(|kind| kind == "access")
}

/// A token that passed every rule the two kinds share.
struct Verified {
    claims: Claims,
    sub: String,
    expires_at: DateTime<Utc>,
}

async fn verified(
    token: &str,
    expected: Expected<'_>,
    audience: &str,
) -> Result<Verified, VerifyError> {
    let token = CompactToken::parse(token).ok_or(InvalidToken("malformed"))?;
    if token.header.get("alg").is_none_or(|alg| alg != ALGORITHM) {
        return Err(InvalidToken("alg").into());
    }
    let kid = token.header.get("kid").and_then(Value::as_str);
    let key = expected.keys.key_for(kid).await?;
    let key = key.ok_or(InvalidToken("kid"))?;
    // Nothing the token claims is read before this has passed.
    key.verify_sig(token.signed.as_bytes(), &token.signature)
        .map_err(|_| InvalidToken("signature"))?;
    let claims: Claims =
        serde_json::from_slice(&token.payload).map_err(|_| InvalidToken("signature"))?;
    require_claims(&claims)?;
    check_issuer_and_audience(&claims, expected.issuer, audience)?;
    let expires_at = check_times(&claims, expected.now)?;
    let sub = subject(&claims)?;
    Ok(Verified {
        claims,
        sub,
        expires_at,
    })
}

const BASE64URL: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// A JWS in compact form, decoded but not verified.
struct CompactToken<'a> {
    header: Map<String, Value>,
    payload: Vec<u8>,
    signature: Vec<u8>,
    /// What the signature covers.
    signed: &'a str,
}

impl<'a> CompactToken<'a> {
    fn parse(token: &'a str) -> Option<Self> {
        let (signed, signature) = token.rsplit_once('.')?;
        let (header, payload) = signed.split_once('.')?;
        let header: Map<String, Value> =
            serde_json::from_slice(&BASE64URL.decode(header).ok()?).ok()?;
        // `crit` names extensions that must be understood, and none is. `b64: false` is one of
        // them, and changes what was signed.
        let extended =
            header.contains_key("crit") || header.get("b64").is_some_and(|b64| b64 == false);
        let bad_kid = header.get("kid").is_some_and(|kid| !kid.is_string());
        if extended || bad_kid {
            return None;
        }
        Some(Self {
            header,
            payload: BASE64URL.decode(payload).ok()?,
            signature: BASE64URL.decode(signature).ok()?,
            signed,
        })
    }
}

fn require_claims(claims: &Claims) -> Result<(), InvalidToken> {
    let required = [
        ("exp", "missing exp"),
        ("iss", "missing iss"),
        ("aud", "missing aud"),
        ("sub", "missing sub"),
    ];
    for (claim, rule) in required {
        if claims.get(claim).is_none_or(Value::is_null) {
            return Err(InvalidToken(rule));
        }
    }
    // Optional, but a token id is a string.
    if claims.get("jti").is_some_and(|id| !id.is_string()) {
        return Err(InvalidToken("signature"));
    }
    Ok(())
}

fn check_issuer_and_audience(
    claims: &Claims,
    issuer: &str,
    audience: &str,
) -> Result<(), InvalidToken> {
    if claims["iss"] != issuer {
        return Err(InvalidToken("iss"));
    }
    let named = match &claims["aud"] {
        Value::String(one) => one == audience,
        Value::Array(many) => {
            many.iter().all(Value::is_string) && many.iter().any(|one| one == audience)
        }
        _ => false,
    };
    if named {
        Ok(())
    } else {
        Err(InvalidToken("aud"))
    }
}

/// When the token expires, if it is valid at `now`.
fn check_times(claims: &Claims, now: DateTime<Utc>) -> Result<DateTime<Utc>, InvalidToken> {
    let now = now.timestamp_micros() as f64 / 1e6;
    let exp = claims["exp"].as_f64().filter(|exp| *exp > now);
    let expires_at = exp.and_then(moment).ok_or(InvalidToken("exp"))?;
    match claims.get("nbf").map(Value::as_f64) {
        None => Ok(expires_at),
        Some(Some(nbf)) if nbf <= now => Ok(expires_at),
        Some(_) => Err(InvalidToken("nbf")),
    }
}

/// No whitespace or control characters, so that a subject can be written into `oidc:<sub>` and into
/// log lines without escaping.
fn subject(claims: &Claims) -> Result<String, InvalidToken> {
    let sub = claims["sub"].as_str().unwrap_or_default();
    let well_formed = (1..=MAX_SUBJECT_BYTES).contains(&sub.len())
        && sub.bytes().all(|byte| byte.is_ascii_graphic());
    if well_formed {
        Ok(sub.to_owned())
    } else {
        Err(InvalidToken("sub"))
    }
}

fn moment(seconds: f64) -> Option<DateTime<Utc>> {
    if !(0.0..=LAST_MOMENT).contains(&seconds) {
        return None;
    }
    DateTime::from_timestamp_micros((seconds * 1e6).round_ties_even() as i64)
}
