//! The console's credential store and change record.
//!
//! The grant and withdrawal functions at the bottom exist because a credential and the record of who
//! granted it are only worth having together. Issued in one transaction and recorded in another, a
//! crash between the two leaves a working console credential that nothing accounts for.
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    admin::{
        audit::{
            Change, ChangeKind, ChangeRecord, ChangeRecordStore, ConfigurationChange, by_shell,
        },
        auth::{IssuedOperatorToken, Operator, OperatorTokenRecord, OperatorTokens},
    },
    app::tokens::hash_token,
};
use sqlx::{FromRow, PgConnection, PgPool};

use crate::{admin_sql, decode::known, sql::limit as bound};

/// A stored name, back as an [`Operator`], or `None` if it is not one.
///
/// Every name goes through [`Operator`] on the way in, so this only fires if a row was written
/// around the application. It fails closed: changes made with a credential whose operator cannot be
/// named could not be attributed.
fn operator(name: &str) -> Option<Operator> {
    let operator = Operator::new(name);
    if operator.is_err() {
        tracing::error!(operator = name, "admin.unusable_operator_name");
    }
    operator.ok()
}

async fn insert_token(
    connection: &mut PgConnection,
    issued: &IssuedOperatorToken,
) -> sqlx::Result<()> {
    sqlx::query(admin_sql::INSERT_ADMIN_TOKEN)
        .bind(&issued.token_hash)
        .bind(issued.operator.name())
        .bind(&issued.label)
        .execute(connection)
        .await?;
    Ok(())
}

async fn revoke_tokens(connection: &mut PgConnection, operator: &Operator) -> sqlx::Result<u64> {
    let revoked = sqlx::query(admin_sql::REVOKE_OPERATOR_TOKENS)
        .bind(operator.name())
        .execute(connection)
        .await?;
    Ok(revoked.rows_affected())
}

async fn live_credentials(connection: &mut PgConnection, operator: &Operator) -> sqlx::Result<u64> {
    let live: i64 = sqlx::query_scalar(admin_sql::COUNT_LIVE_OPERATOR_TOKENS)
        .bind(operator.name())
        .fetch_one(connection)
        .await?;
    Ok(live.unsigned_abs())
}

/// The console credentials, stored as hashes.
///
/// Every write is scoped to one operator, so revoking or rotating one person's credential never
/// touches anyone else's.
pub struct PostgresOperatorTokens {
    pool: PgPool,
}

impl PostgresOperatorTokens {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl OperatorTokens for PostgresOperatorTokens {
    async fn operator_for_token(&self, token: &str) -> anyhow::Result<Option<Operator>> {
        let found: Option<String> = sqlx::query_scalar(admin_sql::LOOKUP_ADMIN_TOKEN)
            .bind(hash_token(token))
            .fetch_optional(&self.pool)
            .await?;
        Ok(found.as_deref().and_then(operator))
    }

    async fn issue(&self, operator: &Operator, label: &str) -> anyhow::Result<IssuedOperatorToken> {
        let issued = IssuedOperatorToken::mint(operator.clone(), label);
        let mut connection = self.pool.acquire().await?;
        insert_token(&mut connection, &issued).await?;
        Ok(issued)
    }

    async fn revoke(&self, operator: &Operator) -> anyhow::Result<u64> {
        let mut connection = self.pool.acquire().await?;
        Ok(revoke_tokens(&mut connection, operator).await?)
    }

    async fn live_credentials(&self, operator: &Operator) -> anyhow::Result<u64> {
        let mut connection = self.pool.acquire().await?;
        Ok(live_credentials(&mut connection, operator).await?)
    }

    async fn active_tokens(&self) -> anyhow::Result<Vec<OperatorTokenRecord>> {
        let rows: Vec<(String, String, String, DateTime<Utc>)> =
            sqlx::query_as(admin_sql::ACTIVE_ADMIN_TOKENS)
                .fetch_all(&self.pool)
                .await?;
        let records = rows
            .into_iter()
            .filter_map(|(token_hash, name, label, issued_at)| {
                Some(OperatorTokenRecord {
                    operator: operator(&name)?,
                    token_hash,
                    label,
                    issued_at,
                    revoked_at: None,
                })
            });
        Ok(records.collect())
    }
}

#[derive(FromRow)]
struct EntryRow {
    id: i64,
    recorded_at: DateTime<Utc>,
    operator: String,
    operator_display: Option<String>,
    setting: String,
    kind: String,
    before_value: Option<String>,
    after_value: Option<String>,
    reason: Option<String>,
}

impl EntryRow {
    fn into_record(self) -> anyhow::Result<ChangeRecord> {
        Ok(ChangeRecord {
            sequence: self.id,
            recorded_at: self.recorded_at,
            operator: self.operator,
            setting: self.setting,
            kind: known(&self.kind, ChangeKind::parse)?,
            before: self.before_value,
            after: self.after_value,
            reason: self.reason,
            operator_display: self.operator_display,
        })
    }
}

/// The durable change record. Append and read; there is nothing else, and a trigger refuses an
/// UPDATE or a DELETE written by hand.
pub struct PostgresChangeRecord {
    pool: PgPool,
}

impl PostgresChangeRecord {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl ChangeRecordStore for PostgresChangeRecord {
    async fn record(
        &self,
        change: &ConfigurationChange,
        now: Option<DateTime<Utc>>,
    ) -> anyhow::Result<ChangeRecord> {
        let mut connection = self.pool.acquire().await?;
        Ok(append_change(&mut connection, change, now).await?)
    }

