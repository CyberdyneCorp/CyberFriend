//! What a message asks of the asker's personal facts.
//!
//! The person's own message to the assistant is the only place a fact may come from. That is
//! enforced by where this runs, on the question itself before anything is recalled or retrieved,
//! and by what it recognises: statements in the first person. A fact stated about someone else is
//! recognised too, but only so it can be refused by name.
mod clauses;
mod forget;
mod grammar;
mod others;
mod set;
mod show;

pub use clauses::{AGE, WHERE_YOURE_FROM, states_own_contact};

use crate::{ports::facts::FactKind, pytext};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FactAction {
    Set,
    /// Several facts in one message: an introduction.
    SetMany,
    /// "What can you remember about me?": the list of what may be kept.
    Capabilities,
    Show,
    Forget,
    /// Something to remember that is not one of the facts.
    Unsupported,
    /// "João's email is ...": a fact about somebody other than the speaker.
    AboutSomeoneElse,
    /// "What's João's email?": a request for somebody else's facts.
    OthersFacts,
    /// "What's my CyberWealth key?": the connected-app key, shown by its last four characters. Kept
    /// apart from `Show` and `Forget`, whose `kind` of `None` means every fact: the key is not a
    /// fact kind and lives in its own store.
    ShowKey,
    ForgetKey,
}

impl FactAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::SetMany => "set_many",
            Self::Capabilities => "capabilities",
            Self::Show => "show",
            Self::Forget => "forget",
            Self::Unsupported => "unsupported",
            Self::AboutSomeoneElse => "about_someone_else",
            Self::OthersFacts => "others_facts",
            Self::ShowKey => "show_key",
            Self::ForgetKey => "forget_key",
        }
    }
}

/// What the asker's message asks of their personal facts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactIntent {
    pub action: FactAction,
    /// `None` on `Forget` and `Show` means every fact.
    pub kind: Option<FactKind>,
    /// The raw text the person gave, unvalidated: a malformed email is still a `Set` and comes back
    /// as a refusal saying why.
    pub value: Option<String>,
    /// `SetMany` only: each fact stated, in the order it was stated.
    pub sets: Vec<(FactKind, String)>,
    /// `SetMany` only: what was stated but is not a fact kept ([`AGE`], [`WHERE_YOURE_FROM`]).
    pub not_kept: Vec<&'static str>,
    /// `Forget` only: "forget my wallets", every saved wallet of both chains.
    pub all_wallets: bool,
}

impl FactIntent {
    pub fn new(action: FactAction) -> Self {
        Self {
            action,
            kind: None,
            value: None,
            sets: Vec::new(),
            not_kept: Vec::new(),
            all_wallets: false,
        }
    }
}

/// Whitespace collapsed, and the apostrophes phones type made plain: "João’s email" is still a
/// possessive.
fn collapse(text: &str) -> String {
    pytext::collapse(&text.replace('’', "'"))
}

/// What this message asks of the asker's personal facts, or `None` for an ordinary question.
///
/// Only ever called on the asker's own message, and never on retrieved content, remembered turns or
/// tool output: a fact set from data is a fact somebody else planted.
///
/// The order is the safety order. Requests about somebody else are recognised before anything that
/// could store, so "remember João's email is ..." is refused rather than read as a statement by the
/// speaker.
pub fn fact_intent(text: &str) -> Option<FactIntent> {
    let text = collapse(text);
    if text.is_empty() {
        return None;
    }
    if others::states_anothers_fact(&text) {
        return Some(FactIntent::new(FactAction::AboutSomeoneElse));
    }
    if others::asks_for_anothers_fact(&text) {
        return Some(FactIntent::new(FactAction::OthersFacts));
    }
    forget::forget_intent(&text)
        .or_else(|| clauses::introduction(&text))
        .or_else(|| set::set_intent(&text))
        .or_else(|| show::show_intent(&text))
        .or_else(|| others::cannot_be_kept(&text).then(|| FactIntent::new(FactAction::Unsupported)))
}
