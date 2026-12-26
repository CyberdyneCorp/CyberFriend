//! Finding the external documents a message linked to.
//!
//! [`links_from_message`] takes a [`Message`], not a string. That is the control, not a
//! convenience: a URL becomes fetchable because a person posted it in a channel we index, and for
//! no other reason. Document text and tool results are strings and have no way to reach it.
//!
//! Imperative text is not a trigger either: the sentence around a link is never consulted.
use std::{collections::HashSet, sync::LazyLock};

use regex::Regex;

use super::policy::{DocumentPolicy, ExternalSource};
use crate::domain::messages::Message;

/// Deliberately narrow: http(s) only, and stopping at the characters that commonly follow a URL in
/// prose.
static URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s\x1c-\x1f<>"'\])}]+"#).expect("valid pattern"));

const TRAILING: &[char] = &[
    '.', ',', ';', ':', '!', '?', '\'', '"', '“', '”', '’', ')', ']', '}',
];

/// A link we are configured to follow, and the message that carried it.
#[derive(Clone, Debug, PartialEq)]
pub struct ExternalLink<'a> {
    pub url: String,
    pub source: &'a ExternalSource,
    pub message: &'a Message,
}

impl ExternalLink<'_> {
    pub fn channel_id(&self) -> i64 {
        self.message.channel.platform_channel_id
    }
}

/// Configured-source links in one message, in order, deduplicated.
///
/// Nothing at all when external fetching is disabled, and nothing for any destination outside the
/// configured sources.
pub fn links_from_message<'a>(
    message: &'a Message,
    policy: &'a DocumentPolicy,
) -> Vec<ExternalLink<'a>> {
    if !message.is_visible() {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    URL.find_iter(&message.content)
        .map(|found| found.as_str().trim_end_matches(TRAILING))
        .filter_map(|url| Some((url, policy.external.source_for(url)?)))
        .filter(|(url, _)| seen.insert(*url))
        .map(|(url, source)| ExternalLink {
            url: url.to_owned(),
            source,
            message,
        })
        .collect()
}

pub fn links_from_messages<'a>(
    messages: &'a [Message],
    policy: &'a DocumentPolicy,
) -> Vec<ExternalLink<'a>> {
    messages
        .iter()
        .flat_map(|message| links_from_message(message, policy))
        .collect()
}
