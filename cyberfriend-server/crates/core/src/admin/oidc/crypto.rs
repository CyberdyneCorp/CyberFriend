//! Random values, hashes, PKCE, and the cipher that keeps tokens unusable at rest.
//!
//! The stored forms are those of the Python release: sessions made by one open in the other.
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const RANDOM_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;

/// 32 random bytes, url-safe. For session ids, state, nonce and the binding.
pub fn random_value() -> String {
    let mut bytes = [0u8; RANDOM_BYTES];
    OsRng.fill_bytes(&mut bytes);
    BASE64_URL_SAFE_NO_PAD.encode(bytes)
}

/// SHA-256 as hex. What is stored in place of a session id, a state or a binding.
pub fn digest(value: &str) -> String {
    hex::encode(Sha256::digest(value))
}

/// Whether `value` has this digest, in time that does not depend on where they differ.
pub fn same_digest(value: &str, expected_digest: &str) -> bool {
    digest(value)
        .as_bytes()
        .ct_eq(expected_digest.as_bytes())
        .into()
}

/// The S256 code challenge: `base64url(sha256(verifier))`, unpadded.
pub fn pkce_challenge(verifier: &str) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(verifier))
}

/// A stored token did not decrypt: wrong key, wrong row, or tampered. Names the column.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UnreadableCiphertext(String);

/// AES-256-GCM under `ADMIN_SESSION_KEY`. A sealed value is the nonce, the ciphertext and the tag.
///
/// The associated data names the row and the column, so a ciphertext copied into another session's
/// row, or from the refresh column to the access column, fails to decrypt instead of being used
/// there.
pub struct TokenCipher(Aes256Gcm);

impl TokenCipher {
    pub fn new(key: &[u8; 32]) -> Self {
        Self(Aes256Gcm::new(key.into()))
    }

    pub fn seal(&self, plaintext: &str, context: &str) -> Vec<u8> {
        let mut nonce = [0u8; NONCE_BYTES];
        OsRng.fill_bytes(&mut nonce);
        let payload = Payload {
            msg: plaintext.as_bytes(),
            aad: context.as_bytes(),
        };
        let body = self
            .0
            .encrypt(Nonce::from_slice(&nonce), payload)
            .expect("a token is far below the size limit of AES-GCM");
        [nonce.as_slice(), &body].concat()
    }

    /// `context` is `<column>:<row>`, the one the value was sealed with.
    pub fn open(&self, sealed: &[u8], context: &str) -> Result<String, UnreadableCiphertext> {
        let unreadable = || {
            let column = context.split(':').next().unwrap_or_default();
            UnreadableCiphertext(column.to_owned())
        };
        let (nonce, msg) = sealed
            .split_at_checked(NONCE_BYTES)
            .ok_or_else(unreadable)?;
        let aad = context.as_bytes();
        let plain = self
            .0
            .decrypt(Nonce::from_slice(nonce), Payload { msg, aad })
            .map_err(|_| unreadable())?;
        String::from_utf8(plain).map_err(|_| unreadable())
    }
}
