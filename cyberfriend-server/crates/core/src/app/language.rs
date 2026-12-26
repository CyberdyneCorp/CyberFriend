//! Which language a question was asked in.
//!
//! Two languages, because two are spoken on this server. Function words rather than content words:
//! "deploy" and "token" are written the same in both, and what differs is the scaffolding, "o que
//! voce pode" against "what you can".
//!
//! `Unknown` is the honest answer for "ok", "?" or a bare address. A caller that gets it should leave
//! the language alone rather than pick one.
use std::{collections::BTreeSet, sync::LazyLock};

use regex::Regex;

use crate::pytext;

static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\W_]+").expect("valid pattern"));

/// Characters that appear in Portuguese and not in English. Worth more than one function word:
/// nobody writes "não" by accident.
const PORTUGUESE_LETTERS: &str = "ãõçáéíóúâêôàü";

/// Includes short words no English word shares ("um", "de"), and the markers of a currency
/// preference ("prefiro", "moeda"), which has no others.
const PORTUGUESE: [&str; 99] = [
    "agora",
    "ali",
    "amanha",
    "amanhã",
    "aqui",
    "aquilo",
    "boa",
    "bom",
    "carteira",
    "com",
    "comandos",
    "como",
    "consegue",
    "da",
    "das",
    "de",
    "dia",
    "do",
    "dos",
    "ela",
    "elas",
    "ele",
    "eles",
    "esta",
    "estao",
    "está",
    "estão",
    "favor",
    "faz",
    "fazer",
    "ferramentas",
    "fez",
    "foi",
    "funcionalidades",
    "hoje",
    "isso",
    "isto",
    "mais",
    "menos",
    "meu",
    "minha",
    "moeda",
    "muito",
    "nao",
    "nas",
    "noite",
    "nos",
    "nossa",
    "nosso",
    "não",
    "obrigada",
    "obrigado",
    "ola",
    "olá",
    "onde",
    "ontem",
    "para",
    "pela",
    "pelo",
    "pode",
    "podem",
    "porque",
    "porquê",
    "posso",
    "pra",
    "preferida",
    "prefiro",
    "quais",
    "qual",
    "quando",
    "quanto",
    "que",
    "reais",
    "saldo",
    "sao",
    "seja",
    "sem",
    "seu",
    "seus",
    "sim",
    "sobre",
    "sua",
    "suas",
    "são",
    "tambem",
    "também",
    "tarde",
    "tem",
    "tenho",
    "tinha",
    "um",
    "uma",
    "umas",
    "uns",
    "uso",
    "voce",
    "voces",
    "você",
    "vocês",
];

const ENGLISH: [&str; 66] = [
    "about", "and", "are", "balance", "been", "being", "but", "can", "commands", "could", "did",
    "does", "doing", "features", "for", "from", "give", "had", "has", "have", "hello", "here",
    "how", "into", "is", "make", "may", "might", "our", "ours", "please", "shall", "should",
    "show", "tell", "than", "thank", "thanks", "that", "the", "their", "them", "then", "there",
    "these", "they", "this", "those", "tools", "wallet", "was", "were", "what", "when", "where",
    "which", "who", "whose", "why", "will", "with", "without", "would", "you", "your", "yours",
];

/// A language an answer may be written in, or the absence of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    English,
    Portuguese,
    Unknown,
}

impl Language {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Portuguese => "Portuguese",
            Self::Unknown => "unknown",
        }
    }

    pub fn known(self) -> bool {
        self != Self::Unknown
    }
}

/// The language `text` was written in. A tie is `Unknown` rather than a default.
pub fn detect(text: &str) -> Language {
    let lowered = pytext::casefold(text);
    let words: BTreeSet<&str> = WORD.find_iter(&lowered).map(|m| m.as_str()).collect();
    let count = |known: &[&str]| known.iter().filter(|w| words.contains(*w)).count();
    let english = count(&ENGLISH);
    let accent = if pytext::split(text).any(has_portuguese_letter) {
        2
    } else {
        0
    };
    let portuguese = count(&PORTUGUESE) + accent;
    match portuguese.cmp(&english) {
        std::cmp::Ordering::Greater => Language::Portuguese,
        std::cmp::Ordering::Less => Language::English,
        std::cmp::Ordering::Equal => Language::Unknown,
    }
}

/// An accented letter, but not in a capitalised word: "João's email is ..." is English about a
/// person with a Portuguese name.
fn has_portuguese_letter(word: &str) -> bool {
    !word.starts_with(char::is_uppercase)
        && pytext::casefold(word).contains(|c| PORTUGUESE_LETTERS.contains(c))
}

/// The language a saved preference names ("Portuguese", "português", "pt-BR").
///
/// `Unknown` for anything else, which callers answer in English.
pub fn language_named(value: Option<&str>) -> Language {
    let folded = pytext::casefold(pytext::strip(value.unwrap_or_default()));
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| folded.starts_with(p));
    if starts(&["port", "pt"]) {
        Language::Portuguese
    } else if starts(&["eng", "en", "ingl"]) {
        Language::English
    } else {
        Language::Unknown
    }
}
