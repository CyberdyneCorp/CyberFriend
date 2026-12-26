//! Questions about what is kept: all of it, one fact, or what could be.
use std::sync::LazyLock;

use super::{
    FactAction, FactIntent,
    grammar::{BIRTH_DATE, BTC_WALLET, CURRENCY, EMAIL, ETH_WALLET, KEY, LANGUAGE, PHONE, message},
};
use crate::{ports::facts::FactKind, pyregex::Pattern, pytext};

static EVERYTHING: LazyLock<Pattern> = LazyLock::new(|| {
    let kept = format!(r"(?:{EMAIL}|preferred\s+name|preferred\s+language)");
    message(
        &[
            r"(?:what\s+(?:do|did)\s+you\s+(?:know|remember|have)\s+(?:about|on|for)\s+me|",
            r"what\s+have\s+you\s+(?:remembered|saved|stored|got)\s+(?:about|on|for)\s+me|",
            &format!(r"(?:do|did)\s+you\s+(?:know|have|remember|save|store)\s+my\s+{kept}|"),
            r"(?:show|list|tell|give)(?:\s+me)?\s+my\s+(?:personal\s+)?",
            r"(?:facts|details|info|information)|",
            &format!(r"what(?:'s|\s+is)\s+my\s+{kept}|"),
            r"what\s+(?:do\s+you\s+call\s+me|name\s+do\s+you\s+call\s+me|",
            r"language\s+do\s+you\s+(?:reply|answer)(?:\s+to\s+me)?\s+in)|",
            r"qual\s+(?:[ée]\s+)?(?:o\s+)?meu\s+",
            r"(?:e-?mail|nome\s+preferido|idioma(?:\s+preferido)?))",
        ]
        .concat(),
    )
});

/// "Você sabe qual é ...?" / "do you know what ...?" asks the same thing.
const DO_YOU_KNOW: &str = r"(?:(?:voc[eê]|vc|tu)\s+sabes?\s+|do\s+you\s+know\s+)?";
const WHAT_IS_MY: &str = concat!(
    r"(?:what(?:'s|\s+is|\s+are)\s+my|qual\s+(?:[ée]\s+)?(?:o\s+|a\s+)?(?:meu|minha)|",
    r"quais\s+(?:s[aã]o\s+)?(?:os\s+|as\s+)?(?:meus|minhas))",
);

/// One fact asked for by name.
static ONE_KIND: LazyLock<Vec<(FactKind, Pattern)>> = LazyLock::new(|| {
    let named = |kind, word: &str| {
        (
            kind,
            message(&format!(r"{DO_YOU_KNOW}{WHAT_IS_MY}\s+{word}")),
        )
    };
    vec![
        named(FactKind::Phone, PHONE),
        named(FactKind::Email, EMAIL),
        named(
            FactKind::FullName,
            r"(?:full\s+name|nome\s+completo|name|nome)",
        ),
        named(
            FactKind::PreferredName,
            r"(?:preferred\s+name|nome\s+preferido|apelido)",
        ),
        named(FactKind::PreferredLanguage, LANGUAGE),
        // Not the bare word: "what's my address?" is as often a wallet.
        named(
            FactKind::HomeAddress,
            r"(?:home\s+address|endere[cç]o\s+(?:residencial|de\s+casa)|residential\s+address)",
        ),
        named(FactKind::BirthDate, BIRTH_DATE),
        named(FactKind::PreferredCurrency, CURRENCY),
        // Bitcoin first: "wallet" alone is the Ethereum one.
        named(
            FactKind::BtcWallet,
            &format!(r"{BTC_WALLET}(?:\s+address)?"),
        ),
        named(
            FactKind::EthWallet,
            &format!(r"{ETH_WALLET}(?:\s+address)?"),
        ),
        (
            FactKind::HomeAddress,
            message(r"(?:where\s+do\s+i\s+live|onde\s+(?:eu\s+)?moro)"),
        ),
        (
            FactKind::BirthDate,
            message(r"(?:when\s+was\s+i\s+born|quando\s+(?:eu\s+)?nasci)"),
        ),
        // "Qual é a moeda do meu país?": the currency asked for without the word "minha".
        (
            FactKind::PreferredCurrency,
            message(
                &[
                    DO_YOU_KNOW,
                    r"(?:qual\s+(?:[ée]\s+)?(?:a\s+)?(?:minha\s+moeda\s+de\s+base|",
                    r"moeda\s+(?:do\s+meu\s+pa[ií]s|que\s+(?:eu\s+)?(?:uso|prefiro)))|",
                    r"what(?:'s|\s+is)\s+(?:my\s+base\s+currency|",
                    r"the\s+currency\s+of\s+my\s+country|my\s+country'?s\s+currency)|",
                    r"which\s+currency\s+do\s+i\s+(?:use|prefer))",
                ]
                .concat(),
            ),
        ),
    ]
});

