//! Deciding who an ask fell to.
//!
//! Most obligations carry no mention ("can you take a look after standup", "Leo said he'd handle
//! it", a reply with no name in it at all), so mention capture alone finds the minority of them.
//! This resolves the rest from reply structure and from names that map to known people.
//!
//! Every path here can end in `Unattributed`, and that is the point. A wrong addressee produces a
//! confident obligation for the wrong person, which costs more than an ask nobody is assigned.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
};

use super::{
    candidates::GROUP_ADDRESS,
    model::{Addressee, AskCandidate, AskKind, ExtractedAsk},
};
use crate::{
    domain::{identity::PersonRef, messages::Message},
    pyregex::Pattern,
    pytext,
};

/// Label used when several people were mentioned. Recording the group is the honest answer; picking
/// one of them is the bug this exists to avoid.
pub const MENTIONED_GROUP: &str = "the people mentioned";

static PUNCTUATION: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[^\w' -]+"));

/// A name as it is compared: lowercased, without punctuation or "@", whitespace collapsed.
pub fn normalise_name(name: &str) -> String {
    let lowered = name.replace('@', " ").to_lowercase();
    pytext::collapse(&PUNCTUATION.replace_all(&lowered, " "))
}

/// Names to people, for the names that are unambiguous.
pub trait PersonDirectory: Send + Sync {
    /// The person a name refers to, or `None` if unknown *or ambiguous*.
    ///
    /// Ambiguity must return `None` rather than a first match: two people called "alex" make every
    /// ask to either of them a coin flip otherwise.
    fn resolve(&self, name: &str) -> Option<PersonRef>;
}

/// A directory built from display names and nicknames.
///
/// Names that belong to more than one person resolve to nobody rather than being ranked, because
/// there is no signal here that could rank them honestly.
#[derive(Clone, Debug, Default)]
pub struct StaticDirectory {
    index: BTreeMap<String, BTreeSet<PersonRef>>,
}

impl StaticDirectory {
    pub fn new<N: AsRef<str>>(names: impl IntoIterator<Item = (N, PersonRef)>) -> Self {
        let mut index: BTreeMap<String, BTreeSet<PersonRef>> = BTreeMap::new();
        for (name, person) in names {
            let key = normalise_name(name.as_ref());
            if !key.is_empty() {
                index.entry(key).or_default().insert(person);
            }
        }
        Self { index }
    }
}

impl PersonDirectory for StaticDirectory {
    fn resolve(&self, name: &str) -> Option<PersonRef> {
        let people = self.index.get(&normalise_name(name))?;
        only(people).cloned()
    }
}

fn only<T: Ord>(set: &BTreeSet<T>) -> Option<&T> {
    set.first().filter(|_| set.len() == 1)
}

/// Who an ask falls to, or `Unattributed`.
///
/// Order matters and is not arbitrary: structure the platform recorded beats anything a model
/// inferred, a name that resolves beats the reply chain (an ask in a reply may still name someone
/// else), and a group beats any individual member of it.
pub fn resolve_addressee(
    candidate: &AskCandidate,
    extracted: &ExtractedAsk,
    directory: &dyn PersonDirectory,
) -> Addressee {
    let message = &candidate.message;
    let author = &message.author;
    if extracted.kind == AskKind::Commitment {
        // The speaker promised it, so the speaker owes it, regardless of who they were talking to.
        return Addressee::Person(author.clone());
    }

    let hint = clean_hint(extracted.addressee_hint.as_deref().unwrap_or_default());
    if !hint.is_empty() && (extracted.addressee_is_group || GROUP_ADDRESS.is_match(hint)) {
        return Addressee::group(hint);
    }

    let named = Some(hint)
        .filter(|hint| !hint.is_empty())
        .and_then(|hint| directory.resolve(hint));
    let mut mentions = message.mentions.clone();
    mentions.remove(author);
    if !mentions.is_empty() {
        return among_mentioned(&mentions, named);
    }
    if let Some(person) = named {
        return Addressee::Person(person);
    }
    if !hint.is_empty() {
        // The ask names somebody we cannot resolve. Every remaining path would attribute it to a
        // *different* person than the one it names, so this is where guessing would happen and
        // where it stops instead.
        return Addressee::Unattributed;
    }
    from_conversation(candidate)
}

/// One person mentioned is the addressee. Between several, only the model can have told them apart;
/// if it did not, the group is recorded rather than a member chosen.
fn among_mentioned(mentions: &BTreeSet<PersonRef>, named: Option<PersonRef>) -> Addressee {
    let person = only(mentions)
        .cloned()
        .or_else(|| named.filter(|named| mentions.contains(named)));
    person.map_or_else(|| Addressee::group(MENTIONED_GROUP), Addressee::Person)
}

/// The person replied to, or the room the message addresses.
fn from_conversation(candidate: &AskCandidate) -> Addressee {
    let message = &candidate.message;
    if let Some(parent) = &candidate.reply_parent
        && parent.author != message.author
    {
        return Addressee::Person(parent.author.clone());
    }
    match GROUP_ADDRESS.captures(&message.content) {
        Some(group) => Addressee::group(&group.as_str().to_lowercase()),
        None => Addressee::Unattributed,
    }
}

fn clean_hint(hint: &str) -> &str {
    let punctuation = ['@', ' ', ',', '.', ':', ';', '!', '?'];
    let cleaned = pytext::strip(hint).trim_matches(punctuation);
    if NOT_A_NAME.contains(&cleaned.to_lowercase().as_str()) {
        return "";
    }
    cleaned
}

/// Hints that name nobody.
///
/// The first group is what models return instead of omitting the field, and treating them as names
/// would send every unattributable ask to whoever is called "unknown". The second is the model
/// restating the addressee as a pronoun, which carries no information the reply chain does not
/// already carry, so it must fall through to it rather than block it as an unresolvable name would.
const NOT_A_NAME: [&str; 18] = [
    "",
    "unknown",
    "none",
    "n/a",
    "null",
    "nobody",
    "unattributed",
    "you",
    "u",
    "them",
    "him",
    "her",
    "they",
    "op",
    "the author",
    "the sender",
    "the person above",
    "the recipient",
];

/// Names learned at most, because the directory lives in a long-running process and nothing else
/// bounds the number of distinct display names ever seen.
pub const MAX_NAMES: usize = 5000;

/// A directory that learns names from the conversation as it arrives.
///
/// The ingest process has no roster to build a [`StaticDirectory`] from: it holds a gateway
/// connection for messages, not a member list, and the people an ask can name are exactly the
/// people who are talking. The same ambiguity rule applies as everywhere else: a name seen for two
/// different people resolves to nobody, permanently, rather than to whoever was seen first.
///
/// Without this, every ask that names somebody in prose ("can leo take this") is recorded as
/// unattributed. That is the safe direction, but it is also most of the asks the feature exists for.
#[derive(Debug)]
pub struct ObservedDirectory {
    max_names: usize,
    names: Mutex<Names>,
}

#[derive(Debug, Default)]
struct Names {
    known: BTreeMap<String, PersonRef>,
    ambiguous: BTreeSet<String>,
}

impl Default for ObservedDirectory {
    fn default() -> Self {
        Self::new(MAX_NAMES)
    }
}

impl ObservedDirectory {
    /// Past `max_names` it stops learning rather than starts forgetting: dropping a known name
    /// would make resolution depend on how recently somebody spoke.
    pub fn new(max_names: usize) -> Self {
        Self {
            max_names,
            names: Mutex::default(),
        }
    }

    /// Learns the author's display name, if it is usable.
    pub fn observe(&self, message: &Message) {
        self.learn(&message.author_display, &message.author);
    }

    pub fn learn(&self, name: &str, person: &PersonRef) {
        let key = normalise_name(name);
        let mut names = self.names();
        if key.is_empty() || names.ambiguous.contains(&key) {
            return;
        }
        match names.known.get(&key) {
            Some(known) if known == person => {}
            Some(_) => {
                // Two people, one name. Neither can be resolved from it again.
                names.known.remove(&key);
                names.ambiguous.insert(key);
            }
            None if names.known.len() < self.max_names => {
                names.known.insert(key, person.clone());
            }
            None => {}
        }
    }

    pub fn len(&self) -> usize {
        self.names().known.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn names(&self) -> MutexGuard<'_, Names> {
        self.names.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl PersonDirectory for ObservedDirectory {
    fn resolve(&self, name: &str) -> Option<PersonRef> {
        self.names().known.get(&normalise_name(name)).cloned()
    }
}
