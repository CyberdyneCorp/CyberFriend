//! Recognising "tell me when my LP goes out of range" as a request for an alert.
//!
//! Lexical, like everything in `routing`. It decides something with standing consequences, since an
//! alert messages somebody on a timer, which is why nothing is stored on its say-so: a recognised
//! request is answered with what would be watched and a Confirm button.
//!
//! It is checked before the positions and wallet routes, because "alert me if my health factor
//! drops below 1.3" names a health factor too, and it is a watch that was asked for.
//!
//! Four kinds of request, in English and Portuguese:
//!
//! - **Range**: an alert verb, a liquidity word (LP, pool, position, Uniswap) and leaving the range.
//! - **Near the edge**: the same, with a distance from the range's edge instead of leaving it. A
//!   range alert with `edge_percent` set; "near the edge" with no number means 5%.
//! - **Health**: an alert verb and the health factor. A request with no limit is still one, and is
//!   answered by asking for the limit.
//! - **Price**: an alert verb, BTC or ETH, and a direction or a level. A level with no direction
//!   ("when BTC hits 100k") is left for the proposal to settle from the price now. Checked last, so
//!   "my LP on ethereum" stays a range alert. Gas, fees, dominance and percentages are not a price
//!   level, and past verbs are a question about the past.
//!
//! "Tell me" and "let me know" start questions as often as requests, so with "if" a change must be
//! named ("drops", "goes out", "cair") or the word must be "when". Conversation verbs veto
//! everything. So does a question about alerting itself ("does Uniswap notify me when...", "como
//! criar um alerta..."), told apart by what comes before the trigger in its sentence. What is
//! watched is read from that sentence on, so "what does hf mean? tell me when you know" is not a
//! health alert.
//!
//! The address is the one in the message, or the asker's own from one of their last few questions,
//! or none, and the caller then uses their saved wallet. Nothing retrieved is ever read here.
use std::sync::LazyLock;

use rust_decimal::Decimal;

use super::routing::{CONVERSATION_VERBS, asker_typed_address, recent_chain_address, words::Words};
use crate::{
    domain::chain::find_addresses,
    ports::alerts::{AlertKind, DEFAULT_EDGE_PERCENT, PriceDirection},
    pyregex::{Captures, Pattern, ascii_digits},
    pytext,
};

/// The route label.
pub const ALERT_CREATE: &str = "ALERT_CREATE";

static WORD: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[\w']+"));

/// Verbs that only ever ask to be told later: an alert whatever follows.
static STRONG_TRIGGER: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:",
        r"(?:alert|notify|notfy|notifiy|warn|ping|dm|message|remind)\s+me\s+",
        r"(?:when|wen|whenever|if|once|as\s+soon\s+as|in\s+case)",
        r"|(?:set(?:\s+up)?|create|add|make)\s+(?:me\s+)?(?:an?\s+)?(?:alert|alarm|notification)",
        r"|(?:me\s+)?(?:avis(?:e|a|ar)|aviz(?:e|a|ar)|notifi(?:que|ca|car)|alert(?:e|a|ar)|",
        r"chama|manda\s+(?:uma\s+)?mensagem)(?:-me)?\s+(?:quando|qdo|qnd|se|caso|assim\s+que)",
        r"|avis(?:ar|e|a)-?me\b",
        r"|(?:quero\s+)?ser\s+avisad[oa]",
        r"|(?:cri[ae]r?|coloc[ae]r?|configur[ae]r?|quero|faz(?:er)?|bot[ae]r?)\s+",
        r"(?:um\s+)?(?:alerta|aviso|alarme)",
        r")",
    ))
});

/// Verbs that start questions as often as requests: an alert only with "when", or with a change
/// named after them.
static WEAK_TRIGGER: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:(?:tell|tel|let)\s+me\s+(?:know\s+|knwo\s+)?|(?:me\s+)?(?:diga|diz|fala)\s+)",
        r"(?P<conjunction>when|wen|whenever|once|as\s+soon\s+as|if|quando|qdo|se|caso)\b",
    ))
});

