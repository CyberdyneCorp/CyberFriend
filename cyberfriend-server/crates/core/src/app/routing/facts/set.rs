//! Statements of one fact: "my email is ...", "me chame de Leo", "prefiro ver em euros".
use std::sync::LazyLock;

use super::{
    FactAction, FactIntent,
    grammar::{
        BIRTH_DATE, BTC_SHAPE, BTC_WALLET, CURRENCY, EMAIL, ETH_SHAPE, ETH_WALLET, HOME_ADDRESS,
        I_USE, IS, MY, PHONE, PREFER_IN, message, whole_message,
    },
};
use crate::{
    domain::currency::{CURRENCY_NAMES, CURRENCY_NAMES_OR_CODES},
    ports::facts::FactKind,
    pyregex::Pattern,
    pytext,
};

/// "is"/"é", a colon, or nothing when the value itself has the right shape.
///
/// "meu email leo@example.com" states an email as plainly as "meu email é ...". Without the verb
/// the value must look like its kind, so "my email bounced" is not a statement, and must not be a
/// question: "minha carteira 0x...?" asks about the wallet, it does not save it.
fn is_or_shaped(shape: &str) -> String {
    format!(r"(?:\s*:?\s+{IS}|\s*:|(?=\s+{shape}(?!.*\?)))")
}

/// A date that starts with a digit ("17/07/1990") or a month name ("July 17").
const DATE_SHAPE: &str = r"(?:\d|[a-zç]+\.?\s+\d)";

