//! Implements [`AlertStore`].
use anyhow::Context;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::alerts::{
        AddressSource, AlertKind, AlertLanguage, AlertRefusal, AlertState, AlertStore, AlertUpdate,
        DEFAULT_ALERTS_PER_PERSON, LpProtocol, LpTarget, NewAlert, PositionAlert, PriceDirection,
        PriceTarget, is_plain_symbol,
    },
};
use rust_decimal::Decimal;
use sqlx::{FromRow, PgConnection, PgPool};

use crate::{
    alerts_sql,
    decode::{known, known_or_null},
    sql::limit as bound,
};

pub const PLATFORM: &str = "discord";

#[derive(FromRow)]
struct AlertRow {
    id: i64,
    kind: String,
    chain: Option<String>,
    address: Option<String>,
    address_source: Option<String>,
    #[sqlx(flatten)]
    lp: LpColumns,
    threshold: Option<Decimal>,
    #[sqlx(flatten)]
    price: PriceColumns,
    edge_percent: Option<Decimal>,
    notify_return: bool,
    language: String,
    state: String,
    state_since: DateTime<Utc>,
    pending_state: Option<String>,
    pending_count: i16,
    last_value: Option<Decimal>,
    consecutive_failures: i32,
    created_at: DateTime<Utc>,
    next_check_at: DateTime<Utc>,
    last_checked_at: Option<DateTime<Utc>>,
    last_fired_at: Option<DateTime<Utc>>,
    disabled_at: Option<DateTime<Utc>>,
    disabled_reason: Option<String>,
}

impl AlertRow {
    fn into_alert(self, person: PersonRef) -> anyhow::Result<PositionAlert> {
        Ok(PositionAlert {
            id: self.id,
            person,
            kind: known(&self.kind, AlertKind::parse)?,
            chain: self.chain,
            address: self.address,
            language: known(&self.language, AlertLanguage::parse)?,
            state: known(&self.state, AlertState::parse)?,
            state_since: self.state_since,
            created_at: self.created_at,
            next_check_at: self.next_check_at,
            address_source: known_or_null(self.address_source.as_deref(), AddressSource::parse)?,
            lp: self.lp.into_target()?,
            threshold: self.threshold,
            price: self.price.into_target()?,
            edge_percent: self.edge_percent,
            notify_return: self.notify_return,
            pending_state: known_or_null(self.pending_state.as_deref(), AlertState::parse)?,
            pending_count: self.pending_count.into(),
            last_value: self.last_value,
            consecutive_failures: self.consecutive_failures,
            last_checked_at: self.last_checked_at,
            last_fired_at: self.last_fired_at,
            disabled_at: self.disabled_at,
            disabled_reason: self.disabled_reason.unwrap_or_default(),
        })
    }
}

/// The columns of a watched Uniswap position: all NULL for the other kinds.
#[derive(Default, FromRow)]
struct LpColumns {
    protocol: Option<String>,
    token_id: Option<String>,
    pool_ref: Option<String>,
    token0_symbol: Option<String>,
    token1_symbol: Option<String>,
    token0_decimals: Option<i16>,
    token1_decimals: Option<i16>,
    fee: Option<i32>,
}

impl LpColumns {
    fn into_target(self) -> anyhow::Result<Option<LpTarget>> {
        let Some(protocol) = known_or_null(self.protocol.as_deref(), LpProtocol::parse)? else {
            return Ok(None);
        };
        let missing = "a range alert without its position";
        Ok(Some(LpTarget {
            protocol,
            token_id: self.token_id.context(missing)?,
            pool_ref: self.pool_ref.context(missing)?,
            token0_symbol: shown(self.token0_symbol.context(missing)?),
            token1_symbol: shown(self.token1_symbol.context(missing)?),
            token0_decimals: self.token0_decimals.context(missing)?.into(),
            token1_decimals: self.token1_decimals.context(missing)?.into(),
            fee: self.fee.context(missing)?,
        }))
    }
}