// Before the trigger, in its sentence: what makes it a question about alerting rather than a
// request for one.
static GREETING: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"^(?:(?:hey|hi|hello|ok|okay|oi|ol[aá]|e\s+a[ií]|bom\s+dia|boa\s+(?:tarde|noite)|gm)",
        r"\b[\s,!.-]*)+",
    ))
});
static POLITE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"\A(?:(?:please|pls|plz|por\s+favor)\s*,?\s*)?",
        r"(?:(?:can|could|would|will)\s+(?:you|u|ya)",
        r"|(?:voc[eê]|vc|tu)\s+(?:pode|poderia|consegue|podia)",
        r"|pode|poderia|consegue|podia)?",
        r"(?:\s*,?\s*(?:please|pls|plz|por\s+favor))?\s*,?\z",
    ))
});
static QUESTION_OPENER: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"\A(?:does|do|did|is|are|was|were|can|could|will|would|should|which|what|what'?s|",
        r"how|where|who|why|any|como|qual|quais|onde|quem|por\s*que|existe|tem|h[aá]|",
        r"ser[aá]|d[aá]\s+(?:pra|para)|algu[eé]m|algum|alguma)\b",
    ))
});
static TRAILING_MODAL: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(r"\b(?:can|could|will|would|should|pode|poderia|consegue|vai|deve)\s*$")
});

static CHANGE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:goes|go|gets|get|falls?|drops?|dips?|leaves?|moves?|exits?|slips?|",
        r"rises?|hits?|reach(?:es)?|cross(?:es)?|breaks?|",
        r"sair|sai|saia|cair|caia|ficar|fique|for|baixar|baixe|chegar|chegue|passar|",
        r"subir|suba|atingir|bater)\b",
    ))
});

static LIQUIDITY: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:lps?|liquidity|liquidez|pools?|positions?|posi[cç](?:[aã]o|[oõ]es)|",
        r"uniswap|univ[34]|v[34]|nfts?)\b",
    ))
});

static OUT_OF_RANGE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:out\s*(?:of|side)?\s+(?:the\s+|its\s+|my\s+)?r(?:an|na)ge",
        r"|outta\s+r(?:an|na)ge",
        r"|(?:leaves?|leaving|exits?|exiting)\s+(?:the\s+|its\s+|my\s+)?r(?:an|na)ge",
        r"|(?:sai[ra]?|saiu|sair|saia|ficar|fique|estiver|for|est[aá])",
        r"\s+(?:d[aeo]\s+|fora\s+d[aeo]\s+)(?:sua\s+)?(?:faixa|range|intervalo)",
        r"|fora\s+d[aeo]\s+(?:sua\s+)?(?:faixa|range|intervalo))\b",
    ))
});

/// A distance from the range's edge: "within 5% of the range edge", "a 3% da borda"; or "near the
/// edge", which means the default.
static EDGE: LazyLock<Pattern> = LazyLock::new(|| {
    let edge = concat!(
        r"(?:(?:range|faixa)\s+)?(?:edges?|borders?|bounds?|boundar(?:y|ies)|limits?|",
        r"bordas?|limites?|extremidades?|pontas?)",
    );
    Pattern::new(
        &[
            r"(?i)(?:(?P<percent>\d+(?:[.,]\d+)?)\s*%\s*(?:away\s+)?(?:of|from|to|d[aeo]s?)?\s*",
            r"(?:the\s+|its\s+|my\s+|an?\s+|sua\s+)?",
            edge,
            r"|\b(?:near|close\s+to|perto\s+d[aeo]s?|pr[oó]xim[oa]\s+d[aeo]s?)\s+",
            r"(?:the\s+|its\s+|an?\s+|sua\s+)?",
            edge,
            ")",
        ]
        .concat(),
    )
});

static ASSET: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(r"(?i)\b(?:(?P<btc>btc|bitcoin|xbt)|(?P<eth>eth|ether|ethereum|[eé]ter))\b")
});
/// "Over" and "past" are directions only right before a level: "if ETH over the next week drops
/// below 2500" is a drop.
static ABOVE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::with_lookaround(concat!(
        r"(?i)\b(?:above|exceeds?|surpass(?:es)?|breaks?|tops?|higher\s+than|",
        r"more\s+than|rises?|acima|passar|passa|ultrapassar|ultrapassa|subir|sobe|suba|",
        r"maior\s+(?:que|do\s+que)|mais\s+de)\b",
        r"|\b(?:over|past)(?=\s*(?:US\$|\$)?\s?\d)|>",
    ))
});
static BELOW_PRICE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:below|under|beneath|less\s+than|lower\s+than|drops?|falls?|dips?|sinks?|",
        r"abaixo|cair|cai|caia|baixar|baixe|menor\s+(?:que|do\s+que)|menos\s+de)\b|<",
    ))
});
/// "$3,000", "100k", "2.500", "100 mil": a level in US dollars. Not a percentage.
static LEVEL: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::with_lookaround(concat!(
        r"(?i)(?<![\w.,#])(?:US\$|\$)?\s?(?P<number>\d[\d.,]*\d|\d)\s?(?P<mult>k|mil)?",
        r"(?![\w%]|\s?%)",
    ))
});

