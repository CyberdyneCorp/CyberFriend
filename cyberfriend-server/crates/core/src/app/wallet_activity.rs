//! What a wallet did: recognising the question, and the span it covers.
//!
//! Both halves are read from the asker's own words and nothing else. The route decides from the
//! question that it is about activity, and the provider decides from the same question which days
//! to read. The model's arguments are an address and nothing more: a window chosen by the model is
//! a wrong period nobody would notice.
use std::sync::LazyLock;

use chrono::{DateTime, TimeDelta, Utc};

use super::{
    periods::{first_named, portuguese_period},
    routing::{CONVERSATION_VERBS, Period, named_period, recent_chain_address, words::Words},
};
use crate::{
    domain::chain::find_addresses,
    pyregex::{Pattern, ascii_digits},
};

pub const DEFAULT_DAYS: u64 = 7;
/// The widest span one question reads. A month is what a person reviews; more is a statement
/// export, and it multiplies the explorer pages spent on spam.
pub const MAX_DAYS: u64 = 30;

// --- the question ---

const WALLET_WORDS: [&str; 4] = ["wallet", "wallets", "carteira", "carteiras"];
const FIRST_PERSON: [&str; 6] = ["my", "mine", "meu", "meus", "minha", "minhas"];

/// Words that are about on-chain history even with only "my" beside them: "minhas transações de
/// ontem" is a wallet question on this server.
const ACTIVITY_NOUNS: [&str; 14] = [
    "transactions",
    "transaction",
    "txs",
    "tx",
    "transações",
    "transacoes",
    "transação",
    "transacao",
    "movimentações",
    "movimentacoes",
    "movimentação",
    "movimentacao",
    "transferências",
    "transferencias",
];

/// Words that are about history only once a wallet or an address is named: "my activity this week"
/// could be about Discord, "my wallet activity" cannot.
const CONTEXT_NOUNS: [&str; 5] = ["activity", "atividade", "history", "histórico", "historico"];

/// "What did this wallet do", "o que essa carteira fez", "o que 0x… movimentou". "O que aconteceu"
/// only with the wallet as its subject: "o que aconteceu com o alerta da minha carteira?" is about
/// an alert.
static DID_DO: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\bwhat\s+(?:did|has|have)\b.*\b(?:do|done)\b",
        r"|\bo\s+que\b.*\b(?:fez|fizeram|movimentou)\b",
        r"|\bo\s+que\s+aconteceu\s+(?:com|na|no)\s+(?:\w+\s+){0,2}(?:carteira|0x[0-9a-f])",
        r"|\bmovimentou\b",
    ))
});

/// Words that make a history noun about something else: a fee, a chain's throughput, or an alert on
/// the wallet, which is a request to be told later and not a report now.
const NOT_ACTIVITY: [&str; 16] = [
    "gas",
    "fee",
    "fees",
    "taxa",
    "taxas",
    "tps",
    "alert",
    "alerts",
    "alerta",
    "alertas",
    "avisa",
    "avise",
    "avisar",
    "notify",
    "notificar",
    "notifique",
];

/// A rate, a request to be told later, or a question about what the bot did.
static NOT_ACTIVITY_PHRASES: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\bper\s+second\b|\bpor\s+segundo\b|\btell\s+me\s+when\b",
        r"|\bme\s+(?:diga|fala)\s+quando\b",
        r"|\bwhat\s+(?:did|have)\s+you\b|\bo\s+que\s+(?:voc[eê]|tu)\b",
    ))
});

/// "This wallet" / "essa carteira": the one just asked about, when there is one.
static DEICTIC_WALLET: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r"(?i)\b(?:this|that|essa|esta|dessa|desta|nessa|nesta|aquela|daquela)\s+(?:wallet|carteira)\b",
    )
});

/// A history noun carries the earlier address only beside one of these: "its transactions", "as
/// transações dela", never "how many transactions".
const CARRY_WORDS: [&str; 13] = [
    "it", "its", "their", "dela", "dele", "desse", "dessa", "deste", "desta", "nela", "nele",
    "ela", "ele",
];

/// A follow-up about the address asked about just before.
static PRONOUN_DID_DO: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\bwhat\s+(?:did|has)\s+(?:it|that|this\s+one)\s+(?:do|done)\b",
        r"|\bo\s+que\s+(?:ela|essa|esta|isso)\s+fez\b",
    ))
});

/// "And last month?", "e ontem?": short, opening with "and".
static PERIOD_FOLLOW_UP: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?i)\A\s*(?:e|and)\s+(?P<rest>[^?]{1,40})\??\s*\z"));

/// All a period follow-up may say: "and the last 3 days?" is one, "and the gas today?" names
/// something else and is not.
const PERIOD_WORDS: [&str; 57] = [
    "last",
    "past",
    "this",
    "the",
    "previous",
    "in",
    "over",
    "for",
    "week",
    "weeks",
    "month",
    "months",
    "day",
    "days",
    "today",
    "yesterday",
    "year",
    "about",
    "e",
    "o",
    "a",
    "de",
    "do",
    "da",
    "no",
    "na",
    "nos",
    "nas",
    "em",
    "essa",
    "esta",
    "nesta",
    "nessa",
    "desta",
    "dessa",
    "semana",
    "semanas",
    "mês",
    "mes",
    "meses",
    "dia",
    "dias",
    "hoje",
    "ontem",
    "passado",
    "passada",
    "último",
    "ultimo",
    "última",
    "ultima",
    "últimos",
    "ultimos",
    "últimas",
    "ultimas",
    "anteontem",
    "then",
    "ano",
];

