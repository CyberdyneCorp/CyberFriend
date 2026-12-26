//! The currencies a person may ask to see money in, besides US dollars.
//!
//! A closed set, and deliberately the rate source's own: every code here is one Frankfurter
//! publishes a daily ECB reference rate for, so an accepted preference can always be converted, and
//! a code that leaves for the rate lookup is never text somebody typed. A few currencies people name
//! are not published; they are recognised so the reply can say which ones are supported.
use std::{cmp::Reverse, collections::BTreeSet, sync::LazyLock};

use regex::Regex;

use crate::pytext;

pub const USD: &str = "USD";

/// How one supported currency is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Currency {
    pub code: &'static str,
    /// Written before the figure ("R$", "€"), or "" to write the code instead.
    pub symbol: &'static str,
    /// Places after the decimal point: none for the yen or the won.
    pub places: u32,
}

const fn currency(code: &'static str, symbol: &'static str, places: u32) -> Currency {
    Currency {
        code,
        symbol,
        places,
    }
}

/// Every currency a preference may name, by ISO 4217 code.
const TABLE: [Currency; 30] = [
    currency("AUD", "A$", 2),
    currency("BRL", "R$", 2),
    currency("CAD", "C$", 2),
    currency("CHF", "", 2),
    currency("CNY", "CN¥", 2),
    currency("CZK", "", 2),
    currency("DKK", "", 2),
    currency("EUR", "€", 2),
    currency("GBP", "£", 2),
    currency("HKD", "HK$", 2),
    currency("HUF", "", 2),
    currency("IDR", "", 2),
    currency("ILS", "₪", 2),
    currency("INR", "₹", 2),
    currency("ISK", "", 0),
    currency("JPY", "¥", 0),
    currency("KRW", "₩", 0),
    currency("MXN", "MX$", 2),
    currency("MYR", "", 2),
    currency("NOK", "", 2),
    currency("NZD", "NZ$", 2),
    currency("PHP", "₱", 2),
    currency("PLN", "", 2),
    currency("RON", "", 2),
    currency("SEK", "", 2),
    currency("SGD", "S$", 2),
    currency("THB", "฿", 2),
    currency("TRY", "₺", 2),
    currency("USD", "US$", 2),
    currency("ZAR", "", 2),
];

/// Every way each currency is named, accents off.
const NAMES: [(&str, &[&str]); 18] = [
    (
        "BRL",
        &[
            "real",
            "reais",
            "real brasileiro",
            "reais brasileiros",
            "reais brasileiro",
            "real brasileiros",
            "brazilian real",
            "brazilian reais",
            "brazilian reals",
            "r$",
        ],
    ),
    (
        "USD",
        &[
            "dolar",
            "dolares",
            "dolar americano",
            "dolares americanos",
            "dollar",
            "dollars",
            "us dollar",
            "us dollars",
            "american dollar",
            "us$",
        ],
    ),
    ("EUR", &["euro", "euros", "€"]),
    (
        "GBP",
        &[
            "libra",
            "libras",
            "libra esterlina",
            "libras esterlinas",
            "pound",
            "pounds",
            "pound sterling",
            "british pound",
            "british pounds",
            "£",
        ],
    ),
    ("JPY", &["iene", "ienes", "yen", "japanese yen"]),
    (
        "CHF",
        &[
            "franco suico",
            "francos suicos",
            "swiss franc",
            "swiss francs",
        ],
    ),
    (
        "CAD",
        &[
            "dolar canadense",
            "dolares canadenses",
            "canadian dollar",
            "canadian dollars",
        ],
    ),
    (
        "AUD",
        &[
            "dolar australiano",
            "dolares australianos",
            "australian dollar",
            "australian dollars",
        ],
    ),
    (
        "MXN",
        &[
            "peso mexicano",
            "pesos mexicanos",
            "mexican peso",
            "mexican pesos",
        ],
    ),
    (
        "CNY",
        &["yuan", "iuane", "renminbi", "yuan chines", "chinese yuan"],
    ),
    (
        "INR",
        &[
            "rupia",
            "rupias",
            "rupia indiana",
            "rupee",
            "rupees",
            "indian rupee",
        ],
    ),
    ("KRW", &["won", "won sul-coreano", "korean won"]),
    ("TRY", &["lira turca", "liras turcas", "turkish lira"]),
    ("ZAR", &["rand", "rand sul-africano", "south african rand"]),
    ("SEK", &["coroa sueca", "coroas suecas", "swedish krona"]),
    (
        "NOK",
        &["coroa norueguesa", "coroas norueguesas", "norwegian krone"],
    ),
    (
        "DKK",
        &["coroa dinamarquesa", "coroas dinamarquesas", "danish krone"],
    ),
    ("PLN", &["zloty", "zlotys"]),
];

