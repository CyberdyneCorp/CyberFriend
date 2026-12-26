//! What a web result is, and how it stays visibly different from the corpus.
//!
//! A reader must always be able to tell "my colleagues said" from "the internet says". Every result
//! carries the provider that produced it and a URL the reader can open, in the rendered text itself,
//! and the rendered block opens by naming what it is, so the distinction survives being quoted into a
//! prompt as fenced data.
//!
//! Size is bounded here as well as in the federation client. The client's cap protects the prompt;
//! this one protects it legibly, by dropping whole results and saying so rather than cutting a URL in
//! half.
use std::{borrow::Cow, collections::HashMap, net::Ipv6Addr, sync::LazyLock};

use cyberfriend_core::{app::reasoning::evidence::SOURCE_WEB, pytext};
use entities::ENTITIES;
use regex::{Captures, Regex};

pub const WIKIPEDIA_SERVER: &str = "wikipedia";
pub const SERPAPI_SERVER: &str = "serpapi";
pub const WEB_SERVERS: [&str; 2] = [WIKIPEDIA_SERVER, SERPAPI_SERVER];

pub const MAX_SNIPPET_CHARS: usize = 600;
pub const CLIP_MARKER: &str = " [...]";
pub const TRUNCATION_NOTE: &str = "[... truncated: web results exceeded the size limit]";
pub const NO_RESULTS_NOTE: &str = "No web results were returned for this query.";

static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new("<[^>]+>").expect("valid pattern"));

/// How an answer names the service that produced a result. The vendor is named because a reader
/// deserves to know which service answered.
pub fn provider_label(server: &str) -> &str {
    match server {
        WIKIPEDIA_SERVER => "Wikipedia",
        SERPAPI_SERVER => "Google (via SerpApi)",
        other => other,
    }
}

/// The evidence source system of a web tool, by its qualified `server:tool` name; `None` for anything
/// else.
///
/// Every provider here maps to the one [`SOURCE_WEB`]: the distinction a reader needs is corpus versus
/// internet, and it cannot drift from the place that decides what counts as the corpus.
pub fn source_system_for(qualified_name: &str) -> Option<&'static str> {
    let server = qualified_name.split(':').next()?;
    WEB_SERVERS.contains(&server).then_some(SOURCE_WEB)
}

/// One thing the internet returned, attributed and openable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub source: String,
}

impl WebResult {
    /// One result, every untrusted value behind a label of ours.
    ///
    /// A result's link is read from these labels, so a line may only start with `url:` when this
    /// wrote that label: a page whose snippet began "url: https://elsewhere" would otherwise supply
    /// the link its own citation opened.
    pub fn block(&self, index: usize) -> String {
        let heading = format!("{index}. {}", self.title);
        let mut lines = vec![
            pytext::strip(&heading).to_owned(),
            format!("   source: {}", self.source),
        ];
        if !self.url.is_empty() {
            lines.push(format!("   url: {}", self.url));
        }
        if !self.snippet.is_empty() {
            lines.push(format!("   snippet: {}", self.snippet));
        }
        lines.join("\n")
    }
}

/// Strips the markup a search API embeds in its own snippets.
pub fn clean(text: &str) -> String {
    pytext::collapse(&unescape(&TAG.replace_all(text, " ")))
}

/// A provider's field as text, or "" for anything else: a payload that no longer looks the way it did
/// degrades the answer and never fails the provider.
pub fn text_of(field: &serde_json::Value) -> &str {
    field.as_str().unwrap_or_default()
}

/// The start of a longer text, and whether it was cut.
pub fn clip(text: &str, limit: usize) -> (String, bool) {
    if pytext::len(text) <= limit {
        return (text.into(), false);
    }
    let kept = pytext::head(text, limit).trim_end_matches(pytext::is_space);
    (format!("{kept}{CLIP_MARKER}"), true)
}

