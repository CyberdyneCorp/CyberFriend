use std::collections::BTreeMap;

use anyhow::bail;
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use super::Shared;
use crate::{
    domain::identity::PersonRef,
    ports::accounts::{
        AccountCleanup, AccountStore, DiscordProfile, LinkCodeIssue, LinkCodeVerdict, LinkNotice,
        LinkOutcome, NewLink, ProvisioningLimits, RedeemedCode, Reservation, retry_at,
    },
};

/// Who consented, to which address, and to which version of the text.
type Consent = (PersonRef, Vec<u8>, i32);

/// Whose code it is, and until when.
type IssuedCode = (PersonRef, DateTime<Utc>);

/// `AccountStore` in memory for requests and codes, with the same limit rule as the SQL. It keeps
/// no links.
#[derive(Debug, Default)]
pub struct FakeAccountStore {
    /// Counted requests: who asked, and when.
    pub requests: Shared<BTreeMap<i64, (PersonRef, DateTime<Utc>)>>,
    pub consents: Shared<Vec<Consent>>,
    /// By digest.
    pub codes: Shared<BTreeMap<Vec<u8>, IssuedCode>>,
}

const NO_LINKS: &str = "this store keeps no links";

#[async_trait]
impl AccountStore for FakeAccountStore {
    async fn last_requests(
        &self,
        person: &PersonRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<Vec<DateTime<Utc>>> {
        let requests = self.requests.lock();
        let recent = requests
            .values()
            .filter(|(who, at)| who == person && *at > since);
        Ok(recent.map(|(_, at)| *at).collect())
    }

    async fn reserve(
        &self,
        person: &PersonRef,
        email_hmac: &[u8],
        consent_version: i32,
        now: DateTime<Utc>,
        limits: &ProvisioningLimits,
    ) -> anyhow::Result<Reservation> {
        let earlier = self.last_requests(person, now - limits.month).await?;
        let retry_at = retry_at(&earlier, now, limits);
        if retry_at.is_some() {
            return Ok(Reservation {
                request_id: None,
                retry_at,
            });
        }
        let consent = (person.clone(), email_hmac.to_vec(), consent_version);
        self.consents.lock().push(consent);
        let mut requests = self.requests.lock();
        let request_id = requests.len() as i64 + 1;
        requests.insert(request_id, (person.clone(), now));
        Ok(Reservation {
            request_id: Some(request_id),
            retry_at: None,
        })
    }

    async fn release(&self, request_id: i64) -> anyhow::Result<()> {
        self.requests.lock().remove(&request_id);
        Ok(())
    }

    async fn issue_link_code(
        &self,
        person: &PersonRef,
        code_sha256: &[u8],
        now: DateTime<Utc>,
        ttl: TimeDelta,
        _per_day: usize,
    ) -> anyhow::Result<LinkCodeIssue> {
        let consented = self.consents.lock().iter().any(|(who, ..)| who == person);
        let verdict = if consented {
            let mut codes = self.codes.lock();
            codes.insert(code_sha256.to_vec(), (person.clone(), now + ttl));
            LinkCodeVerdict::Issued
        } else {
            LinkCodeVerdict::NoConsent
        };
        Ok(LinkCodeIssue {
            verdict,
            retry_at: None,
        })
    }

    async fn redeem_link_code(
        &self,
        _code_sha256: &[u8],
        _now: DateTime<Utc>,
    ) -> anyhow::Result<Option<RedeemedCode>> {
        bail!(NO_LINKS)
    }

    async fn cleanup(
        &self,
        _now: DateTime<Utc>,
        _limits: &ProvisioningLimits,
    ) -> anyhow::Result<AccountCleanup> {
        bail!(NO_LINKS)
    }

    async fn link(&self, _new: &NewLink, _now: DateTime<Utc>) -> anyhow::Result<LinkOutcome> {
        bail!(NO_LINKS)
    }

    async fn code_holder(
        &self,
        _code_sha256: &[u8],
        _now: DateTime<Utc>,
    ) -> anyhow::Result<Option<DiscordProfile>> {
        bail!(NO_LINKS)
    }

    async fn linked_person(&self, _sub: &str) -> anyhow::Result<Option<PersonRef>> {
        bail!(NO_LINKS)
    }

    async fn linked_profile(&self, _sub: &str) -> anyhow::Result<Option<DiscordProfile>> {
        bail!(NO_LINKS)
    }

    async fn unlink(&self, _person: &PersonRef) -> anyhow::Result<bool> {
        bail!(NO_LINKS)
    }

    async fn unannounced_links(&self, _limit: usize) -> anyhow::Result<Vec<LinkNotice>> {
        bail!(NO_LINKS)
    }

    async fn mark_announced(
        &self,
        _notice: &LinkNotice,
        _now: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        bail!(NO_LINKS)
    }
}
