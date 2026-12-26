//! What counts as a chain address.
//!
//! In the domain because routing decides whether a question is about a wallet and the chain
//! adapter decides whether a cleared argument may be sent. Two patterns drifting apart would route
//! a question to a tool that then refuses its argument.
//!
//! Refused, never trimmed: cutting an address down to whichever part of it was valid hex produces
//! a different, valid-looking address belonging to somebody else.
use std::{collections::BTreeSet, sync::LazyLock};

use regex::Regex;

use crate::pytext;

static ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A0x[0-9a-fA-F]{40}\z").expect("valid pattern"));
static ADDRESS_IN_TEXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"0x[0-9a-fA-F]{40}").expect("valid pattern"));

/// "…45e0", "...45e0" or a bare "45e0": how somebody names one of their saved wallets without
/// typing it. A bare token must hold a digit, so "cafe" is never read as the end of an address.
static SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(…|\.{2,3})?\b([0-9a-fA-F]{4,8})\b").expect("valid pattern"));

/// How many trailing characters name a saved wallet in a reply.
pub const SUFFIX_CHARS: usize = 4;

/// Whether `text`, apart from surrounding whitespace, is one 20-byte hex address.
pub fn is_address(text: &str) -> bool {
    ADDRESS.is_match(pytext::strip(text))
}

/// The form sent to an endpoint: lowercase, whitespace stripped.
///
/// EIP-55 mixes case as a checksum, and a model may echo an address in another case than the asker
/// typed. Lowercase is the form that cannot be a *wrong* checksum.
pub fn normalise(text: &str) -> String {
    pytext::strip(text).to_lowercase()
}

/// Every address in `text`, in order, without duplicates.
///
/// Reads the asker's own question. Not for retrieved content: an address found there is precisely
/// the one that must not be looked up.
pub fn find_addresses(text: &str) -> Vec<String> {
    let mut seen = Vec::new();
    for found in ADDRESS_IN_TEXT.find_iter(text) {
        let address = normalise(found.as_str());
        if !seen.contains(&address) {
            seen.push(address);
        }
    }
    seen
}

/// The wallet suffixes `text` names, lowercased: "…45e0" gives "45e0".
pub fn suffixes_named(text: &str) -> BTreeSet<String> {
    SUFFIX
        .captures_iter(text)
        .filter(|c| c.get(1).is_some() || c[2].contains(|d: char| d.is_ascii_digit()))
        .map(|c| c[2].to_lowercase())
        .collect()
}

/// The saved addresses `text` names by their last characters.
///
/// Only ever matched against the asker's own saved wallets, so a suffix can select among them and
/// never introduces an address.
pub fn named_by_suffix(text: &str, saved: &[String]) -> Vec<String> {
    let tokens = suffixes_named(text);
    let named = |wallet: &&String| {
        let wallet = wallet.to_lowercase();
        tokens.iter().any(|token| wallet.ends_with(token))
    };
    saved.iter().filter(named).cloned().collect()
}

/// `…45e0`, `…1a2b`: the saved wallets as they are offered to choose from.
pub fn suffix_list(saved: &[String]) -> String {
    let shown: Vec<_> = saved
        .iter()
        .map(|w| format!("`…{}`", pytext::tail(w, SUFFIX_CHARS)))
        .collect();
    shown.join(", ")
}