/// "Ethereum" after "on" or "na" is the chain, not the coin: "the gas on ethereum".
static CHAIN_BEFORE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?i)\b(?:on|in|at|na|no|em)\s+(?:the\s+|a\s+)?$"));
/// Numbers about BTC or ETH that are not its price in dollars.
static NOT_A_PRICE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:gas|gwei|fees?|taxas?|dominance|domin[aâ]ncia|funding|apy|apr|tvl|volume|",
        r"market\s*cap|supply|hash\s*rate|hashrate|sats?|satoshis?|bps)\b",
    ))
});
/// A price that already happened: "tell me when BTC first went above 100k". Past verbs are never a
/// watch.
static PAST: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:was|were|did|went|crossed|reached|dropped|fell|rose|broke|surpassed|exceeded|",
        r"topped|dipped|touched|passou|chegou|bateu|atingiu|subiu|caiu|ultrapassou|foi|",
        r"esteve|ficou|era|estava|yesterday|ontem|ano\s+passado|",
        r"last\s+(?:year|month|week|time)|(?:in|em|during|durante)\s+(?:19|20)\d\d)\b",
    ))
});
/// After "tell me when/if", words that ask about the past even with a present verb: "tell me if BTC
/// ever hit 100k". An alert verb keeps "the first time" a request.
static HISTORY: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(r"(?i)\b(?:first|ever|primeira\s+vez|alguma\s+vez|nunca|hist[oó]ri\w*|history)\b")
});
/// After "tell me when/if", a change still to come. Bare "hit" is left out, since it is as often the
/// past.
static FUTURE_CHANGE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:goes|go|gets|get|falls?|drops?|dips?|rises?|hits|reach(?:es)?|cross(?:es)?|",
        r"breaks?|moves?|is|will|passar|passe|cair|caia|subir|suba|chegar|chegue|atingir|",
        r"atinja|bater|bata|ultrapassar|ultrapasse|ficar|fique|estiver|for|baixar|baixe)\b",
    ))
});

static HEALTH: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(r"(?i)\b(?:health\s*-?\s*factor|healthfactor|hf|fator\s+de\s+sa[uú]de)\b")
});

static BELOW: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::with_lookaround(concat!(
        r"(?i)(?:\bbelow|\bunder|\bless\s+than|\blower\s+than|\bbeneath|<|\bto",
        r"|\babaixo\s+de|\bmenor\s+(?:que|do\s+que)|\bmenos\s+de|\bpara|\bpra|\ba|\bem)",
        r"\s*(?P<number>\d+(?:[.,]\d+)?)(?![\w.,]\d)",
    ))
});
static NUMBER: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::with_lookaround(r"(?<![\w.,#/])(?P<number>\d+(?:[.,]\d+)?)(?![\w]|[.,]\d)")
});

static CHAIN: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:on|in|at|na|no|em|da|do)\s+(?:the\s+|a\s+)?",
        r"(?P<chain>base|arbitrum|arb|ethereum|mainnet)\b",
    ))
});

static TOKEN_ID: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"#\s?(?P<id>\d{2,})\b"));
/// What holds a number that is not the limit: a position's number, an address, a protocol version.
static NOT_THE_LIMIT: LazyLock<[Pattern; 3]> = LazyLock::new(|| {
    [
        Pattern::new(r"0x[0-9a-fA-F]{40}"),
        Pattern::new(r"#\s?\d{2,}\b"),
        Pattern::new(r"(?i)\bv[34]\b"),
    ]
});

/// An alert somebody asked for, as far as their words say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertIntent {
    pub kind: AlertKind,
    /// `None` when a health alert named no limit. Carried as written even when it is out of bounds,
    /// so the reply can say which bounds.
    pub threshold: Option<Decimal>,
    pub chain: Option<&'static str>,
    /// `None` when none was written; the caller then uses the asker's saved wallet or asks for one.
    pub address: Option<String>,
    /// A single position named by its number ("#4558452"), without leading zeros.
    pub token_id: Option<String>,
    /// A range alert that also warns this near an edge, as written.
    pub edge_percent: Option<Decimal>,
    /// A price alert's ticker, BTC or ETH.
    pub asset: Option<&'static str>,
    /// `None` when only a level was given ("hits 100k").
    pub direction: Option<PriceDirection>,
    /// In US dollars.
    pub level: Option<Decimal>,
    /// With no address written or carried: the latest one the asker typed earlier in this
    /// conversation, used only when no wallet is saved.
    pub earlier_address: Option<String>,
}

