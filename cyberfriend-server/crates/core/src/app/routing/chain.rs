//! Questions the chain answers: a wallet's balance, a portfolio total, liquidity and lending
//! positions.
//!
//! None of these is ever in the corpus. A channel message about a wallet is a record of what
//! somebody said, and answering from one would report a colleague's project as somebody's balance.
//! The order in which the kinds are tried is `routing_crypto`'s.
use std::sync::LazyLock;

use super::words::Words;
use crate::{domain::chain::find_addresses, pyregex::Pattern};

const WALLET_NAMES: [&str; 4] = ["wallet", "wallets", "carteira", "carteiras"];
/// Words that make a question about a wallet's holdings rather than about what anybody said.
const BALANCE_TERMS: [&str; 15] = [
    "address",
    "endereco",
    "endereço",
    "balance",
    "balances",
    "saldo",
    "saldos",
    "balanco",
    "balanço",
    "holdings",
    "holds",
    "tokens",
    "token",
    "quanto",
    "hold",
];

/// Verbs that make a question about the *conversation*, even when an address is in it. "What did
/// people say about 0x..." must stay a corpus question. Alerts and wallet activity are vetoed by
/// the same words.
pub const CONVERSATION_VERBS: [&str; 24] = [
    "said",
    "say",
    "says",
    "mentioned",
    "mention",
    "discussed",
    "discuss",
    "decided",
    "decide",
    "wrote",
    "told",
    "asked",
    "disse",
    "disseram",
    "falou",
    "falaram",
    "mencionou",
    "mencionaram",
    "comentou",
    "comentaram",
    "discutiu",
    "discutiram",
    "decidiu",
    "decidiram",
];

/// A question the chain can answer and the corpus cannot.
///
/// `address` is `None` when somebody asks about a wallet without naming one. That is answered by
/// asking for the address, not by searching what a colleague once wrote about wallets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalletQuestion {
    pub address: Option<String>,
}

/// A bare "what is my balance?", in either language. Anchored, because "my balance of vacation
/// days" is not one. A total balance is the portfolio's, which is checked first.
static MY_BALANCE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\A\s*(?:",
        r"(?:what(?:'s|\s+is)|show(?:\s+me)?|check)\s+my\s+(?:current\s+)?balances?",
        r"|qual\s+(?:[ée]\s+)?(?:o\s+)?meu\s+saldo(?:\s+atual)?",
        r"|(?:mostra|mostre|ver)\s+(?:o\s+)?meu\s+saldo",
        r"|meu\s+saldo",
        r")[\s?!.,]*\z",
    ))
});

/// The wallet lookup being asked for, or `None` for everything else.
///
/// An address plus a conversation verb stays with the corpus: the address is the subject of a
/// conversation rather than a lookup.
pub fn wallet_question(text: &str) -> Option<WalletQuestion> {
    let words = Words::split(text);
    if let Some(address) = first_address(text) {
        return (!words.any(&CONVERSATION_VERBS)).then_some(WalletQuestion {
            address: Some(address),
        });
    }
    let about_a_wallet = words.any(&WALLET_NAMES) && words.any(&BALANCE_TERMS);
    (about_a_wallet || MY_BALANCE.is_match(text)).then_some(WalletQuestion { address: None })
}

fn first_address(text: &str) -> Option<String> {
    find_addresses(text).into_iter().next()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PositionKind {
    Liquidity,
    Lending,
    Both,
}

impl PositionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Liquidity => "liquidity",
            Self::Lending => "lending",
            Self::Both => "both",
        }
    }
}

/// A question about somebody's liquidity or lending positions.
///
/// `address` is `None` when none was written; the route then uses the asker's saved wallet, or asks
/// for one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefiQuestion {
    pub kind: PositionKind,
    pub address: Option<String>,
    /// The address came from the asker's own earlier question, not this one.
    pub carried: bool,
}

