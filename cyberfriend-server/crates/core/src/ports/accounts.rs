//! Requesting a CyberdyneAuth account for a person, and the records it leaves.
//!
//! - [`AccountProvisioner`] is the only way anything reaches the identity provider.
//!   [`ProvisioningRequest`] holds exactly `email`, `name` and `locale`, so no other fact (a phone,
//!   an address, a wallet) can be passed along by accident. The provider always answers 202 with no
//!   account id and no "exists" flag, so `request_account` returns nothing: there is nothing to
//!   learn from it, and so nothing to leak.
//! - [`AccountStore`] keeps consent, the requests counted against the per-person limits, the
//!   single-use link codes, and the link from a CyberdyneAuth subject to a person. Emails only ever
//!   arrive here as `email_hmac`, or masked as `email_hint`; there is no parameter an address could
//!   be stored through.
use std::fmt;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use crate::domain::identity::PersonRef;

/// Everything that is ever sent to the provider, and nothing else.
#[derive(Clone, PartialEq, Eq)]
pub struct ProvisioningRequest {
    pub email: String,
    pub name: Option<String>,
    pub locale: Option<String>,
}

/// Names no value, so that a request in a log line does not write somebody's email there.
impl fmt::Debug for ProvisioningRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProvisioningRequest")
            .finish_non_exhaustive()
    }
}

/// The provider did not accept the request. Nothing is counted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProvisioningFailed {
    /// The provider's per-client limit (429).
    #[error("{0}")]
    RateLimited(String),
    /// Any other answer than 202, or no answer.
    #[error("{0}")]
    Unavailable(String),
    /// The provider refused the name (422).
    ///
    /// `account_name` applies the provider's rule before anything is shown, so this means the two
    /// rules have drifted apart: an operator's problem, and retrying cannot fix it.
    #[error("{0}")]
    InvalidName(String),
}

#[async_trait]
pub trait AccountProvisioner: Send + Sync {
    /// Asks the provider to create (or re-invite) an account for the email.
    ///
    /// Succeeds on 202 whatever happened there: created, already existed, or silently throttled.
    async fn request_account(
        &self,
        request: &ProvisioningRequest,
    ) -> Result<(), ProvisioningFailed>;
}

/// How many requests one person may make, per rolling window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProvisioningLimits {
    pub per_day: usize,
    pub per_month: usize,
    pub day: TimeDelta,
    pub month: TimeDelta,
}

impl Default for ProvisioningLimits {
    fn default() -> Self {
        Self {
            per_day: 1,
            per_month: 3,
            day: TimeDelta::hours(24),
            month: TimeDelta::days(30),
        }
    }
}

/// When the next request is allowed, or `None` if it is allowed now.
///
/// `earlier` is the person's requests within the last `limits.month`. A request is allowed when
/// fewer than `per_day` fall in the last day and fewer than `per_month` in the last month;
/// otherwise the answer is when enough of them age out of both windows.
pub fn retry_at(
    earlier: &[DateTime<Utc>],
    now: DateTime<Utc>,
    limits: &ProvisioningLimits,
) -> Option<DateTime<Utc>> {
    let mut times = earlier.to_vec();
    times.sort_unstable();
    let frees_at = |window: TimeDelta, allowed: usize| {
        let first = times.partition_point(|at| *at <= now - window);
        let counted = &times[first..];
        let blocking = counted.len().checked_sub(allowed)?;
        // With nothing allowed there is no request whose ageing out would help.
        counted.get(blocking).map(|at| *at + window)
    };
    frees_at(limits.day, limits.per_day).max(frees_at(limits.month, limits.per_month))
}

/// A request counted before the provider is called, or when to come back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub request_id: Option<i64>,
    pub retry_at: Option<DateTime<Utc>>,
}

impl Reservation {
    pub fn granted(&self) -> bool {
        self.request_id.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinkCodeVerdict {
    Issued,
    /// Nothing to link to: the person never confirmed an account request.
    NoConsent,
    Limited,
}

impl LinkCodeVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Issued => "issued",
            Self::NoConsent => "no_consent",
            Self::Limited => "limited",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkCodeIssue {
    pub verdict: LinkCodeVerdict,
    pub retry_at: Option<DateTime<Utc>>,
}

/// Whose code it was, and which consented email it may be linked to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedeemedCode {
    pub person_id: i64,
    pub email_hmac: Vec<u8>,
}

/// What redeeming a link code after sign-in came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinkOutcome {
    Linked,
    /// Unknown, used, expired or superseded.
    BadCode,
    /// The verified email is not the one the person consented with.
    OtherEmail,
    /// This CyberdyneAuth account is already linked to another person.
    SubjectTaken,
}