/// The first that matches with a plausible value wins, so Bitcoin comes before Ethereum: "my btc
/// wallet is ..." also matches the bare "wallet".
static SET: LazyLock<Vec<(FactKind, Pattern)>> = LazyLock::new(|| {
    let email = is_or_shaped(r"[^\s@]+@");
    let phone = is_or_shaped(r"\+?\(?\d");
    let btc = is_or_shaped(BTC_SHAPE);
    let eth = is_or_shaped(ETH_SHAPE);
    let currency = CURRENCY_NAMES.as_str();
    let currency_or_code = CURRENCY_NAMES_OR_CODES.as_str();
    let plain = |kind, body: &str| (kind, message(body));
    let shaped = |kind, body: &str| (kind, Pattern::with_lookaround(&whole_message(body)));
    vec![
        plain(
            FactKind::PreferredName,
            concat!(
                r"(?:(?:you\s+can\s+|just\s+)?call\s+me|my\s+preferred\s+name\s+is|",
                r"i\s+(?:prefer|like|want)\s+to\s+be\s+called|",
                r"(?:set|change|update)\s+my\s+(?:preferred\s+)?name\s+to|",
                r"(?:me\s+chame|me\s+chama|me\s+chamem|pode\s+me\s+chamar)\s+de|",
                r"meu\s+nome\s+preferido\s+[ée]|prefiro\s+ser\s+chamad[oa]\s+de)",
                r"\s+(?P<value>.+?)",
            ),
        ),
        plain(
            FactKind::FullName,
            concat!(
                r"(?:my\s+full\s+name\s+is|(?:set|change|update)\s+my\s+full\s+name\s+to|",
                r"meu\s+nome\s+completo\s+[ée])",
                r"\s+(?P<value>.+?)",
            ),
        ),
        shaped(
            FactKind::Email,
            &[
                &format!(r"(?:{MY}\s+{EMAIL}{email}|"),
                &format!(r"(?:set|change|update)\s+my\s+{EMAIL}\s+to|"),
                r"(?:mude|muda|altere|atualize)\s+(?:o\s+)?meu\s+e-?mail\s+para)",
                r"\s+(?P<value>\S+?)",
            ]
            .concat(),
        ),
        plain(
            FactKind::Email,
            &format!(r"use\s+(?P<value>\S+)\s+as\s+my\s+{EMAIL}"),
        ),
        plain(
            FactKind::PreferredLanguage,
            concat!(
                r"(?:my\s+(?:preferred\s+)?language\s+is|",
                r"(?:set|change|update)\s+my\s+(?:preferred\s+)?language\s+to|",
                r"(?:(?:always|from\s+now\s+on,?)\s+)?(?:reply|answer|respond|speak|talk|write)",
                r"\s+to\s+me\s+in|",
                r"(?:always|from\s+now\s+on,?)\s+(?:reply|answer|respond|speak|talk|write)\s+in|",
                r"meu\s+idioma\s+(?:preferido\s+)?[ée]|",
                r"(?:sempre\s+)?(?:responda|fale|escreva)",
                r"(?:\s+(?:comigo|para\s+mim|pra\s+mim))?\s+em)",
                r"\s+(?P<value>.+?)(?:\s+from\s+now\s+on)?",
            ),
        ),
        plain(
            FactKind::PreferredLanguage,
            concat!(
                r"(?:reply|answer|respond|speak|talk|write)(?:\s+to\s+me)?\s+in\s+(?P<value>.+?)",
                r"\s+from\s+now\s+on",
            ),
        ),
        shaped(
            FactKind::Phone,
            &[
                &format!(r"(?:{MY}\s+{PHONE}{phone}|"),
                &format!(r"(?:set|change|update)\s+my\s+{PHONE}\s+to|"),
                &format!(r"(?:mude|muda|altere|atualize)\s+(?:o\s+)?meu\s+{PHONE}\s+para)"),
                r"\s+(?P<value>.+?)",
            ]
            .concat(),
        ),
        shaped(
            FactKind::BtcWallet,
            &[
                &format!(r"(?:{MY}\s+{BTC_WALLET}{btc}|"),
                &format!(r"(?:set|change|update)\s+my\s+{BTC_WALLET}\s+to)"),
                r"\s+(?P<value>\S+?)",
            ]
            .concat(),
        ),
        shaped(
            FactKind::EthWallet,
            &[
                &format!(r"(?:{MY}\s+{ETH_WALLET}{eth}|"),
                &format!(r"(?:set|change|update)\s+my\s+{ETH_WALLET}\s+to|"),
                &format!(r"(?:add|save)\s+(?:my\s+|this\s+|another\s+)?{ETH_WALLET}:?|"),
                r"(?:adicione|adiciona|salve|salva)\s+",
                r"(?:a\s+|minha\s+|essa\s+|outra\s+)?carteira:?|",
                r"(?:mude|muda|altere|atualize)\s+(?:a\s+)?minha\s+carteira\s+para)",
                r"\s+(?P<value>\S+?)",
            ]
            .concat(),
        ),
        shaped(
            FactKind::HomeAddress,
            &[
                &format!(r"(?:{MY}\s+{HOME_ADDRESS}\s+{IS}|"),
                // "morro" is a typo of "moro"; it is also Portuguese for "hill", so it needs the
                // preposition "moro" takes.
                r"(?:eu\s+)?(?:moro|morro|resido)\s+(?:n[oa]s?|em)|",
                // English "live in" is also "I live in fear of liquidation": a place is capitalised
                // or starts with a number.
                r"i\s+live\s+(?:in|at|on)(?=\s+(?-i:[A-Z0-9\u{c0}-\u{dd}])))",
                r"\s+(?P<value>.+?)",
            ]
            .concat(),
        ),
        plain(
            FactKind::PreferredCurrency,
            &[
                &format!(r"(?:{MY}\s+{CURRENCY}(?:\s*:?\s+{IS}|\s*:)|"),
                r"(?:moeda\s+preferida|preferred\s+currency)(?:\s*:?\s+(?:[ée]|is)|\s*:)|",
                r"(?:set|change|update)\s+my\s+(?:preferred\s+)?currency\s+to|",
                r"(?:mude|muda|altere|atualize)\s+(?:a\s+)?minha\s+moeda(?:\s+preferida)?\s+para)",
                r"\s+(?P<value>.+?)",
            ]
            .concat(),
        ),
        plain(
            FactKind::PreferredCurrency,
            &format!(r"{PREFER_IN}\s+(?P<value>{currency_or_code})"),
        ),
        plain(
            FactKind::PreferredCurrency,
            &format!(r"{I_USE}\s+(?P<value>{currency})"),
        ),
        shaped(
            FactKind::BirthDate,
            &[
                &format!(r"(?:{MY}\s+{BIRTH_DATE}\s+{IS}|"),
                // A date, as for "born": "nasci em São Paulo" is a birthplace.
                r"(?:(?:eu\s+)?nasci|nascid[oa])(?:\s+(?:em|no\s+dia|dia|a))?",
                &format!(r"(?=\s+{DATE_SHAPE})|"),
                r"(?:i\s+was\s+)?born(?:\s+on(?:\s+the)?|\s+in)?",
                &format!(r"(?=\s+{DATE_SHAPE}))"),
                r"\s+(?P<value>.+?)",
            ]
            .concat(),
        ),
    ]
});

/// "My name is X": a full name when X is several words, the name to call them by when it is one.
static MY_NAME_IS: LazyLock<Pattern> = LazyLock::new(|| {
    message(r"(?:my\s+name\s+is|meu\s+nome\s+[ée]|(?:eu\s+)?me\s+chamo)\s+(?P<value>.+?)")
});

// A name someone asks to be called is a few words. The bound and the stop words are what keep "call
// me when the deploy is done" out of the name field: a miss here is answered as an ordinary
// question, which is recoverable.
const MAX_NAME_WORDS: usize = 4;
const MAX_FULL_NAME_WORDS: usize = 8;
const MAX_LANGUAGE_WORDS: usize = 3;
const MAX_ADDRESS_WORDS: usize = 30;
const MAX_CURRENCY_WORDS: usize = 4;
const NOT_A_NAME_START: [&str; 33] = [
    "when", "if", "after", "before", "back", "later", "tomorrow", "today", "tonight", "at", "on",
    "in", "about", "once", "whenever", "as", "by", "and", "or", "to", "anytime", "maybe", "asap",
    "now", "sometime", "quando", "se", "depois", "amanhã", "amanha", "mais", "hoje", "agora",
];

