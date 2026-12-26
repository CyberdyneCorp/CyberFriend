//! Sign-in settings, read from the environment. The issuer is the switch.
//!
//! Issuer unset: sign-in is off and `cfa_` tokens are admin, whatever else is set. That is the
//! break-glass rollback: unsetting one variable must bring admin back, so the others left in place
//! are ignored with a warning rather than refusing to start at the moment a change is urgent.
//!
//! Issuer set: the other four are required. The issuer alone lowers every `cfa_` token to operator,
//! and without the client, the session key and the public URL nobody could sign in to get admin
//! back. So this refuses to start and names what is missing.
//!
//! The issuer URL is also all that chooses between CyberdyneAuth and Pyloros: everything that
//! differs between them is read from the discovery document.
use std::{collections::HashMap, fmt};

use base64::{
    Engine, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};

pub use cyberfriend_core::admin::oidc::config::{CLIENT_SECRET_VAR, SECRET_VARS, SESSION_KEY_VAR};

use crate::config::https_authority;

pub const ISSUER_VAR: &str = "ADMIN_OIDC_ISSUER";
pub const CLIENT_ID_VAR: &str = "ADMIN_OIDC_CLIENT_ID";
pub const PUBLIC_URL_VAR: &str = "ADMIN_PUBLIC_URL";
pub const SCOPES_VAR: &str = "ADMIN_OIDC_SCOPES";

pub const REQUIRED_VARS: [&str; 5] = [
    ISSUER_VAR,
    CLIENT_ID_VAR,
    CLIENT_SECRET_VAR,
    SESSION_KEY_VAR,
    PUBLIC_URL_VAR,
];

/// The `aud` every access token must carry, whatever the client id is.
pub const ACCESS_AUDIENCE: &str = "cyberfriend";

pub const DEFAULT_SCOPES: &str = "openid email profile";

const SESSION_KEY_BYTES: usize = 32;

/// Sign-in is partly configured, or a value cannot be used. Never repeats a value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct MisconfiguredSignIn(String);

/// Everything the console needs to talk to the issuer and keep sessions.
#[derive(Clone)]
pub struct SignInSettings {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub session_key: [u8; SESSION_KEY_BYTES],
    /// https, without a trailing slash.
    pub public_url: String,
    pub scopes: String,
}

impl fmt::Debug for SignInSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignInSettings")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("public_url", &self.public_url)
            .field("scopes", &self.scopes)
            .finish_non_exhaustive()
    }
}

impl SignInSettings {
    pub fn public_origin(&self) -> String {
        let authority = https_authority(&self.public_url).unwrap_or_default();
        format!("https://{authority}")
    }

    pub fn redirect_uri(&self) -> String {
        format!("{}/auth/callback", self.public_url)
    }

    pub fn post_logout_redirect_uri(&self) -> String {
        format!("{}/", self.public_url)
    }

    pub fn console_url(&self) -> String {
        format!("{}/#/status", self.public_url)
    }

    /// `<client_id>:<role>`, the form the roles claim uses.
    pub fn role_claim(&self, role: &str) -> String {
        format!("{}:{role}", self.client_id)
    }
}

/// The settings, or `None` when sign-in is off.
pub fn sign_in_settings(
    environ: &HashMap<String, String>,
) -> Result<Option<SignInSettings>, MisconfiguredSignIn> {
    let value = |name: &str| environ.get(name).map_or("", |v| v.trim());
    let (set, missing): (Vec<&str>, Vec<&str>) = REQUIRED_VARS
        .iter()
        .partition(|name| !value(name).is_empty());
    if value(ISSUER_VAR).is_empty() {
        if !set.is_empty() {
            let mut ignored = set;
            ignored.sort_unstable();
            // Names only: two of these are secrets.
            tracing::warn!(?ignored, "admin.oidc.off_without_issuer");
        }
        return Ok(None);
    }
    if !missing.is_empty() {
        return Err(MisconfiguredSignIn(format!(
            "CyberdyneAuth sign-in is partly configured; also set {}",
            missing.join(", ")
        )));
    }
    let scopes = value(SCOPES_VAR);
    Ok(Some(SignInSettings {
        issuer: value(ISSUER_VAR).to_owned(),
        client_id: value(CLIENT_ID_VAR).to_owned(),
        client_secret: value(CLIENT_SECRET_VAR).to_owned(),
        session_key: session_key(value(SESSION_KEY_VAR))?,
        public_url: public_url(value(PUBLIC_URL_VAR))?,
        scopes: if scopes.is_empty() {
            DEFAULT_SCOPES.to_owned()
        } else {
            scopes.to_owned()
        },
    }))
}

const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireNone),
);

/// 32 bytes, base64: standard or url-safe, padding optional.
///
/// Characters outside the alphabet are skipped, as the Python release did: a deployment whose key
/// has a stray one must keep reading its sessions.
fn session_key(raw: &str) -> Result<[u8; SESSION_KEY_BYTES], MisconfiguredSignIn> {
    let standard: String = raw
        .replace('-', "+")
        .replace('_', "/")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/'))
        .collect();
    let key = LENIENT
        .decode(standard)
        .map_err(|_| MisconfiguredSignIn(format!("{SESSION_KEY_VAR} must be base64")))?;
    key.try_into().map_err(|_| {
        MisconfiguredSignIn(format!(
            "{SESSION_KEY_VAR} must decode to {SESSION_KEY_BYTES} bytes \
             (generate one with: openssl rand -base64 32)"
        ))
    })
}

/// An https URL without a trailing slash. `__Host-` cookies need https.
fn public_url(raw: &str) -> Result<String, MisconfiguredSignIn> {
    if https_authority(raw).is_none() {
        return Err(MisconfiguredSignIn(format!(
            "{PUBLIC_URL_VAR} must be the console's https URL, e.g. https://admin.example.com"
        )));
    }
    Ok(raw.trim_end_matches('/').to_owned())
}
