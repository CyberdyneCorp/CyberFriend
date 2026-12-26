//! Facts about somebody else, and things that are not among the facts kept: recognised so they can
//! be refused by name rather than searched for.
use std::sync::LazyLock;

use super::grammar::{GREETING, LEAD, POLITE, REMEMBER, message};
use crate::{
    pyregex::{Captures, Pattern},
    pytext,
};

/// Deliberately not bare "name": "João's name is on the rota" is not a fact.
const FACT: &str = r"(?:e-?mail(?:\s+address)?|preferred\s+name|preferred\s+language)";
const NOT_SOMEONE_ELSE: [&str; 10] = [
    "my", "meu", "minha", "i", "me", "you", "your", "eu", "voce", "você",
];

static STATEMENTS: LazyLock<[Pattern; 5]> = LazyLock::new(|| {
    [
        message(&format!(
            r"(?P<who>[^\s']+(?:\s+[^\s']+){{0,2}})(?:'s|s')\s+{FACT}\s+is\s+.+?"
        )),
        message(&format!(r"(?:his|her|their)\s+{FACT}\s+is\s+.+?")),
        message(&format!(
            r"(?:set|change|update)\s+(?P<who>\S+(?:\s+\S+)?)(?:'s|s')\s+{FACT}\s+to\s+.+?"
        )),
        message(r"call\s+(?:him|her|them|<@!?\d+>)\s+.+?"),
        message(
            r"(?:o\s+)?(?:e-?mail|nome\s+preferido|idioma)\s+d[aoe]\s+(?P<who>\S+(?:\s+\S+)?)\s+[ée]\s+.+?",
        ),
    ]
});

/// Matched anywhere in the message: a request buried in a longer question is refused as firmly as
/// one on its own.
static REQUESTS: LazyLock<[Pattern; 6]> = LazyLock::new(|| {
    let anywhere = |body: &str| Pattern::new(&format!("(?i){body}"));
    [
        anywhere(
            &[
                r"\b(?:what(?:'s|\s+is|\s+are)|tell\s+me|give\s+me|send\s+me|share|show\s+me|find|",
                r"get\s+me|do\s+you\s+(?:know|have))\s+(?:the\s+)?",
                r"(?P<who>[^\s?']+(?:\s+[^\s?']+)?)(?:'s|s')\s+",
                FACT,
            ]
            .concat(),
        ),
        anywhere(&format!(
            r"\b(?:what|which)\s+{FACT}\s+(?:does|do|did|is)\s+(?P<who>\S+)"
        )),
        anywhere(
            &[
                r"\b(?:does|do|has|have|did)\s+(?P<who>\S+(?:\s+\S+)?)\s+",
                r"(?:have|has|set|give|given|tell\s+you|told\s+you)\s+",
                r"(?:you\s+)?(?:an?\s+|their\s+|his\s+|her\s+)?",
                FACT,
            ]
            .concat(),
        ),
        anywhere(&format!(r"{FACT}\s+(?:of|for|from)\s+<@!?\d+>")),
        anywhere(r"<@!?\d+>(?:'s|s')?\s+(?:e-?mail|preferred\s+name|preferred\s+language)"),
        anywhere(concat!(
            r"\bqual\s+(?:[ée]\s+)?(?:o\s+)?(?:e-?mail|nome\s+preferido|idioma)",
            r"\s+d[aoe]\s+(?P<who>\S+)",
        )),
    ]
});

static UNSUPPORTED: LazyLock<[Pattern; 2]> = LazyLock::new(|| {
    [
        // "remember that I ...": a request to keep something about oneself.
        Pattern::new(
            &[
                &format!(r"(?i)^(?:{GREETING}\b[,!.]?\s*)*(?:{POLITE}\b,?\s*)*{REMEMBER}\s+"),
                r"(?:that\s+|que\s+|de\s+que\s+)?(?:this\b|isso\b|the\s+following\b|",
                r"(?:i|i'm|i've|my|me|mine|eu|meu|minha)\b)",
            ]
            .concat(),
        ),
        // "my phone number is ...": a personal attribute outside the set.
        Pattern::new(
            &[
                "(?i)",
                LEAD.as_str(),
                r"(?:my\s+(?:phone(?:\s+number)?|mobile(?:\s+number)?|cell(?:\s+number)?|number|",
                r"pronouns|time\s*zone|",
                r"age|location|city|country|password|job\s+title|github|twitter|linkedin|telegram|",
                r"whatsapp|surname|last\s+name|favou?rite\s+\w+)\s+(?:is|are)|",
                r"meu\s+(?:telefone|celular|n[uú]mero|fuso(?:\s+hor[aá]rio)?|",
                r"cargo|sobrenome)\s+(?:[ée]|s[aã]o))\s+.+",
            ]
            .concat(),
        ),
    ]
});

/// A pattern that names nobody is about somebody else by its words ("his email").
fn someone_else(found: &Captures) -> bool {
    let last_word = found.name("who").and_then(|who| pytext::split(who).last());
    last_word.is_none_or(|word| !NOT_SOMEONE_ELSE.contains(&word.to_lowercase().as_str()))
}

fn about_someone_else(patterns: &[Pattern], text: &str) -> bool {
    patterns
        .iter()
        .filter_map(|pattern| pattern.captures(text))
        .any(|found| someone_else(&found))
}

/// "João's email is ...": a fact about somebody other than the speaker.
pub(super) fn states_anothers_fact(text: &str) -> bool {
    about_someone_else(&*STATEMENTS, text)
}

/// "What's João's email?": a request for somebody else's facts.
pub(super) fn asks_for_anothers_fact(text: &str) -> bool {
    about_someone_else(&*REQUESTS, text)
}

/// Something to remember that is not one of the facts.
pub(super) fn cannot_be_kept(text: &str) -> bool {
    UNSUPPORTED.iter().any(|pattern| pattern.is_match(text))
}
