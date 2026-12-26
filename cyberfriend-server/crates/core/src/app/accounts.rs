//! Asking for a CyberdyneAuth account, with consent to exact values.
//!
//! [`AccountService`] is the policy a person meets at `/account`:
//!
//! - **Exact values, then consent.** `draft` shows what would be sent: the email fact (or one the
//!   person types, which is not saved as a fact), a name that passes [`account_name`], and the answer
//!   language. `confirm` sends exactly that through [`ProvisioningRequest`], which has no field for
//!   anything else.
//! - **Limited per person,** counted in the store under a lock before the provider is called. Over
//!   the limit nothing is sent and the person is told when to come back. A request the provider
//!   refuses is uncounted.
//! - **One reply for every accepted outcome.** The provider answers 202 whether the account was
//!   created, already existed or was throttled, so [`ProvisioningResult::Requested`] is all there is
//!   to say.
//! - **The email is never stored.** Only [`email_hmac`] reaches the store; a plain hash of an address
//!   can be reversed by trying likely addresses, an HMAC cannot without the key.
//! - **Link codes are proof, not identity.** `link_code` issues a fresh single-use code valid for 15
//!   minutes and ends the earlier ones. Only its sha256 is stored.
//! - **A link is made by proof.** [`AccountLinking`] (the admin process, after a verified sign-in in
//!   the browser that followed the link) links only when the signed-in, verified email has the
//!   consented HMAC. [`LinkAnnouncements`] (the bot) then tells the person, and
//!   [`AccountService::unlink`] undoes it.
use std::sync::{Arc, LazyLock};

use anyhow::Context;
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Utc};
use hmac::{Hmac, Mac};
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};

use super::{
    clock::{Clock, system_clock},
    language::Language,
};
use crate::{
    domain::identity::{Channels, PersonRef, Viewer},
    ports::{
        accounts::{
            AccountCleanup, AccountProvisioner, AccountStore, DiscordProfile, LinkCodeVerdict,
            LinkNotice, LinkOutcome, NewLink, ProvisioningFailed, ProvisioningLimits,
            ProvisioningRequest, retry_at,
        },
        facts::{FactKind, FactStore, normalise_fact},
        privacy::ERASED_NAME,
    },
    pyregex::Pattern,
    pytext,
};

/// Bumped whenever the consent text changes what it tells people.
pub const CONSENT_VERSION: i32 = 1;

pub const LINK_CODE_TTL: TimeDelta = TimeDelta::minutes(15);
pub const LINK_CODES_PER_DAY: usize = 5;
const LINK_CODE_BYTES: usize = 32;
pub const LINK_PATH: &str = "/link";
pub const USER_AREA_PATH: &str = "/#/me";

/// HMAC-SHA256 of the lowercased address: the only form an email is stored in.
pub fn email_hmac(key: &[u8], email: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("a key of any length");
    mac.update(pytext::strip(email).to_lowercase().as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// What is stored of a link code: its sha256.
pub fn code_digest(code: &str) -> Vec<u8> {
    Sha256::digest(code.as_bytes()).to_vec()
}

fn random_code() -> String {
    let mut bytes = [0; LINK_CODE_BYTES];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// `candidate` as a name the identity provider will take, or `None`.
///
/// It must pass the full-name fact check and must not look like a domain, so no link can be sent or
/// shown as a name.
pub fn account_name(candidate: &str) -> Option<String> {
    // A dot between two letters or digits followed by two or more letters: `www.evil.com`,
    // `evil.co`. Initials such as "J.R.R. Tolkien" have one letter after each dot.
    static DOMAIN_LIKE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[^\W_]\.[^\W\d_]{2,}"));
    let name = normalise_fact(FactKind::FullName, candidate).ok()?;
    (!DOMAIN_LIKE.is_match(&name)).then_some(name)
}

/// `a***@example.com`: enough for the owner to recognise, not to read off.
pub fn mask_email(email: &str) -> String {
    match pytext::strip(email).rsplit_once('@') {
        Some((local, domain)) if !local.is_empty() => {
            format!("{}***@{domain}", pytext::head(local, 1))
        }
        _ => "***".into(),
    }
}

/// The locale sent with the request; English for everything but Portuguese.
pub fn locale_for(language: Language) -> &'static str {
    match language {
        Language::Portuguese => "pt-BR",
        Language::English | Language::Unknown => "en",
    }
}

/// What would be sent, shown to the person before they confirm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsentDraft {
    pub name: Option<String>,
    pub email: Option<String>,
    pub language: Language,
}

impl ConsentDraft {
    pub fn locale(&self) -> &'static str {
        locale_for(self.language)
    }

    /// `None` without an email to request an account for.
    pub fn request(&self) -> Option<ProvisioningRequest> {
        Some(ProvisioningRequest {
            email: self.email.clone()?,
            name: self.name.clone(),
            locale: Some(self.locale().to_owned()),
        })
    }

    /// The draft with an address the person typed, or `None` if it is not one.
    pub fn with_email(&self, typed: &str) -> Option<Self> {
        Some(Self {
            email: Some(normalise_fact(FactKind::Email, typed).ok()?),
            ..self.clone()
        })
    }
}

