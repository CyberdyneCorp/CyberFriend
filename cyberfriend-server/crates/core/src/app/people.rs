//! Matching a typed name against the names people go by.
//!
//! Pure, so the store only has to say who is visible and this decides who a name refers to. Accent-
//! and case-insensitive. Two tiers, and the better one wins outright:
//!
//! 1. the whole name equals a person's name ("João Silva" is João Silva, even when a João Silveira
//!    exists);
//! 2. otherwise, the name starts a person's name, word by word, the last typed word allowed to be a
//!    prefix ("Leo" for "Leonardo Moreira", "João S" for "João Silva"), or is one of the words of it
//!    ("Silva").
//!
//! Several matches in the winning tier are returned together; choosing between them is the asker's
//! job, and guessing is how an answer quotes the wrong João.
use super::{asks::resolution::normalise_name, timespan::fold};
use crate::{domain::search::PersonCandidate, pytext};

/// A single-letter prefix matches half the server.
pub const MIN_PREFIX: usize = 2;

/// Folded, punctuation-free and whitespace-collapsed.
pub fn name_key(name: &str) -> String {
    normalise_name(&fold(name))
}

fn starts(typed: &[&str], words: &[&str]) -> bool {
    let Some((last, whole)) = typed.split_last() else {
        return false;
    };
    let Some(next) = words.get(whole.len()) else {
        return false;
    };
    words.starts_with(whole)
        && (next == last || (pytext::len(last) >= MIN_PREFIX && next.starts_with(last)))
}

fn partial(typed: &[&str], words: &[&str]) -> bool {
    starts(typed, words) || (typed.len() == 1 && words.contains(&typed[0]))
}

/// The people `name` refers to, best tier only, at most `limit`, by name.
pub fn matching(
    name: &str,
    people: impl IntoIterator<Item = PersonCandidate>,
    limit: usize,
) -> Vec<PersonCandidate> {
    let wanted = name_key(name);
    if wanted.is_empty() {
        return Vec::new();
    }
    let typed: Vec<_> = pytext::split(&wanted).collect();
    let named = |(key, _): &(String, PersonCandidate)| {
        partial(&typed, &pytext::split(key).collect::<Vec<_>>())
    };
    let mut keyed: Vec<_> = people
        .into_iter()
        .map(|person| (name_key(&person.display), person))
        .collect();
    if keyed.iter().any(|(key, _)| *key == wanted) {
        keyed.retain(|(key, _)| *key == wanted);
    } else {
        keyed.retain(named);
    }
    let mut found: Vec<_> = keyed.into_iter().map(|(_, person)| person).collect();
    found.sort_by_cached_key(|person| {
        let name = pytext::casefold(&person.display);
        (name, person.ref_.platform_user_id)
    });
    found.truncate(limit);
    found
}
