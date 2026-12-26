//! What the routing rules compare: a question's set of words, and its text padded with spaces.
use std::collections::BTreeSet;

use crate::{pyregex::Pattern, pytext};

/// The words of a question, for asking which of a closed list it uses.
pub(crate) struct Words(BTreeSet<String>);

impl Words {
    /// Every match of `word` in the lowercased text.
    pub(crate) fn matching(word: &Pattern, text: &str) -> Self {
        let lowered = text.to_lowercase();
        Self(word.find_all(&lowered).map(str::to_owned).collect())
    }

    /// The lowercased text split at whitespace, question marks and commas.
    pub(crate) fn split(text: &str) -> Self {
        let lowered = text.to_lowercase().replace(['?', ','], " ");
        Self(pytext::split(&lowered).map(str::to_owned).collect())
    }

    pub(crate) fn has(&self, word: &str) -> bool {
        self.0.contains(word)
    }

    pub(crate) fn any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.has(word))
    }
}

/// Lowercased, whitespace collapsed, with a space at each end, so " x " finds a whole word.
pub(crate) fn padded(text: &str) -> String {
    format!(" {} ", pytext::collapse(&text.to_lowercase()))
}

pub(crate) fn contains_any(text: &str, terms: &[&str]) -> bool {
    terms.iter().any(|term| text.contains(term))
}
