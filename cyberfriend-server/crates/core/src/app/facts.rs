//! Personal facts: setting them, and deciding where they may be shown.
//!
//! The store decides whose facts are read. This module decides two things the store cannot:
//!
//! - **Who a fact is about.** Every write takes the asker's [`Viewer`] and writes to that viewer's
//!   person. There is no argument naming anyone else, so "João's email is ..." has nowhere to go but
//!   the asker's own record, and the intent layer refuses it before it gets here.
//! - **Where a fact may appear.** A preferred name was chosen to be addressed by and may be used
//!   anywhere. An email address is shown only in a direct message, and only to its owner.
//!   [`visible_facts`] applies that rule once, so a channel reply cannot show an email by a caller
//!   forgetting to filter, nor confirm that one exists.
//!
//! Facts are DATA. Nothing here renders them into a prompt.
use std::sync::Arc;

use crate::{
    domain::identity::Viewer,
    ports::{
        facts::{
            FactKind, FactRejection, FactStore, InvalidFact, MAX_WALLETS_PER_KIND, PersonalFact,
            PersonalFacts,
        },
        memory::ConversationLocation,
    },
};

/// Only ever shown where the one reader is the owner: every way of reaching a person, every address
/// that ties them to money, and where they live and when they were born.
///
/// A wallet is public on its chain; what is private is that it is *theirs*. A home address and a
/// birth date are the two facts most used to impersonate somebody.
pub const DIRECT_ONLY_KINDS: [FactKind; 6] = [
    FactKind::Email,
    FactKind::Phone,
    FactKind::EthWallet,
    FactKind::BtcWallet,
    FactKind::HomeAddress,
    FactKind::BirthDate,
];

/// What happened to one attempt to set a fact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FactResult {
    /// The normalised fact: what the confirmation should repeat back, so the person sees exactly what
    /// was kept rather than what they typed.
    Stored(PersonalFact),
    Rejected(InvalidFact),
    /// Opted out: the database dropped the row. Not an error, and not confirmed back as stored.
    NotStored(FactKind),
}

/// The facts that may be shown at `location`, which is where the owner asked.
///
/// The result carries no marker of what was dropped: "not shown here" and "not stored" must be
/// indistinguishable in a channel.
pub fn visible_facts(mut facts: PersonalFacts, location: &ConversationLocation) -> PersonalFacts {
    if !location.direct {
        let is_shown = |kind: FactKind| !DIRECT_ONLY_KINDS.contains(&kind);
        facts.facts.retain(|stored| is_shown(stored.fact.kind()));
    }
    facts
}

/// Sets, shows and deletes the asker's own facts. A value is never logged: it may be an email
/// address.
pub struct PersonalFactsService {
    store: Arc<dyn FactStore>,
}

impl PersonalFactsService {
    pub fn new(store: Arc<dyn FactStore>) -> Self {
        Self { store }
    }

    /// Validates and stores one of the asker's own facts.
    pub async fn remember(
        &self,
        asker: &Viewer,
        kind: FactKind,
        value: &str,
    ) -> anyhow::Result<FactResult> {
        let person = &asker.person;
        let fact = match self.accepted(asker, kind, value).await? {
            Ok(fact) => fact,
            Err(refused) => {
                let (kind, reason) = (refused.kind.as_str(), refused.reason.as_str());
                tracing::info!(%person, kind, reason, "facts.rejected");
                return Ok(FactResult::Rejected(refused));
            }
        };
        let kind = fact.kind();
        if self.store.set_fact(person, &fact).await? {
            tracing::info!(%person, kind = kind.as_str(), "facts.set");
            Ok(FactResult::Stored(fact))
        } else {
            tracing::info!(%person, kind = kind.as_str(), "facts.not_stored");
            Ok(FactResult::NotStored(kind))
        }
    }

    async fn accepted(
        &self,
        asker: &Viewer,
        kind: FactKind,
        value: &str,
    ) -> anyhow::Result<Result<PersonalFact, InvalidFact>> {
        let fact = match PersonalFact::new(kind, value) {
            Ok(fact) => fact,
            Err(refused) => return Ok(Err(refused)),
        };
        if self.is_at_cap(asker, &fact).await? {
            let reason = FactRejection::TooMany;
            return Ok(Err(InvalidFact { kind, reason }));
        }
        Ok(Ok(fact))
    }

    /// Whether a new wallet would exceed the cap. Saving one already held is never refused: it is
    /// idempotent.
    async fn is_at_cap(&self, asker: &Viewer, fact: &PersonalFact) -> anyhow::Result<bool> {
        if !fact.kind().is_multi_valued() {
            return Ok(false);
        }
        let held = self.store.facts_of(asker).await?.values(fact.kind());
        let is_held = held.iter().any(|value| value == fact.value());
        Ok(!is_held && held.len() >= MAX_WALLETS_PER_KIND)
    }

    /// The asker's own facts, as they may be shown where they asked.
    pub async fn facts_for(
        &self,
        asker: &Viewer,
        location: &ConversationLocation,
    ) -> anyhow::Result<PersonalFacts> {
        Ok(visible_facts(self.store.facts_of(asker).await?, location))
    }

    /// Forgets one kind, or with `value` one wallet of it.
    ///
    /// `value` is normalised first, so "0xABC..." forgets the "0xabc..." that was stored. One that is
    /// not valid for its kind forgets nothing: there is no stored row it could be.
    pub async fn forget(
        &self,
        asker: &Viewer,
        kind: FactKind,
        value: Option<&str>,
    ) -> anyhow::Result<bool> {
        let fact = match value
            .map(|value| PersonalFact::new(kind, value))
            .transpose()
        {
            Ok(fact) => fact,
            Err(InvalidFact { .. }) => return Ok(false),
        };
        let person = &asker.person;
        let stored_form = fact.as_ref().map(PersonalFact::value);
        let existed = self.store.forget_fact(person, kind, stored_form).await?;
        let (kind, one_value) = (kind.as_str(), value.is_some());
        tracing::info!(%person, kind, one_value, existed, "facts.forgotten");
        Ok(existed)
    }

    pub async fn forget_all(&self, asker: &Viewer) -> anyhow::Result<u64> {
        let person = &asker.person;
        let count = self.store.forget_all_facts(person).await?;
        tracing::info!(%person, count, "facts.forgotten_all");
        Ok(count)
    }
}