fn log_refusal(refused: &ProvisioningFailed) {
    let reason = match refused {
        ProvisioningFailed::InvalidName(_) => {
            // The rules of `account_name` and of the provider drifted apart: an operator must act on
            // it, where a 429 or an outage passes.
            tracing::warn!("accounts.provisioning_name_rejected");
            return;
        }
        ProvisioningFailed::RateLimited(_) => "ProvisioningRateLimited",
        ProvisioningFailed::Unavailable(_) => "ProvisioningUnavailable",
    };
    tracing::info!(reason, "accounts.provisioning_refused");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProvisioningResult {
    /// Accepted by the provider, whatever it did with it.
    Requested,
    /// Over the person's own limit; nothing was sent.
    Limited { retry_at: Option<DateTime<Utc>> },
    /// The provider did not accept it; nothing was counted.
    TryLater,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkCode {
    pub verdict: LinkCodeVerdict,
    pub url: Option<String>,
    pub retry_at: Option<DateTime<Utc>>,
}

/// Consent, provisioning and link codes for one deployment.
pub struct AccountService {
    store: Arc<dyn AccountStore>,
    provisioner: Arc<dyn AccountProvisioner>,
    facts: Arc<dyn FactStore>,
    email_key: Vec<u8>,
    link_base_url: String,
    limits: ProvisioningLimits,
    clock: Clock,
    new_code: Box<dyn Fn() -> String + Send + Sync>,
}

impl AccountService {
    pub fn new(
        store: Arc<dyn AccountStore>,
        provisioner: Arc<dyn AccountProvisioner>,
        facts: Arc<dyn FactStore>,
        email_key: &[u8],
        link_base_url: &str,
    ) -> Self {
        Self {
            store,
            provisioner,
            facts,
            email_key: email_key.to_vec(),
            link_base_url: link_base_url.trim_end_matches('/').to_owned(),
            limits: ProvisioningLimits::default(),
            clock: system_clock(),
            new_code: Box::new(random_code),
        }
    }

    pub fn with_limits(mut self, limits: ProvisioningLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// Replaces the random codes, for a test that has to know them.
    pub fn with_codes(mut self, new_code: impl Fn() -> String + Send + Sync + 'static) -> Self {
        self.new_code = Box::new(new_code);
        self
    }

    /// Where a linked person sees their data on the web.
    pub fn user_area_url(&self) -> String {
        format!("{}{USER_AREA_PATH}", self.link_base_url)
    }

    /// When they may ask again, or `None` if they may now.
    ///
    /// Advisory: the limit that holds is the one `confirm` checks under a lock.
    pub async fn next_allowed(&self, person: &PersonRef) -> anyhow::Result<Option<DateTime<Utc>>> {
        let now = (self.clock)();
        let since = now - self.limits.month;
        let earlier = self.store.last_requests(person, since).await?;
        Ok(retry_at(&earlier, now, &self.limits))
    }

    /// The name is the first of the full name, the preferred name and the display name that passes
    /// [`account_name`]; none of them sends no name.
    pub async fn draft(
        &self,
        person: &PersonRef,
        display_name: &str,
        language: Language,
    ) -> anyhow::Result<ConsentDraft> {
        let viewer = Viewer {
            person: person.clone(),
            visible_channels: Channels::new(),
        };
        let facts = self.facts.facts_of(&viewer).await?;
        let candidates = [
            facts.get(FactKind::FullName),
            facts.get(FactKind::PreferredName),
            Some(display_name),
        ];
        Ok(ConsentDraft {
            name: candidates.into_iter().flatten().find_map(account_name),
            email: facts.get(FactKind::Email).map(str::to_owned),
            language,
        })
    }

    /// Sends the draft. An error when it has no email, or when the store fails.
    pub async fn confirm(
        &self,
        person: &PersonRef,
        draft: &ConsentDraft,
    ) -> anyhow::Result<ProvisioningResult> {
        let request = draft
            .request()
            .context("no email to request an account for")?;
        let hmac = email_hmac(&self.email_key, &request.email);
        let now = (self.clock)();
        let store = &self.store;
        let reservation = store
            .reserve(person, &hmac, CONSENT_VERSION, now, &self.limits)
            .await?;
        let Some(request_id) = reservation.request_id else {
            let retry_at = reservation.retry_at;
            return Ok(ProvisioningResult::Limited { retry_at });
        };
        if let Err(refused) = self.provisioner.request_account(&request).await {
            // Uncounted whatever went wrong: the person did not get a request.
            store.release(request_id).await?;
            log_refusal(&refused);
            return Ok(ProvisioningResult::TryLater);
        }
        tracing::info!("accounts.provisioning_requested");
        Ok(ProvisioningResult::Requested)
    }

    pub async fn link_code(&self, person: &PersonRef) -> anyhow::Result<LinkCode> {
        let code = (self.new_code)();
        let (digest, now) = (code_digest(&code), (self.clock)());
        let issued = self
            .store
            .issue_link_code(person, &digest, now, LINK_CODE_TTL, LINK_CODES_PER_DAY)
            .await?;
        let is_issued = issued.verdict == LinkCodeVerdict::Issued;
        Ok(LinkCode {
            verdict: issued.verdict,
            url: is_issued.then(|| format!("{}{LINK_PATH}?code={code}", self.link_base_url)),
            retry_at: issued.retry_at.filter(|_| !is_issued),
        })
    }

    /// [Unlink]: the person's web account stops reaching their data at once.
    pub async fn unlink(&self, person: &PersonRef) -> anyhow::Result<bool> {
        let done = self.store.unlink(person).await?;
        tracing::info!(done, "accounts.unlinked");
        Ok(done)
    }
}

/// Links a signed-in CyberdyneAuth subject to the person whose code it was.
///
/// For the admin process. The caller has verified the sign-in (state, the browser binding, the id
/// token and its nonce, `userinfo.sub` equal to the token subjects) and that the email is verified;
/// this checks the rest against the code, in one transaction in the store.
pub struct AccountLinking {
    store: Arc<dyn AccountStore>,
    email_key: Vec<u8>,
    clock: Clock,
}

impl AccountLinking {
    pub fn new(store: Arc<dyn AccountStore>, email_key: &[u8]) -> Self {
        Self {
            store,
            email_key: email_key.to_vec(),
            clock: system_clock(),
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub async fn link(
        &self,
        code_sha256: &[u8],
        email: &str,
        issuer: &str,
        sub: &str,
    ) -> anyhow::Result<LinkOutcome> {
        let new = NewLink {
            code_sha256: code_sha256.to_vec(),
            email_hmac: email_hmac(&self.email_key, email),
            issuer: issuer.to_owned(),
            sub: sub.to_owned(),
            email_hint: mask_email(email),
        };
        let outcome = self.store.link(&new, (self.clock)()).await?;
        tracing::info!(outcome = outcome.as_str(), "accounts.link");
        Ok(outcome)
    }

    /// Whose live code this is, for `/link` to name before signing in.
    pub async fn holder(&self, code_sha256: &[u8]) -> anyhow::Result<Option<DiscordProfile>> {
        self.store.code_holder(code_sha256, (self.clock)()).await
    }

    /// The person a signed-in subject is linked to; `None` if it is not.
    pub async fn person_for(&self, sub: &str) -> anyhow::Result<Option<PersonRef>> {
        self.store.linked_person(sub).await
    }

    /// `person_for`, with the name `/me` shows, so a wrong link is visible.
    pub async fn profile_for(&self, sub: &str) -> anyhow::Result<Option<DiscordProfile>> {
        self.store.linked_profile(sub).await
    }

    /// Unlinks from the web: the same as [Unlink] in the DM.
    pub async fn unlink(&self, person: &PersonRef) -> anyhow::Result<bool> {
        let done = self.store.unlink(person).await?;
        tracing::info!(done, via = "web", "accounts.unlinked");
        Ok(done)
    }
}

/// "Leo (Discord user 7)", or "Discord user 7" while the name is a placeholder.
///
/// A person row's name starts as the platform id and is replaced by a real one when one is known; the
/// id is always shown, since a name can be copied.
pub fn discord_label(profile: &DiscordProfile) -> String {
    let id = profile.person.platform_user_id.to_string();
    let name = pytext::strip(&profile.display_name);
    if name.is_empty() || name == id || name == ERASED_NAME {
        format!("Discord user {id}")
    } else {
        format!("{name} (Discord user {id})")
    }
}

pub const LINK_NOTICE_BATCH: usize = 20;

/// Tells the person about a link.
#[async_trait]
pub trait LinkAnnouncer: Send + Sync {
    /// True when there is nothing more to do (sent, or the DM is closed for good); false to try again
    /// on the next pass.
    async fn tell(&self, notice: &LinkNotice) -> anyhow::Result<bool>;
}

/// The bot's half of a link: "Linked to a***@domain, not you? [Unlink]".
pub struct LinkAnnouncements {
    store: Arc<dyn AccountStore>,
    clock: Clock,
}

impl LinkAnnouncements {
    pub fn new(store: Arc<dyn AccountStore>) -> Self {
        Self {
            store,
            clock: system_clock(),
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// Tells everyone linked since the last pass. Returns how many were done.
    pub async fn announce(&self, announcer: &dyn LinkAnnouncer) -> anyhow::Result<usize> {
        let mut done = 0;
        for notice in self.store.unannounced_links(LINK_NOTICE_BATCH).await? {
            // One that cannot be told now must not keep the rest waiting.
            let told = announcer.tell(&notice).await.unwrap_or_else(|error| {
                tracing::warn!(person = %notice.person, ?error, "accounts.link_notice_failed");
                false
            });
            if told {
                self.store.mark_announced(&notice, (self.clock)()).await?;
                done += 1;
            }
        }
        Ok(done)
    }
}

/// Deletes requests past the 30 days they count for, and old link codes.
pub struct AccountRecordsRetention {
    store: Arc<dyn AccountStore>,
    limits: ProvisioningLimits,
}

impl AccountRecordsRetention {
    pub fn new(store: Arc<dyn AccountStore>, limits: ProvisioningLimits) -> Self {
        Self { store, limits }
    }

    pub async fn sweep(&self, now: DateTime<Utc>) -> anyhow::Result<AccountCleanup> {
        let cleaned = self.store.cleanup(now, &self.limits).await?;
        let AccountCleanup { requests, codes } = cleaned;
        if requests > 0 || codes > 0 {
            tracing::info!(requests, codes, "accounts.cleanup");
        }
        Ok(cleaned)
    }
}