/// Alerts made by the Python release can hold a symbol nobody checked.
fn shown(symbol: String) -> String {
    if is_plain_symbol(&symbol) {
        symbol
    } else {
        "?".to_owned()
    }
}

/// The columns of a watched price: all NULL for the other kinds.
#[derive(FromRow)]
struct PriceColumns {
    asset: Option<String>,
    direction: Option<String>,
    price_level: Option<Decimal>,
}

impl PriceColumns {
    fn into_target(self) -> anyhow::Result<Option<PriceTarget>> {
        let Some(asset) = self.asset else {
            return Ok(None);
        };
        let missing = "a price alert without its level";
        Ok(Some(PriceTarget {
            asset,
            direction: known(&self.direction.context(missing)?, PriceDirection::parse)?,
            level: self.price_level.context(missing)?,
        }))
    }
}

#[derive(FromRow)]
struct ClaimedRow {
    #[sqlx(flatten)]
    alert: AlertRow,
    platform_user_id: Option<i64>,
}

pub struct PostgresAlertStore {
    pool: PgPool,
    cap: i64,
    platform: String,
}

impl PostgresAlertStore {
    pub fn new(pool: PgPool) -> Self {
        Self::with_cap(pool, DEFAULT_ALERTS_PER_PERSON)
    }

    /// `cap` is how many active alerts one person may keep, enforced inside the insert.
    pub fn with_cap(pool: PgPool, cap: i64) -> Self {
        Self {
            pool,
            cap,
            platform: PLATFORM.to_owned(),
        }
    }

    async fn person_id(
        &self,
        connection: &mut PgConnection,
        person: &PersonRef,
    ) -> anyhow::Result<Option<i64>> {
        let found = sqlx::query_scalar(alerts_sql::RESOLVE_PERSON_ID)
            .bind(&self.platform)
            .bind(person.platform_user_id)
            .fetch_optional(connection)
            .await?;
        Ok(found)
    }

    async fn insert(
        &self,
        connection: &mut PgConnection,
        person_id: i64,
        alert: &NewAlert,
        first_check_at: DateTime<Utc>,
    ) -> anyhow::Result<Option<AlertRow>> {
        let (lp, price) = (alert.lp.as_ref(), alert.price.as_ref());
        let row = sqlx::query_as(alerts_sql::CREATE_WITHIN_CAP)
            .bind(person_id)
            .bind(alert.kind.as_str())
            .bind(&alert.chain)
            .bind(alert.address.as_deref().map(str::to_lowercase))
            .bind(alert.address_source.map(AddressSource::as_str))
            .bind(lp.map(|lp| lp.protocol.as_str()))
            .bind(lp.map(|lp| &lp.token_id))
            .bind(lp.map(|lp| lp.pool_ref.to_lowercase()))
            .bind(lp.map(|lp| &lp.token0_symbol))
            .bind(lp.map(|lp| &lp.token1_symbol))
            .bind(lp.map(|lp| lp.token0_decimals))
            .bind(lp.map(|lp| lp.token1_decimals))
            .bind(lp.map(|lp| lp.fee))
            .bind(alert.threshold)
            .bind(price.map(|price| &price.asset))
            .bind(price.map(|price| price.direction.as_str()))
            .bind(price.map(|price| price.level))
            .bind(alert.edge_percent)
            .bind(alert.notify_return)
            .bind(alert.language.as_str())
            .bind(alert.state.as_str())
            .bind(alert.last_value)
            .bind(first_check_at)
            .bind(self.cap)
            .fetch_optional(connection)
            .await?;
        Ok(row)
    }

    /// `None` for an owner with no account on the platform: nobody to message, so nothing worth
    /// reading.
    fn claimed(&self, row: ClaimedRow) -> Option<anyhow::Result<PositionAlert>> {
        let Some(platform_user_id) = row.platform_user_id else {
            tracing::warn!(alert_id = row.alert.id, "alerts.owner_unresolvable");
            return None;
        };
        let owner = PersonRef::new(&self.platform, platform_user_id);
        Some(row.alert.into_alert(owner))
    }
}