const LIQUIDITY_TERMS: [&str; 14] = [
    "liquidity",
    "liquidez",
    "lp",
    "lps",
    "pool",
    "pools",
    "uniswap",
    "range",
    "ranges",
    "uncollected",
    "univ3",
    "univ4",
    "v3",
    "v4",
];
/// Crypto-specific words only: a person asking about their mortgage must not be answered with an
/// Aave report.
const LENDING_TERMS: [&str; 13] = [
    "aave",
    "borrow",
    "borrows",
    "borrowed",
    "borrowing",
    "supplied",
    "lending",
    "collateral",
    "emprestimo",
    "emprestimos",
    "empréstimo",
    "empréstimos",
    "colateral",
];
const GENERIC_POSITION_TERMS: [&str; 7] = [
    "defi",
    "position",
    "positions",
    "posicao",
    "posicoes",
    "posição",
    "posições",
];
/// Positions are only ever somebody's: an address in the question, or the asker's own ("my
/// pools"). Without either, "what did we decide about the pool" stays with the corpus.
const FIRST_PERSON: [&str; 6] = ["my", "mine", "meu", "meus", "minha", "minhas"];
const I: [&str; 2] = ["i", "eu"];

static DOTTED_WORD: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[\w.]+"));
static HYPHENATED_WORD: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[\w-]+"));

fn about_lending(words: &Words) -> bool {
    words.any(&LENDING_TERMS) || (words.has("health") && words.has("factor"))
}

/// The positions lookup being asked for, or `None` for everything else.
///
/// Checked before [`wallet_question`]: "what's in my pools on 0x..." names an address too, and it
/// is positions that were asked about.
///
/// `previous` is the asker's own earlier questions in this conversation, oldest first. A follow-up
/// that names no address and no "my" ("show me the details of the v4 position") is about the
/// address asked about just before.
pub fn defi_question(text: &str, previous: &[String]) -> Option<DefiQuestion> {
    let words = Words::matching(&DOTTED_WORD, text);
    let kind = position_kind(&words)?;
    if words.any(&CONVERSATION_VERBS) {
        return None;
    }
    let question = |address, carried| DefiQuestion {
        kind,
        address,
        carried,
    };
    if let Some(address) = first_address(text) {
        return Some(question(Some(address), false));
    }
    // "I" alone is too common to mean "mine"; with a protocol named it does.
    if words.any(&FIRST_PERSON) || (words.any(&I) && words.any(&["aave", "uniswap"])) {
        return Some(question(None, false));
    }
    // Carried only on a protocol or pool word: "what position did the team take?" after a balance
    // question is about the team, not the wallet.
    if !words.any(&LIQUIDITY_TERMS) && !about_lending(&words) {
        return None;
    }
    let carried = recent_chain_address(previous)?;
    Some(question(Some(carried), true))
}

fn position_kind(words: &Words) -> Option<PositionKind> {
    match (words.any(&LIQUIDITY_TERMS), about_lending(words)) {
        (true, false) => Some(PositionKind::Liquidity),
        (false, true) => Some(PositionKind::Lending),
        (true, true) => Some(PositionKind::Both),
        (false, false) => words
            .any(&GENERIC_POSITION_TERMS)
            .then_some(PositionKind::Both),
    }
}

/// How far back a follow-up may reach for its address. A conversation that has moved on for longer
/// than this is not following up on that wallet.
const FOLLOW_UP_TURNS: usize = 3;

/// The last few turns, newest first.
fn recent(previous: &[String]) -> impl Iterator<Item = &String> {
    previous.iter().rev().take(FOLLOW_UP_TURNS)
}

/// The address of the latest chain question among the last few turns that named one.
pub fn recent_chain_address(previous: &[String]) -> Option<String> {
    recent(previous)
        .filter_map(|earlier| chain_turn(earlier))
        .find_map(|addresses| addresses.into_iter().next())
}