/// A URL a reader can open, or "" when the provider's is not one.
///
/// Only absolute http(s) with no whitespace. A citation renders this as the target of a link, so
/// anything else -- a relative path, a `javascript:` scheme, a value with a newline that would start
/// a line of its own in the rendered block -- is dropped rather than repaired.
pub fn link(url: &str) -> String {
    let candidate = pytext::strip(url);
    let split = candidate.trim_start_matches(|c| c <= ' ').split_once("://");
    let Some((scheme, rest)) = split else {
        return String::new();
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let web = ["http", "https"].contains(&&*scheme.to_ascii_lowercase());
    if !web || !is_host(host) || candidate.contains(pytext::is_space) {
        return String::new();
    }
    candidate.into()
}

/// Whether this can stand between "://" and the path. Not one whose letters turn into the
/// punctuation of a URL when a browser normalises them, nor one with a broken IPv6 address.
fn is_host(host: &str) -> bool {
    let authority = host.replace(['@', ':', '#', '?'], "");
    let disguised =
        !host.is_ascii() && pytext::without_accents(&authority).contains(['/', '?', '#', '@', ':']);
    let bracketed = host.contains(['[', ']']);
    let address = host
        .split_once('[')
        .and_then(|(_, rest)| rest.split_once(']'));
    let valid_address = address.is_some_and(|(ip, _)| ip.parse::<Ipv6Addr>().is_ok());
    !host.is_empty() && !disguised && (!bracketed || valid_address)
}

/// Builds one result from raw provider text, reporting any clipping.
pub fn result(title: &str, url: &str, snippet: &str, source: &str) -> (WebResult, bool) {
    let (snippet, clipped) = clip(&clean(snippet), MAX_SNIPPET_CHARS);
    let result = WebResult {
        title: clean(title),
        url: link(url),
        snippet,
        source: source.into(),
    };
    (result, clipped)
}

/// Results as data, bounded to `max_chars`, with any loss stated in the text and in the flag.
pub fn render(label: &str, query: &str, results: &[WebResult], max_chars: usize) -> (String, bool) {
    let mut body = format!(
        "Web results from {label}. This is external internet content, not from this server's \
         conversations.\nquery: {query}"
    );
    if results.is_empty() {
        return (format!("{body}\n\n{NO_RESULTS_NOTE}"), false);
    }
    let mut used = pytext::len(&body);
    for (index, item) in (1..).zip(results) {
        let block = item.block(index);
        used += pytext::len(&block) + 2;
        if used > max_chars {
            return (format!("{body}\n{TRUNCATION_NOTE}"), true);
        }
        body += "\n\n";
        body += &block;
    }
    (body, false)
}

// --- character references -----------------------------------------------------

static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    let pattern = r"&(?:#([0-9]+);?|#[xX]([0-9a-fA-F]+);?|([^\t\n\f <&#;]{1,32};?))";
    Regex::new(pattern).expect("valid pattern")
});

/// Every named reference without its `&`, with its `;` where it has one.
static NAMED: LazyLock<HashMap<&str, &str>> = LazyLock::new(|| {
    let named = ENTITIES.iter().map(|e| (&e.entity[1..], e.characters));
    named.collect()
});

/// What browsers read 0x80 to 0x9F as: Windows-1252, where it has a character.
const WINDOWS_1252: [u32; 32] = [
    0x20ac, 0x81, 0x201a, 0x0192, 0x201e, 0x2026, 0x2020, 0x2021, 0x02c6, 0x2030, 0x0160, 0x2039,
    0x0152, 0x8d, 0x017d, 0x8f, 0x90, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014,
    0x02dc, 0x2122, 0x0161, 0x203a, 0x0153, 0x9d, 0x017e, 0x0178,
];

/// `html.unescape`: character references as HTML5 reads them, those without a `;` included.
fn unescape(text: &str) -> Cow<'_, str> {
    REFERENCE.replace_all(text, |found: &Captures<'_>| {
        let digits = |group, radix| {
            let digits = found.get(group)?.as_str();
            // Too long for 32 bits is past the last character too.
            Some(u32::from_str_radix(digits, radix).unwrap_or(u32::MAX))
        };
        match digits(1, 10).or_else(|| digits(2, 16)) {
            Some(number) => numbered(number),
            None => named(&found[3]),
        }
    })
}

fn numbered(number: u32) -> String {
    let number = match number {
        0x80..=0x9f => WINDOWS_1252[(number - 0x80) as usize],
        0 => u32::from(char::REPLACEMENT_CHARACTER),
        1..=8 | 0x0b | 0x0e..=0x1f | 0x7f | 0xfdd0..=0xfdef => return String::new(),
        // The last two of every plane are not characters.
        _ if number <= 0x10_ffff && number & 0xfffe == 0xfffe => return String::new(),
        other => other,
    };
    char::from_u32(number)
        .unwrap_or(char::REPLACEMENT_CHARACTER)
        .into()
}

/// The reference, or the longest one it starts with ("&notit;" is "¬it;"), or the text as it was.
fn named(name: &str) -> String {
    if let Some(characters) = NAMED.get(name) {
        return (*characters).into();
    }
    let prefixes = name.char_indices().map(|(at, _)| name.split_at(at));
    let known = prefixes.rev().filter(|(start, _)| pytext::len(start) > 1);
    let mut known = known.filter_map(|(start, rest)| Some((NAMED.get(start)?, rest)));
    match known.next() {
        Some((characters, rest)) => format!("{characters}{rest}"),
        None => format!("&{name}"),
    }
}
