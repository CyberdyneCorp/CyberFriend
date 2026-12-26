//! Implements [`PersonalKeyStore`]: keys sealed with AES-GCM.
//!
//! The key is sealed under `PERSONAL_SECRETS_KEY` before it reaches a statement, with
//! `person_secret:<person id>:<kind>:<server address>` as associated data, so a ciphertext copied
//! onto another person's row, read back under another kind, or meant for a server that has since
//! been moved to another address, fails to open instead of being sent. Only the last four
//! characters are stored in the clear.
//!
//! A key saved before the address was part of it, or while no server was configured, opens without
//! one. It is sealed again with the address the first time it is used.
use async_trait::async_trait;
use base64::{
    Engine, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    admin::oidc::crypto::TokenCipher,
    app::personal_keys::{PersonalKeyStore, last_four},
    domain::identity::PersonRef,
    ports::privacy::HeldKey,
};
use sqlx::PgPool;

use crate::{memory_postgres::person_id, personal_keys_sql};

pub const KEY_BYTES: usize = 32;
pub const KEY_VAR: &str = "PERSONAL_SECRETS_KEY";

/// `PERSONAL_SECRETS_KEY` is not 32 bytes of base64. Never repeats the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UnusableSecretsKey {
    #[error("{KEY_VAR} must be base64")]
    NotBase64,
    #[error(
        "{KEY_VAR} must decode to {KEY_BYTES} bytes (generate one with: openssl rand -base64 32)"
    )]
    WrongLength,
}

/// The cipher for `PERSONAL_SECRETS_KEY`: 32 bytes, base64 (either alphabet, padding optional).
///
/// Characters outside the alphabet are skipped, and nothing after the padding is read, as in the
/// Python release: a key that worked there must keep opening what it sealed.
pub fn secrets_cipher(raw: &str) -> Result<TokenCipher, UnusableSecretsKey> {
    let digits: String = raw
        .replace('+', "-")
        .replace('/', "_")
        .chars()
        .take_while(|c| *c != '=')
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    let lenient = GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent);
    let key = GeneralPurpose::new(&alphabet::URL_SAFE, lenient)
        .decode(digits)
        .map_err(|_| UnusableSecretsKey::NotBase64)?;
    let key = key
        .as_slice()
        .try_into()
        .map_err(|_| UnusableSecretsKey::WrongLength)?;
    Ok(TokenCipher::new(key))
}

fn context(person_id: i64, kind: &str, address: Option<&str>) -> String {
    let context = format!("person_secret:{person_id}:{kind}");
    match address {
        Some(address) => format!("{context}:{address}"),
        None => context,
    }
}

pub struct PostgresPersonalKeyStore {
    pool: PgPool,
    cipher: TokenCipher,
    address: Option<String>,
}

impl PostgresPersonalKeyStore {
    /// `address` is where the server the keys are for is reached, `None` while none is configured.
    pub fn new(pool: PgPool, cipher: TokenCipher, address: Option<String>) -> Self {
        Self {
            pool,
            cipher,
            address,
        }
    }

    /// The associated data of a key sealed now.
    fn bound(&self, person_id: i64, kind: &str) -> String {
        context(person_id, kind, self.address.as_deref())
    }

    /// The key of a row sealed without an address, sealed again with the one configured.
    async fn bind(
        &self,
        person_id: i64,
        kind: &str,
        sealed: &[u8],
    ) -> anyhow::Result<Option<String>> {
        let unbound = context(person_id, kind, None);
        let Ok(key) = self.cipher.open(sealed, &unbound) else {
            return Ok(None);
        };
        self.reseal(person_id, kind, sealed, &key).await?;
        Ok(Some(key))
    }

    /// Seal a key again with the address, unless it was replaced meanwhile.
    #[doc(hidden)]
    pub async fn reseal(
        &self,
        person_id: i64,
        kind: &str,
        sealed: &[u8],
        key: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(personal_keys_sql::RESEAL_KEY)
            .bind(person_id)
            .bind(kind)
            .bind(sealed)
            .bind(self.cipher.seal(key, &self.bound(person_id, kind)))
            .execute(&self.pool)
            .await?;
        tracing::info!(service = kind, "personal_keys.bound_to_address");
        Ok(())
    }
}

#[async_trait]
impl PersonalKeyStore for PostgresPersonalKeyStore {
    async fn save(
        &self,
        person: &PersonRef,
        service: &str,
        key: &str,
    ) -> anyhow::Result<Option<HeldKey>> {
        let mut tx = self.pool.begin().await?;
        let person_id = person_id(&mut tx, person).await?;
        let sealed = self.cipher.seal(key, &self.bound(person_id, service));
        let created: Option<DateTime<Utc>> = sqlx::query_scalar(personal_keys_sql::UPSERT_KEY)
            .bind(person_id)
            .bind(service)
            .bind(sealed)
            .bind(last_four(key))
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(created.map(|connected_at| HeldKey {
            service: service.to_owned(),
            last4: last_four(key).to_owned(),
            connected_at,
        }))
    }

    async fn key_for(&self, person: &PersonRef, service: &str) -> anyhow::Result<Option<String>> {
        let row: Option<(i64, Vec<u8>)> = sqlx::query_as(personal_keys_sql::KEY_OF_REQUESTER)
            .bind(&person.platform)
            .bind(person.platform_user_id)
            .bind(service)
            .fetch_optional(&self.pool)
            .await?;
        let Some((person_id, sealed)) = row else {
            return Ok(None);
        };
        let key = match self.cipher.open(&sealed, &self.bound(person_id, service)) {
            Ok(key) => Some(key),
            Err(_) if self.address.is_some() => self.bind(person_id, service, &sealed).await?,
            Err(_) => None,
        };
        if key.is_none() {
            // The server was moved to another address, PERSONAL_SECRETS_KEY was rotated, or the row
            // was tampered with. Treated as no key: the person is asked to connect again, nothing
            // is sent.
            tracing::error!(person = %person, service, "personal_keys.unreadable");
        }
        Ok(key)
    }

    async fn held(&self, person: &PersonRef, service: &str) -> anyhow::Result<Option<HeldKey>> {
        let row: Option<(String, DateTime<Utc>)> =
            sqlx::query_as(personal_keys_sql::HELD_KEY_OF_REQUESTER)
                .bind(&person.platform)
                .bind(person.platform_user_id)
                .bind(service)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(last4, connected_at)| HeldKey {
            service: service.to_owned(),
            last4,
            connected_at,
        }))
    }

    async fn forget(&self, person: &PersonRef, service: Option<&str>) -> anyhow::Result<u64> {
        let statement = match service {
            Some(_) => sqlx::query(personal_keys_sql::FORGET_KEY),
            None => sqlx::query(personal_keys_sql::FORGET_ALL_KEYS),
        };
        let mut query = statement
            .bind(&person.platform)
            .bind(person.platform_user_id);
        if let Some(service) = service {
            query = query.bind(service);
        }
        Ok(query.execute(&self.pool).await?.rows_affected())
    }
}