/// A request for a wallet's activity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityQuestion {
    /// `None` when none was written or carried; the route then uses the asker's saved wallet, or
    /// asks which of several, or asks for one.
    pub address: Option<String>,
    pub carried: bool,
}

impl ActivityQuestion {
    fn carried(address: String) -> Self {
        Self {
            address: Some(address),
            carried: true,
        }
    }
}

/// "O que" as people type it.
static JOINED_O_QUE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"(?i)\b(?:oque|oq)\b"));
static WORD: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\w+"));

/// The activity lookup being asked for, or `None` for everything else.
///
/// "What did people say about my wallet" stays with the corpus: the conversation verbs veto this
/// route exactly as they veto the balance one.
pub fn activity_question(text: &str, previous: &[String]) -> Option<ActivityQuestion> {
    let text = JOINED_O_QUE.replace_all(text, "o que");
    let words = Words::matching(&WORD, &text);
    let about_something_else = words.any(&CONVERSATION_VERBS) || words.any(&NOT_ACTIVITY);
    if about_something_else || NOT_ACTIVITY_PHRASES.is_match(&text) {
        return None;
    }
    let history_noun = words.any(&ACTIVITY_NOUNS) || words.any(&CONTEXT_NOUNS);
    if !history_noun && !DID_DO.is_match(&text) {
        return period_follow_up(&text, previous);
    }
    if let Some(address) = find_addresses(&text).into_iter().next() {
        return Some(ActivityQuestion {
            address: Some(address),
            carried: false,
        });
    }
    if DEICTIC_WALLET.is_match(&text)
        && let Some(address) = recent_chain_address(previous)
    {
        // "What did this wallet do?" after a balance question: that wallet, not the asker's own.
        return Some(ActivityQuestion::carried(address));
    }
    if words.any(&WALLET_WORDS) || (words.any(&FIRST_PERSON) && words.any(&ACTIVITY_NOUNS)) {
        return Some(ActivityQuestion {
            address: None,
            carried: false,
        });
    }
    // "What did it do this week?" / "its transactions" after a balance question: that address. Only
    // on a pronoun: "how many transactions does Base do?" is not about it.
    let points_back = (history_noun && words.any(&CARRY_WORDS)) || PRONOUN_DID_DO.is_match(&text);
    points_back
        .then(|| recent_chain_address(previous))
        .flatten()
        .map(ActivityQuestion::carried)
}

/// "And last month?" right after an activity question: the same wallet.
///
/// Only the turn immediately before counts, and only when the follow-up says nothing but a period:
/// after a corpus question, "and today?" is about that.
fn period_follow_up(text: &str, previous: &[String]) -> Option<ActivityQuestion> {
    let found = PERIOD_FOLLOW_UP.captures(text)?;
    let (before, earlier) = previous.split_last()?;
    activity_period(text)?;
    let rest = found.name("rest")?.to_lowercase();
    let only_a_period = |word: &str| {
        PERIOD_WORDS.contains(&word) || ascii_digits(word).bytes().all(|b| b.is_ascii_digit())
    };
    if !WORD.find_all(&rest).all(only_a_period) {
        return None;
    }
    // The turn before may itself be a follow-up ("and last month?" then "and yesterday?"): it is
    // read with the turns before it.
    let address = activity_question(before, earlier)?.address;
    Some(ActivityQuestion {
        carried: address.is_some(),
        address,
    })
}

// --- the span ---

static LAST_N_DAYS: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r"(?i)\b(?:last|past|[uú]ltimos|nos\s+[uú]ltimos)\s+(?P<n>\d{1,3})\s+(?:days|dias)\b",
    )
});

/// Portuguese spans [`PT_PERIODS`](super::periods::PT_PERIODS) does not hold, checked first.
const MORE_PERIODS: [(&str, Period); 7] = [
    ("essa semana", Period::since(7)),
    ("nesta semana", Period::since(7)),
    ("nessa semana", Period::since(7)),
    ("desta semana", Period::since(7)),
    ("dessa semana", Period::since(7)),
    ("de ontem", Period::days(1, 1)),
    ("de hoje", Period::since(0)),
];

/// The days one activity answer covers, and how they were chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActivityWindow {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    /// The question named a span; false is the seven-day default.
    pub named: bool,
    /// The span named was wider than [`MAX_DAYS`] and was cut to it.
    pub clamped: bool,
}

/// The span the question named, or `None` when it named none.
pub fn activity_period(text: &str) -> Option<Period> {
    let counted = || {
        let found = LAST_N_DAYS.captures(text)?;
        let days = ascii_digits(found.name("n")?).parse().ok()?;
        Some(Period::since(days))
    };
    counted()
        .or_else(|| first_named(text, &MORE_PERIODS))
        .or_else(|| named_period(text))
        .or_else(|| portuguese_period(text))
}

/// The window to read for this question, never wider than [`MAX_DAYS`].
pub fn activity_window(question: &str, now: DateTime<Utc>) -> ActivityWindow {
    let period = activity_period(question);
    let (start, end) = period.unwrap_or(Period::since(DEFAULT_DAYS)).bounds(now);
    let end = end.unwrap_or(now).min(now);
    let widest = TimeDelta::days(MAX_DAYS.cast_signed());
    // A span counts from midnight, so "this month" is thirty days and part of today: that is within
    // the limit, and only a wider one is cut.
    let clamped = end - start > widest + TimeDelta::days(1);
    ActivityWindow {
        start: if clamped { end - widest } else { start },
        end,
        named: period.is_some(),
        clamped,
    }
}