impl LinkOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Linked => "linked",
            Self::BadCode => "bad_code",
            Self::OtherEmail => "other_email",
            Self::SubjectTaken => "subject_taken",
        }
    }
}

/// A link to make, once the sign-in that proves it has been verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewLink {
    pub code_sha256: Vec<u8>,
    /// Of the signed-in, verified email: compared with the code's.
    pub email_hmac: Vec<u8>,
    pub issuer: String,
    pub sub: String,
    /// The masked address the bot names when it announces the link.
    pub email_hint: String,
}

/// A link made that the person has not been told about yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkNotice {
    pub person: PersonRef,
    pub sub: String,
    pub email_hint: String,
}

/// Which Discord account a code or a link belongs to, as the web names it.
///
/// `/link` names it before anyone signs in, so whoever follows a link sees which Discord account
/// they are about to link to; `/me` names it after, so an account linked to the wrong person can
/// tell and unlink.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscordProfile {
    pub person: PersonRef,
    pub display_name: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccountCleanup {
    pub requests: u64,
    pub codes: u64,
}

#[async_trait]
pub trait AccountStore: Send + Sync {
    /// When this person's counted requests were made, from `since` on.
    async fn last_requests(
        &self,
        person: &PersonRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<Vec<DateTime<Utc>>>;

    /// Records consent and counts a request, if the limits allow one now.
    ///
    /// Decided under a lock on the person, so two presses cannot both pass. Over a limit nothing is
    /// written, and the reservation says when to come back.
    async fn reserve(
        &self,
        person: &PersonRef,
        email_hmac: &[u8],
        consent_version: i32,
        now: DateTime<Utc>,
        limits: &ProvisioningLimits,
    ) -> anyhow::Result<Reservation>;

    /// Uncounts a request the provider did not accept.
    async fn release(&self, request_id: i64) -> anyhow::Result<()>;

    /// Stores a new code for the person's latest consented email.
    ///
    /// Every earlier unused code of theirs stops working. At most `per_day` codes in any 24 hours.
    async fn issue_link_code(
        &self,
        person: &PersonRef,
        code_sha256: &[u8],
        now: DateTime<Utc>,
        ttl: TimeDelta,
        per_day: usize,
    ) -> anyhow::Result<LinkCodeIssue>;

    /// Uses a code once. `None` if unknown, used, expired or superseded.
    async fn redeem_link_code(
        &self,
        code_sha256: &[u8],
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<RedeemedCode>>;

    /// Deletes requests that no longer count and codes past their day.
    async fn cleanup(
        &self,
        now: DateTime<Utc>,
        limits: &ProvisioningLimits,
    ) -> anyhow::Result<AccountCleanup>;

    /// Redeems the code and links its person to `new.sub`, in one transaction.
    ///
    /// Only an unused, unexpired code whose consented email HMAC equals `new.email_hmac` links, and
    /// only a subject not linked to somebody else. A person already linked to another subject is
    /// relinked, and that subject's user sessions end. The code is used only when the link is made.
    async fn link(&self, new: &NewLink, now: DateTime<Utc>) -> anyhow::Result<LinkOutcome>;

    /// Whose live code this is, without using it. `None` if it would not link.
    async fn code_holder(
        &self,
        code_sha256: &[u8],
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<DiscordProfile>>;

    /// Whom this CyberdyneAuth subject is linked to.
    async fn linked_person(&self, sub: &str) -> anyhow::Result<Option<PersonRef>>;

    /// `linked_person`, with the name the web shows for it.
    async fn linked_profile(&self, sub: &str) -> anyhow::Result<Option<DiscordProfile>>;

    /// Removes the person's link and ends its user sessions. `false` if none.
    async fn unlink(&self, person: &PersonRef) -> anyhow::Result<bool>;

    /// Links the person has not been told about yet, oldest first.
    async fn unannounced_links(&self, limit: usize) -> anyhow::Result<Vec<LinkNotice>>;

    /// Records that the person was told, if the link is still that one.
    async fn mark_announced(&self, notice: &LinkNotice, now: DateTime<Utc>) -> anyhow::Result<()>;
}