#[async_trait]
impl AlertStore for PostgresAlertStore {
    async fn create(
        &self,
        alert: &NewAlert,
        first_check_at: DateTime<Utc>,
    ) -> anyhow::Result<Result<PositionAlert, AlertRefusal>> {
        let mut tx = self.pool.begin().await?;
        // Not a path that may invent identities, as for scheduled tasks.
        let Some(person_id) = self.person_id(&mut tx, &alert.person).await? else {
            return Ok(Err(AlertRefusal::UnknownPerson));
        };
        let row = self
            .insert(&mut tx, person_id, alert, first_check_at)
            .await?;
        if let Some(row) = row {
            let stored = row.into_alert(alert.person.clone())?;
            tx.commit().await?;
            return Ok(Ok(stored));
        }
        let active: i64 = sqlx::query_scalar(alerts_sql::ACTIVE_COUNT)
            .bind(person_id)
            .fetch_one(&mut *tx)
            .await?;
        // The conflicting row is locked although nothing was written. Dropping the transaction would
        // release it a moment after this returns, and a sweep skips locked rows.
        tx.commit().await?;
        Ok(Err(if active >= self.cap {
            AlertRefusal::AtCap
        } else {
            AlertRefusal::Duplicate
        }))
    }

    async fn for_person(&self, person: &PersonRef) -> anyhow::Result<Vec<PositionAlert>> {
        let mut connection = self.pool.acquire().await?;
        let Some(person_id) = self.person_id(&mut connection, person).await? else {
            return Ok(Vec::new());
        };
        let rows: Vec<AlertRow> = sqlx::query_as(alerts_sql::FOR_PERSON)
            .bind(person_id)
            .fetch_all(&mut *connection)
            .await?;
        rows.into_iter()
            .map(|row| row.into_alert(person.clone()))
            .collect()
    }

    async fn delete(&self, person: &PersonRef, alert_id: i64) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let Some(person_id) = self.person_id(&mut tx, person).await? else {
            return Ok(false);
        };
        let deleted = sqlx::query(alerts_sql::DELETE_OWN)
            .bind(alert_id)
            .bind(person_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(deleted.rows_affected() > 0)
    }

    async fn claim_due(
        &self,
        now: DateTime<Utc>,
        limit: usize,
        interval_seconds: f64,
    ) -> anyhow::Result<Vec<PositionAlert>> {
        let mut tx = self.pool.begin().await?;
        let rows: Vec<ClaimedRow> = sqlx::query_as(alerts_sql::CLAIM_DUE)
            .bind(now)
            .bind(interval_seconds)
            .bind(bound(limit))
            .bind(&self.platform)
            .fetch_all(&mut *tx)
            .await?;
        // Before the commit: an alert that cannot be read must not count as checked.
        let alerts = rows
            .into_iter()
            .filter_map(|row| self.claimed(row))
            .collect::<anyhow::Result<_>>()?;
        tx.commit().await?;
        Ok(alerts)
    }

    async fn record(
        &self,
        alert_id: i64,
        update: &AlertUpdate,
        now: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        sqlx::query(alerts_sql::RECORD)
            .bind(update.state.as_str())
            .bind(update.state_since)
            .bind(update.pending_state.map(AlertState::as_str))
            .bind(update.pending_count)
            .bind(update.last_value)
            .bind(now)
            .bind(update.failed)
            .bind(update.fired)
            .bind(&update.disable_reason)
            .bind(alert_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn disable(
        &self,
        person: &PersonRef,
        reason: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let Some(person_id) = self.person_id(&mut tx, person).await? else {
            return Ok(0);
        };
        let stopped = sqlx::query(alerts_sql::DISABLE_FOR_PERSON)
            .bind(now)
            .bind(reason)
            .bind(person_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(stopped.rows_affected())
    }
}