impl AlertIntent {
    pub fn new(kind: AlertKind) -> Self {
        Self {
            kind,
            threshold: None,
            chain: None,
            address: None,
            token_id: None,
            edge_percent: None,
            asset: None,
            direction: None,
            level: None,
            earlier_address: None,
        }
    }
}

/// The alert being asked for, or `None` for everything else.
///
/// `previous_questions` is the asker's own earlier questions in this conversation, oldest first,
/// read only for an address they typed there.
pub fn alert_intent(text: &str, previous_questions: &[String]) -> Option<AlertIntent> {
    let request = request(text)?;
    let kind = kind_asked(text, request)?;
    if kind == AlertKind::Price {
        return Some(price_intent(request));
    }
    let written = find_addresses(text).into_iter().next();
    let address = written.or_else(|| recent_chain_address(previous_questions));
    let mut intent = AlertIntent {
        chain: chain(text),
        earlier_address: match address {
            Some(_) => None,
            None => asker_typed_address(previous_questions),
        },
        address,
        ..AlertIntent::new(kind)
    };
    if kind == AlertKind::AaveHealth {
        intent.threshold = threshold(text);
    } else {
        intent.token_id = token_id(text);
        intent.edge_percent = edge_percent(request);
    }
    Some(intent)
}

/// The text from the start of the sentence asking to be told, if one does.
fn request(text: &str) -> Option<&str> {
    if Words::matching(&WORD, text).any(&CONVERSATION_VERBS) {
        return None;
    }
    let trigger = trigger(text)?.start();
    let start = text[..trigger]
        .rfind(['.', '?', '!', '\n'])
        .map_or(0, |mark| mark + 1);
    (!asks_about_alerting(&text[start..trigger])).then_some(&text[start..])
}

/// Which alert the words ask for, if they ask for one at all.
fn kind_asked(text: &str, request: &str) -> Option<AlertKind> {
    if HEALTH.is_match(request) {
        return Some(AlertKind::AaveHealth);
    }
    let leaves = OUT_OF_RANGE.is_match(request) || EDGE.is_match(request);
    if leaves && LIQUIDITY.is_match(text) {
        return Some(AlertKind::LpRange);
    }
    asks_for_price(request).then_some(AlertKind::Price)
}

/// A watch on BTC or ETH crossing a level, not a question about its past.
///
/// "Tell me when" asks about history as often as it asks to be told, so after it a change still to
/// come must be named and no history word may be.
fn asks_for_price(request: &str) -> bool {
    if asset(request).is_none() || NOT_A_PRICE.is_match(request) || PAST.is_match(request) {
        return false;
    }
    let to_come = || FUTURE_CHANGE.is_match(request) && !HISTORY.is_match(request);
    (STRONG_TRIGGER.is_match(request) || to_come())
        && (direction(request).is_some() || level(request).is_some())
}

/// An alert verb, or a question verb with "when" or a change after it.
fn trigger(text: &str) -> Option<Captures<'_>> {
    if let Some(strong) = STRONG_TRIGGER.captures(text) {
        return Some(strong);
    }
    let weak = WEAK_TRIGGER.captures(text)?;
    let conjunction = weak.name("conjunction")?.to_lowercase();
    // "Tell me if my health factor is ok" asks for a reading, not a watch.
    let conditional = ["if", "se", "caso"].contains(&conjunction.as_str());
    (!conditional || CHANGE.is_match(weak.after())).then_some(weak)
}

/// Whether the words before the trigger make it a question about alerts.
///
/// "Does Uniswap notify me when...", "which app can warn me when...": a question word, or a modal
/// whose subject is somebody other than the assistant. "Can you alert me when..." is a request put
/// politely, and stays one.
fn asks_about_alerting(prefix: &str) -> bool {
    let lowered = pytext::strip(prefix).to_lowercase();
    let lead = GREETING.replace_all(&lowered, "");
    !POLITE.is_match(&lead) && (QUESTION_OPENER.is_match(&lead) || TRAILING_MODAL.is_match(&lead))
}