    async fn recent(&self, limit: usize) -> anyhow::Result<Vec<ChangeRecord>> {
        let rows: Vec<EntryRow> = sqlx::query_as(admin_sql::RECENT_CONFIG_AUDIT)
            .bind(bound(limit))
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(EntryRow::into_record).collect()
    }
}

/// Writes one entry on a caller's connection, which is what lets a change and its record share a
/// transaction.
pub async fn append_change(
    connection: &mut PgConnection,
    change: &ConfigurationChange,
    now: Option<DateTime<Utc>>,
) -> sqlx::Result<ChangeRecord> {
    let (sequence, recorded_at) = sqlx::query_as(admin_sql::APPEND_CONFIG_AUDIT)
        .bind(change.operator())
        .bind(change.operator_display())
        .bind(change.setting())
        .bind(change.kind().as_str())
        .bind(change.before())
        .bind(change.after())
        .bind(change.reason())
        .bind(now)
        .fetch_one(connection)
        .await?;
    Ok(change.recorded(sequence, recorded_at))
}

// --- grant and withdrawal, recorded in the same transaction ------------

/// Issues a credential and records the grant, atomically.
///
/// Recorded as an escalation rather than an ordinary edit: it widens who may change what the agent
/// reaches.
pub async fn grant_console_access(
    pool: &PgPool,
    operator: &Operator,
    label: &str,
) -> anyhow::Result<IssuedOperatorToken> {
    let issued = IssuedOperatorToken::mint(operator.clone(), label);
    let mut tx = pool.begin().await?;
    let before = live_credentials(&mut tx, operator).await?;
    insert_token(&mut tx, &issued).await?;
    let change = by_shell(Change {
        setting: &access_setting(operator),
        kind: ChangeKind::Escalation,
        before: Some(&credentials(before)),
        after: Some(&credentials(before + 1)),
        reason: Some(&format!(
            "credential issued from the operator CLI (label={})",
            quoted(label)
        )),
    })?;
    append_change(&mut tx, &change, None).await?;
    tx.commit().await?;
    Ok(issued)
}

/// Revokes one operator's credentials and records it, atomically. Returns how many.
///
/// An ordinary change, not an escalation: this narrows access.
pub async fn withdraw_console_access(pool: &PgPool, operator: &Operator) -> anyhow::Result<u64> {
    let mut tx = pool.begin().await?;
    let before = live_credentials(&mut tx, operator).await?;
    let revoked = revoke_tokens(&mut tx, operator).await?;
    let change = by_shell(Change {
        setting: &access_setting(operator),
        kind: ChangeKind::Applied,
        before: Some(&credentials(before)),
        // More are revoked than were counted when one was issued in between.
        after: Some(&credentials(before.saturating_sub(revoked))),
        reason: Some("credential revoked from the operator CLI"),
    })?;
    append_change(&mut tx, &change, None).await?;
    tx.commit().await?;
    Ok(revoked)
}

fn access_setting(operator: &Operator) -> String {
    format!("console_access:{operator}")
}

fn credentials(count: u64) -> String {
    format!("{count} live credential(s)")
}

/// A label between quotes on one line, as Python's `repr` writes it.
fn quoted(label: &str) -> String {
    let quote = if label.contains('\'') && !label.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut quoted = String::from(quote);
    for c in label.chars() {
        match c {
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            '\\' => quoted.push_str("\\\\"),
            c if c == quote => quoted.extend(['\\', c]),
            c if c.is_control() => quoted.push_str(&format!("\\x{:02x}", u32::from(c))),
            c => quoted.push(c),
        }
    }
    quoted.push(quote);
    quoted
}

#[cfg(test)]
mod tests {
    use super::quoted;

    /// Expected values are what Python 3 prints for `repr`.
    #[test]
    fn labels_are_quoted_as_python_does() {
        let cases = [
            ("", "''"),
            ("laptop da Ana", "'laptop da Ana'"),
            ("Ana's", "\"Ana's\""),
            ("a'b\"c", "'a\\'b\"c'"),
            ("a\nb\\\u{1b}", "'a\\nb\\\\\\x1b'"),
        ];
        for (label, expected) in cases {
            assert_eq!(quoted(label), expected);
        }
    }
}