/// "What's my CyberWealth key?" / "qual é a minha chave do cyberwealth?".
static THE_KEY: LazyLock<Pattern> = LazyLock::new(|| {
    message(&format!(
        r"(?:{DO_YOU_KNOW}{WHAT_IS_MY}|(?:do|did)\s+you\s+have\s+my|(?:voc[eê]|vc)\s+tem\s+(?:a\s+)?minha)\s+{KEY}"
    ))
});

static CAPABILITIES: LazyLock<Pattern> = LazyLock::new(|| {
    message(concat!(
        r"(?:what\s+(?:can|do|could)\s+you\s+(?:remember|store|save|keep|know)\s+about\s+me|",
        r"what\s+(?:info(?:rmation)?|details|facts)\s+(?:can|do)\s+you\s+",
        r"(?:remember|store|save|keep)(?:\s+about\s+me)?|",
        r"(?:que|quais)\s+(?:informa[cç](?:[õo]es|ao|ão)|dados|coisas)\s+(?:voc[eê]|vc)\s+",
        r"(?:pode|consegue)\s+(?:guardar|lembrar|salvar|armazenar)(?:\s+sobre\s+mim)?|",
        r"o\s*que\s+(?:voc[eê]|vc)\s+(?:pode|consegue)\s+(?:guardar|lembrar|salvar)",
        r"\s+sobre\s+mim)",
    ))
});

/// "O que você sabe sobre mim?" with the subject as people type it: "vc", "tu", or a typo ("Oque
/// vide sabe sobre mim ?"). One word only, so "o que o João sabe sobre mim?" is not the asker asking
/// for their facts.
static ABOUT_ME: LazyLock<[Pattern; 2]> = LazyLock::new(|| {
    [
        message(r"(?:o\s*que|oq|o\s+q)\s+(?P<who>[^\W\d_]+)\s+sabes?\s+(?:sobre|de)\s+mim"),
        message(r"what\s+(?:do|did|does)\s+(?P<who>[^\W\d_]+)\s+(?:know|remember)\s+about\s+me"),
    ]
});
const YOU: [&str; 8] = ["você", "voce", "vc", "vce", "tu", "you", "u", "ya"];
const NOT_YOU: [&str; 21] = [
    "ele", "ela", "eles", "elas", "eu", "nos", "nós", "gente", "todos", "alguem", "alguém",
    "ninguem", "ninguém", "he", "she", "they", "we", "i", "it", "people", "everyone",
];
const TYPO_LETTERS: usize = 5;

/// Whether the subject of "o que X sabe sobre mim" is the assistant: "você" and its spellings, or a
/// short lowercase word that is none of the other pronouns, a typo of "você". A capitalised word is
/// a name.
fn means_you(who: &str) -> bool {
    let folded = pytext::casefold(who);
    let folded = folded.as_str();
    YOU.contains(&folded)
        || (pytext::len(who) <= TYPO_LETTERS
            && who.starts_with(char::is_lowercase)
            && !NOT_YOU.contains(&folded))
}

fn asks_what_you_know(text: &str) -> bool {
    let subject_is_you = |pattern: &Pattern| {
        let found = pattern.captures(text);
        found.is_some_and(|found| found.name("who").is_some_and(means_you))
    };
    EVERYTHING.is_match(text) || ABOUT_ME.iter().any(subject_is_you)
}

pub(super) fn show_intent(text: &str) -> Option<FactIntent> {
    if THE_KEY.is_match(text) {
        return Some(FactIntent::new(FactAction::ShowKey));
    }
    let one_kind = ONE_KIND.iter().find(|(_, pattern)| pattern.is_match(text));
    if one_kind.is_some() || asks_what_you_know(text) {
        return Some(FactIntent {
            kind: one_kind.map(|(kind, _)| *kind),
            ..FactIntent::new(FactAction::Show)
        });
    }
    CAPABILITIES
        .is_match(text)
        .then(|| FactIntent::new(FactAction::Capabilities))
}