/// Money people name that the rate source does not publish. Recognised only to be refused by name.
pub const UNSUPPORTED_NAMES: [&str; 14] = [
    "argentine peso",
    "argentine pesos",
    "chilean peso",
    "chilean pesos",
    "colombian peso",
    "colombian pesos",
    "peruvian sol",
    "peso argentino",
    "peso chileno",
    "peso colombiano",
    "pesos argentinos",
    "pesos chilenos",
    "pesos colombianos",
    "sol peruano",
];

/// Coins, not currencies to convert into. Refused when named as a preference outright, and never
/// read as one from a loose verb: "eu uso bitcoin" is chat about a coin.
pub const NOT_CURRENCIES: [&str; 4] = ["bitcoin", "bitcoins", "ether", "ethereum"];

static ARTICLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:o|a|os|as|em|in|the)\s+").expect("valid pattern"));

/// The supported currency with this code, which must be in capitals.
pub fn supported(code: &str) -> Option<&'static Currency> {
    TABLE.iter().find(|c| c.code == code)
}

/// Every supported code, in alphabetical order.
pub fn supported_codes() -> Vec<&'static str> {
    let mut codes: Vec<_> = TABLE.iter().map(|c| c.code).collect();
    codes.sort_unstable();
    codes
}

/// Lowercase, accents off, whitespace collapsed, without a leading article.
fn fold(text: &str) -> String {
    let bare = pytext::without_accents(&pytext::casefold(text));
    let trimmed = bare.trim_matches([' ', '.', ',', ';', ':', '!', '?']);
    ARTICLE.replace(&pytext::collapse(trimmed), "").into_owned()
}

/// The supported code `text` names ("reais", "o euro", "BRL"), or `None`.
pub fn currency_code(text: &str) -> Option<&'static str> {
    let folded = fold(text);
    let by_code = supported(&folded.to_uppercase()).map(|c| c.code);
    let by_name = || {
        NAMES
            .iter()
            .find(|(_, names)| names.contains(&folded.as_str()))
    };
    by_code.or_else(|| by_name().map(|(code, _)| *code))
}

/// Whether `text` names money at all, supported or not.
pub fn names_a_currency(text: &str) -> bool {
    let folded = fold(text);
    let named = folded.as_str();
    currency_code(text).is_some()
        || UNSUPPORTED_NAMES.contains(&named)
        || NOT_CURRENCIES.contains(&named)
}

/// A pattern for one name, accents optional: "dólares" as well as "dolares".
fn written(name: &str) -> String {
    let accented = |c: char| match c {
        'a' => "[aá]".to_owned(),
        'o' => "[oóô]".to_owned(),
        'e' => "[eéê]".to_owned(),
        'i' => "[ií]".to_owned(),
        'u' => "[uú]".to_owned(),
        ' ' => r"\s+".to_owned(),
        other => regex::escape(&other.to_string()),
    };
    name.chars().map(accented).collect()
}

fn spoken_names() -> String {
    let aliases = NAMES.iter().flat_map(|(_, names)| names.iter().copied());
    let spoken: BTreeSet<&str> = aliases
        .chain(UNSUPPORTED_NAMES)
        .filter(|n| n.is_ascii() && n.starts_with(|c: char| c.is_ascii_alphabetic()))
        .collect();
    // Longest first, so "real brasileiro" wins over "real".
    let mut names: Vec<_> = spoken.into_iter().collect();
    names.sort_by_key(|n| Reverse(n.len()));
    names.into_iter().map(written).collect::<Vec<_>>().join("|")
}

/// A pattern matching every spoken currency name, for the loosest phrases, which are about a
/// currency only when one is named: "uso reais" is a preference, "uso o Discord" is not. No codes
/// ("I use PHP" is a language) and no coins. Unanchored; the caller bounds it.
pub static CURRENCY_NAMES: LazyLock<String> = LazyLock::new(|| format!("(?:{})", spoken_names()));

/// [`CURRENCY_NAMES`], or a supported code in capitals, for the phrases that are only ever about
/// money: "prefiro ver em BRL". "prefiro ver em git" names no currency.
pub static CURRENCY_NAMES_OR_CODES: LazyLock<String> = LazyLock::new(|| {
    format!(
        "(?:{}|(?-i:{}))",
        spoken_names(),
        supported_codes().join("|")
    )
});