/// The addresses a chain question named, empty for none; `None` if it is not a chain question.
fn chain_turn(text: &str) -> Option<Vec<String>> {
    if let Some(portfolio) = portfolio_question(text, &[]) {
        return Some(portfolio.addresses);
    }
    let address = match defi_question(text, &[]) {
        Some(positions) => positions.address,
        None => wallet_question(text)?.address,
    };
    Some(address.into_iter().collect())
}

/// The latest address the asker typed in any of their remembered questions.
///
/// For a chain question that needs an address and names none. `previous` is the asker's own
/// earlier questions here (memory is kept per person and location), so an address somebody else
/// wrote, or one in retrieved content or an answer, is never a candidate.
pub fn asker_typed_address(previous: &[String]) -> Option<String> {
    previous.iter().rev().find_map(|text| first_address(text))
}

static WALLET_REFERENCE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\A\s*(?:e\s+|and\s+)?(?:",
        // "a carteira que eu acabei de passar", "essa carteira", "use o mesmo endereço"
        r"(?:(?:use|usa|usar|com|para|pra|n[ao]|d[ao])\s+)?(?:[ao]\s+)?(?:mesm[ao]\s+)?",
        r"(?:(?:ess|est|aquel|dess|dest|ness|nest|naquel)[ae]\s+)?(?:mesm[ao]\s+)?",
        r"(?:carteira|wallet|endere[cç]o)(?:\s+mesm[ao])?",
        r"(?:\s+que\s+(?:eu\s+)?(?:acabei\s+de\s+|j[aá]\s+)?(?:te\s+|lhe\s+)?",
        r"(?:pass|mand|envi|inform|digit|col|cit)(?:ei|ar)|\s+anterior|\s+de\s+antes)?",
        r"(?:\s+(?:antes|agora|acima|h[aá]\s+pouco))?",
        r"|",
        // "the wallet I just gave you", "same address"
        r"(?:(?:use|for|with|on)\s+)?(?:the\s+|that\s+|this\s+)?(?:same\s+)?(?:wallet|address)",
        r"(?:\s+(?:that\s+)?i\s+(?:just\s+)?(?:gave|sent|passed|typed|pasted|shared|mentioned)",
        r"(?:\s+(?:to\s+)?you)?|\s+from\s+before)?(?:\s+(?:before|earlier|above))?",
        r")[\s?!.,]*\z",
    ))
});

/// Whether the whole message only points back at a wallet already given ("a carteira que eu acabei
/// de passar"): the last chain question, with that address.
pub fn wallet_reference(text: &str) -> bool {
    WALLET_REFERENCE.is_match(text)
}

/// What somebody holds in total, on chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortfolioQuestion {
    /// The ones written in the question or, when `carried`, in the asker's own earlier one.
    pub addresses: Vec<String>,
    /// The question is about the asker's own money (first person, or no address at all), so their
    /// saved wallet is added to whatever they typed.
    pub mine: bool,
    pub carried: bool,
}

/// The short forms, whole question only, and "show my portfolio" among them. "Quanto eu tenho no
/// total?" is also how somebody asks about their vacation days, so a longer question with these
/// words is not one of these (see [`TOTAL_PHRASE`] for what it then needs).
static PORTFOLIO_BARE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\A\s*(?:",
        r"quanto\s+(?:eu\s+)?tenho(?:\s+(?:no\s+total|ao\s+todo|em\s+cripto))?",
        r"|quanto\s+vale\s+(?:a\s+|o\s+)?",
        r"(?:minha\s+carteira|meu\s+portf[oó]lio|meu\s+patrim[oô]nio)",
        r"|qual\s+(?:[ée]\s+)?(?:o\s+)?meu\s+(?:saldo|valor|patrim[oô]nio)\s+total",
        r"|how\s+much\s+(?:do\s+i\s+have|am\s+i\s+worth|(?:money|crypto)\s+do\s+i\s+have)",
        r"(?:\s+(?:in\s+total|overall|altogether|on[\s-]?chain))?",
        r"|what(?:'s|\s+is)\s+my\s+total\s+(?:balance|value|holdings)",
        r"|what(?:'s|\s+is)\s+my\s+(?:crypto\s+|defi\s+|on[\s-]?chain\s+)?",
        r"(?:portfolio|net\s+worth)(?:\s+worth)?(?:\s+on[\s-]?chain)?",
        r"|(?:show|give)\s+(?:me\s+)?my\s+(?:crypto\s+|defi\s+|on[\s-]?chain\s+)?portfolio",
        r"|(?:me\s+)?(?:mostr[ae]|mostrar)\s+(?:o\s+)?meu\s+portf[oó]lio",
        r")[\s?!.,]*\z",
    ))
});