/// The limit, preferring a number after "below" or "abaixo de".
fn threshold(text: &str) -> Option<Decimal> {
    let blanked = |text: String, other: &Pattern| other.replace_all(&text, " ");
    let cleaned = NOT_THE_LIMIT.iter().fold(text.to_owned(), blanked);
    let number = |pattern: &Pattern| {
        let found = pattern.captures(&cleaned)?;
        found.name("number").map(str::to_owned)
    };
    with_decimal_comma(&number(&BELOW).or_else(|| number(&NUMBER))?)
}

/// "1,3" is how half the people here write 1.3.
fn with_decimal_comma(written: &str) -> Option<Decimal> {
    decimal(&written.replace(',', "."))
}

/// The distance from the edge, as written; `None` when none was asked for.
fn edge_percent(request: &str) -> Option<Decimal> {
    match EDGE.captures(request)?.name("percent") {
        Some(written) => with_decimal_comma(written),
        None => Some(DEFAULT_EDGE_PERCENT),
    }
}

fn price_intent(request: &str) -> AlertIntent {
    let bitcoin = asset(request).is_some_and(|asset| asset.name("btc").is_some());
    AlertIntent {
        asset: Some(if bitcoin { "BTC" } else { "ETH" }),
        direction: direction(request),
        level: level(request),
        ..AlertIntent::new(AlertKind::Price)
    }
}

/// The first BTC or ETH named as a coin, not "ethereum" named as a chain.
fn asset(request: &str) -> Option<Captures<'_>> {
    let is_chain = |asset: &Captures| {
        asset.as_str().to_lowercase() == "ethereum" && CHAIN_BEFORE.is_match(asset.before())
    };
    ASSET
        .captures_all(request)
        .into_iter()
        .find(|asset| !is_chain(asset))
}

/// Above or below: the word nearest before the level, else the first one.
fn direction(request: &str) -> Option<PriceDirection> {
    let marks_of = |pattern: &Pattern, direction| {
        let found = pattern.captures_all(request);
        let starts: Vec<_> = found.iter().map(|m| (m.start(), direction)).collect();
        starts
    };
    let mut marks = marks_of(&ABOVE, PriceDirection::Above);
    marks.extend(marks_of(&BELOW_PRICE, PriceDirection::Below));
    marks.sort_by_key(|(start, _)| *start);
    let level = level_match(request).map_or(0, |level| level.start());
    let nearest = marks.iter().rev().find(|(start, _)| *start < level);
    nearest.or(marks.first()).map(|(_, direction)| *direction)
}

fn level_match(request: &str) -> Option<Captures<'_>> {
    LEVEL.captures_from(request, asset(request).map_or(0, |asset| asset.end()))
}

/// The first level after the asset, in dollars: "100k" is 100000.
fn level(request: &str) -> Option<Decimal> {
    let found = level_match(request)?;
    let amount = parse_amount(found.name("number")?)?;
    let thousands = found.name("mult").is_some();
    amount.checked_mul(if thousands {
        Decimal::ONE_THOUSAND
    } else {
        Decimal::ONE
    })
}

/// A number as either notation writes it: 2.500 and 2,500 are both 2500.
///
/// With both marks the last one is the decimal point. With one, it groups thousands when the group
/// after it is three digits (or it repeats), and is the decimal point otherwise, so "1,5" and "1.5"
/// are one and a half.
pub fn parse_amount(written: &str) -> Option<Decimal> {
    let marks = ['.', ','];
    if written.contains('.') && written.contains(',') {
        let (whole, fraction) = written.rsplit_once(marks)?;
        return decimal(&format!("{}.{fraction}", whole.replace(marks, "")));
    }
    let parts: Vec<_> = written.split(marks).collect();
    match parts.as_slice() {
        [whole, fraction] if pytext::len(fraction) != 3 => decimal(&format!("{whole}.{fraction}")),
        parts => decimal(&parts.concat()),
    }
}

fn decimal(text: &str) -> Option<Decimal> {
    ascii_digits(text).parse().ok()
}

fn chain(text: &str) -> Option<&'static str> {
    let named = CHAIN.captures(text)?.name("chain")?.to_lowercase();
    Some(match named.as_str() {
        "base" => "base",
        "arbitrum" | "arb" => "arbitrum",
        _ => "ethereum",
    })
}

fn token_id(text: &str) -> Option<String> {
    let written = ascii_digits(TOKEN_ID.captures(text)?.name("id")?).into_owned();
    let digits = written.trim_start_matches('0');
    Some(if digits.is_empty() { "0" } else { digits }.to_owned())
}