const QUOTES: [char; 7] = ['"', '\'', '`', '“', '”', '‘', '’'];

pub(super) fn clean_value(value: &str) -> &str {
    pytext::strip(pytext::strip(value).trim_matches(QUOTES))
}

static HEX_ADDRESS: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"(?i)\A0x[0-9a-f]{6}"));

fn plausible(kind: FactKind, value: &str) -> bool {
    let Some(first) = pytext::split(value).next() else {
        return false;
    };
    let words = pytext::split(value).count();
    let starts_a_name = || !NOT_A_NAME_START.contains(&first.to_lowercase().as_str());
    match kind {
        FactKind::PreferredName => words <= MAX_NAME_WORDS && starts_a_name(),
        FactKind::FullName => words <= MAX_FULL_NAME_WORDS && starts_a_name(),
        FactKind::PreferredLanguage => words <= MAX_LANGUAGE_WORDS,
        FactKind::PreferredCurrency => words <= MAX_CURRENCY_WORDS,
        // "my address is 0x..." is a wallet said loosely, not where they live.
        FactKind::HomeAddress => words <= MAX_ADDRESS_WORDS && !HEX_ADDRESS.is_match(value),
        FactKind::Email
        | FactKind::Phone
        | FactKind::EthWallet
        | FactKind::BtcWallet
        | FactKind::BirthDate => true,
    }
}

/// Where a name stops: a comma, a semicolon or a sentence-ending period (not the one in "A.
/// Santos"), and a connector. "Leo, tenho 36 anos" and "Leo e sou dev" are the name Leo and
/// something else. A full name keeps " e " before a capitalised word, because "Moreira e Silva" is
/// one surname.
static NAME_END: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::with_lookaround(r"[,;!?]|(?<=\w\w)\.(?=\s|$)"));
static NAME_CONNECTOR: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"(?i)\s(?:e|and)\s"));
static FULL_NAME_CONNECTOR: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::with_lookaround(r"\s(?:e|and)\s(?=[a-zà-ÿ])"));

// The part of a value that has the kind's shape, when the rest of the clause is something else:
// "+5521999990123 morro no Rio".
static PHONE_PREFIX: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"\A\+?\(?\d[\d\s\-().]*\d"));
static BIRTH_DATE_PREFIX: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\A(?:\d{1,2}[/.-]\d{1,2}[/.-]\d{4}|\d{4}-\d{1,2}-\d{1,2}|",
        r"\d{1,2}(?:st|nd|rd|th|º)?\s+(?:de\s+|of\s+)?[a-zç]+\.?,?\s+(?:de\s+)?\d{4}|",
        r"[a-zç]+\.?\s+\d{1,2}(?:st|nd|rd|th)?,?\s+\d{4})",
    ))
});

/// The value alone, without what the person went on to say after it.
fn cut(kind: FactKind, value: &str) -> &str {
    let name =
        |connector: &Pattern| pytext::strip(connector.before_match(NAME_END.before_match(value)));
    let shaped = |prefix: &Pattern| prefix.captures(value).map_or(value.len(), |m| m.end());
    match kind {
        // A currency is cut like a name: "o real, e sou dev" is the real.
        FactKind::PreferredName | FactKind::PreferredCurrency => name(&NAME_CONNECTOR),
        FactKind::FullName => name(&FULL_NAME_CONNECTOR),
        FactKind::Phone => &value[..shaped(&PHONE_PREFIX)],
        FactKind::BirthDate => &value[..shaped(&BIRTH_DATE_PREFIX)],
        FactKind::Email
        | FactKind::PreferredLanguage
        | FactKind::EthWallet
        | FactKind::BtcWallet
        | FactKind::HomeAddress => value,
    }
}

/// The kind and value of the one fact `text` states.
pub(super) fn stated(text: &str) -> Option<(FactKind, String)> {
    my_name(text).or_else(|| {
        SET.iter().find_map(|(kind, pattern)| {
            let found = pattern.captures(text)?;
            let value = cut(*kind, clean_value(found.name("value")?));
            plausible(*kind, value).then(|| (*kind, value.to_owned()))
        })
    })
}

fn my_name(text: &str) -> Option<(FactKind, String)> {
    let found = MY_NAME_IS.captures(text)?;
    let value = cut(FactKind::FullName, clean_value(found.name("value")?));
    let kind = if pytext::split(value).count() > 1 {
        FactKind::FullName
    } else {
        FactKind::PreferredName
    };
    plausible(kind, value).then(|| (kind, value.to_owned()))
}

pub(super) fn set_intent(text: &str) -> Option<FactIntent> {
    let (kind, value) = stated(text)?;
    Some(FactIntent {
        kind: Some(kind),
        value: Some(value),
        ..FactIntent::new(FactAction::Set)
    })
}