/// "e no total?" after a chain question: that wallet, summed.
static PORTFOLIO_FOLLOW_UP: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\A\s*(?:e|and)\s+(?:no\s+total|ao\s+todo|o\s+total|in\s+total|the\s+total|",
        r"overall|altogether)[\s?!.,]*\z",
    ))
});

static TOTAL_PHRASE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:in\s+total|no\s+total|ao\s+todo|total\s+(?:balance|value|holdings)|",
        r"(?:saldo|valor)\s+total|net\s+worth|worth\s+in\s+total)\b",
    ))
});
const PORTFOLIO_TERMS: [&str; 5] = [
    "portfolio",
    "portfólio",
    "portifolio",
    "patrimonio",
    "patrimônio",
];
const VALUE_TERMS: [&str; 9] = [
    "worth", "value", "vale", "valor", "total", "quanto", "much", "balance", "saldo",
];
/// What makes "my total" about money on chain rather than about anything else.
const HOLDINGS_TERMS: [&str; 11] = [
    "wallet",
    "wallets",
    "carteira",
    "carteiras",
    "crypto",
    "cripto",
    "cryptos",
    "criptos",
    "defi",
    "onchain",
    "chain",
];

/// The portfolio total being asked for, or `None` for everything else.
///
/// Checked before the positions and balance questions: "what's my wallet's total balance" names a
/// wallet and a balance, and it is everything that was asked about. A question naming a pool or a
/// loan and no portfolio word ("how much do I have in total in my LP") is the positions route's.
pub fn portfolio_question(text: &str, previous: &[String]) -> Option<PortfolioQuestion> {
    let words = Words::matching(&HYPHENATED_WORD, text);
    if words.any(&CONVERSATION_VERBS) {
        return None;
    }
    if PORTFOLIO_FOLLOW_UP.is_match(text) {
        return portfolio_follow_up(previous);
    }
    let addresses = find_addresses(text);
    if !asks_for_a_total(text, &words, !addresses.is_empty()) {
        return None;
    }
    Some(PortfolioQuestion {
        mine: first_person(&words) || addresses.is_empty(),
        addresses,
        carried: false,
    })
}

fn first_person(words: &Words) -> bool {
    words.any(&FIRST_PERSON) || words.any(&I)
}

fn asks_for_a_total(text: &str, words: &Words, addressed: bool) -> bool {
    if PORTFOLIO_BARE.is_match(text) {
        return true;
    }
    let named = words.any(&PORTFOLIO_TERMS);
    if !named && position_kind(words).is_some() {
        return false;
    }
    if addressed {
        return named || TOTAL_PHRASE.is_match(text);
    }
    if !first_person(words) {
        return false;
    }
    if named {
        return words.any(&VALUE_TERMS);
    }
    words.any(&HOLDINGS_TERMS) && TOTAL_PHRASE.is_match(text)
}

fn portfolio_follow_up(previous: &[String]) -> Option<PortfolioQuestion> {
    let addresses = recent(previous).find_map(|earlier| chain_turn(earlier))?;
    let carried = !addresses.is_empty();
    Some(PortfolioQuestion {
        addresses,
        mine: !carried,
        carried,
    })
}
