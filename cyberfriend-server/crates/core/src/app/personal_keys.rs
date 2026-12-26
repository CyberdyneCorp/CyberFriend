//! A person's own CyberWealth connected-app key: what one looks like, and what merely mentions one.
//!
//! CyberWealth answers `my_*` tools only for a key its user issued (`cwk_live_...`). It is taken in a
//! direct message, sent on that person's own calls and on nothing else, and never shown back beyond
//! its last four characters.
//!
//! Encryption is the store's job: the port takes and returns plaintext, and the adapter seals it
//! before it reaches a row.
use std::{
    collections::BTreeSet,
    sync::{Arc, LazyLock},
};

use async_trait::async_trait;
use regex::Regex;

use crate::{
    domain::identity::PersonRef,
    ports::privacy::HeldKey,
    pytext::{casefold, tail},
};

/// The federated server a connected-app key is for, and the key's kind.
pub const CYBERWEALTH: &str = "cyberwealth";

pub const KEY_MARKER: &str = "cwk_";

pub const SHOWN_CHARACTERS: usize = 4;

/// Runs of the characters a key is made of. A key is a whole run: as part of a longer one it would
/// not be the key the person was given.
static RUN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[A-Za-z0-9_-]+").expect("a constant pattern"));

/// CyberWealth's own shape: `cwk_<env>_<prefix10>_<secret43>`.
static KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\Acwk_(?:live|test|dev)_[0-9A-HJKMNP-TV-Z]{10}_[A-Za-z0-9_-]{43}\z")
        .expect("a constant pattern")
});

/// Whether `text` carries anything that looks like a CyberWealth key.
///
/// Deliberately wider than [`find_key`]: a key cut short or mistyped is still a secret, and a false
/// positive costs one message not archived and one warning.
pub fn mentions_key(text: &str) -> bool {
    casefold(text).contains(KEY_MARKER)
}

/// The one well-formed key in `text`, or `None` when there is none or more than one.
pub fn find_key(text: &str) -> Option<&str> {
    let found: BTreeSet<&str> = RUN
        .find_iter(text)
        .map(|run| run.as_str())
        .filter(|run| KEY.is_match(run))
        .collect();
    found.first().copied().filter(|_| found.len() == 1)
}

/// The part of a key that may be shown.
pub fn last_four(key: &str) -> &str {
    tail(key, SHOWN_CHARACTERS)
}

/// Keys at rest. The adapter encrypts; this port sees plaintext only in `save` and `key_for`, keyed
/// on the person's own platform identity.
#[async_trait]
pub trait PersonalKeyStore: Send + Sync {
    /// Stores (or replaces) the key. `None` when the person has opted out.
    async fn save(
        &self,
        person: &PersonRef,
        service: &str,
        key: &str,
    ) -> anyhow::Result<Option<HeldKey>>;

    async fn key_for(&self, person: &PersonRef, service: &str) -> anyhow::Result<Option<String>>;

    /// Whether the person holds a key for `service`: its last four characters and date, read
    /// without opening the ciphertext.
    async fn held(&self, person: &PersonRef, service: &str) -> anyhow::Result<Option<HeldKey>>;

    /// Deletes the person's key for `service`, or every key of theirs when `None`. Returns how many
    /// were held.
    async fn forget(&self, person: &PersonRef, service: Option<&str>) -> anyhow::Result<u64>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectResult {
    Connected,
    NotDirect,
    Malformed,
    /// Not stored: the person has opted out.
    Refused,
}

impl ConnectResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::NotDirect => "not_direct",
            Self::Malformed => "malformed",
            Self::Refused => "refused",
        }
    }
}

/// What became of a key somebody handed over. It carries the last four characters, never the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectOutcome {
    pub result: ConnectResult,
    /// Present exactly when connected.
    pub held: Option<HeldKey>,
}

impl ConnectOutcome {
    pub fn connected(held: HeldKey) -> Self {
        Self {
            result: ConnectResult::Connected,
            held: Some(held),
        }
    }

    /// Nothing was stored, and `result` says why.
    pub fn without_key(result: ConnectResult) -> Self {
        Self { result, held: None }
    }
}

/// Connects, looks up and forgets a person's keys.
///
/// Every lookup takes the person asking: composition hands `covers` and `bearer` to the federation
/// invoker, which passes the requester and never anything the model wrote.
#[derive(Clone)]
pub struct PersonalKeys {
    store: Arc<dyn PersonalKeyStore>,
}

impl PersonalKeys {
    pub fn new(store: Arc<dyn PersonalKeyStore>) -> Self {
        Self { store }
    }

    /// Stores the key in `text` for `person`, only when it came in a direct message.
    ///
    /// Neither the text nor the key is ever logged: the line names the person and the result.
    pub async fn connect(
        &self,
        person: &PersonRef,
        text: &str,
        direct: bool,
    ) -> anyhow::Result<ConnectOutcome> {
        if !direct {
            tracing::info!(%person, "personal_keys.refused_outside_direct");
            return Ok(ConnectOutcome::without_key(ConnectResult::NotDirect));
        }
        let Some(key) = find_key(text) else {
            return Ok(ConnectOutcome::without_key(ConnectResult::Malformed));
        };
        let Some(held) = self.store.save(person, CYBERWEALTH, key).await? else {
            return Ok(ConnectOutcome::without_key(ConnectResult::Refused));
        };
        tracing::info!(%person, service = CYBERWEALTH, "personal_keys.connected");
        Ok(ConnectOutcome::connected(held))
    }

    /// Whether `server`'s personal tools are called with the person's own key.
    pub fn covers(&self, server: &str) -> bool {
        server == CYBERWEALTH
    }

    /// The person's own key for `server`.
    pub async fn bearer(&self, person: &PersonRef, server: &str) -> anyhow::Result<Option<String>> {
        if !self.covers(server) {
            return Ok(None);
        }
        self.store.key_for(person, server).await
    }

    /// The person's CyberWealth key as it may be shown. The key itself is never read for this.
    pub async fn held(&self, person: &PersonRef) -> anyhow::Result<Option<HeldKey>> {
        self.store.held(person, CYBERWEALTH).await
    }

    /// Deletes the person's key for `service`, or all of them when `None`.
    pub async fn forget(&self, person: &PersonRef, service: Option<&str>) -> anyhow::Result<u64> {
        let removed = self.store.forget(person, service).await?;
        if removed > 0 {
            tracing::info!(%person, service, removed, "personal_keys.forgotten");
        }
        Ok(removed)
    }
}
