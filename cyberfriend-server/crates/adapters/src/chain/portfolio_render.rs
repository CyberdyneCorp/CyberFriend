//! A portfolio as Discord markdown, figures only, in the asker's language.
//!
//! Shown verbatim: the first line is a header the citation already carries and is dropped, and
//! everything after it is exactly what the person reads. No model writes a number here.
//!
//! The language is the question's: the verbatim path has no synthesizer to put an answer into
//! Portuguese, so the adapter does it.
//!
//! Addresses are not printed. A saved wallet is shown only in a DM, and this answer can be given in a
//! channel; several wallets are told apart by their last four characters, which the owner recognises
//! and nobody else can look up.
use std::{collections::BTreeSet, sync::LazyLock};

use cyberfriend_core::{
    app::{
        currency::{Conversion, beside, portuguese_digits, rate_lines},
        language::{Language, detect},
    },
    pydecimal::PyDecimal,
    pytext,
};
use indexmap::IndexMap;
use regex::Regex;

use super::{
    portfolio::{ChainPortfolio, Held, Section, Total, WalletPortfolio, total},
    positions_render::{amount, dust_usd},
};

/// Wallet balances named on a chain's line; the rest are counted.
const MAX_LISTED: usize = 4;

/// Words of a portfolio question that `detect` does not count. "quanto eu tenho no total?" has no
/// function word it knows, and must still be answered in Portuguese.
static PORTUGUESE_ASK: LazyLock<Regex> = LazyLock::new(|| {
    let words = r"quanto|tenho|patrim[oô]nio|portf[oó]lio|carteira|no\s+total|ao\s+todo";
    Regex::new(&format!(r"(?i)\b(?:{words})\b")).expect("valid pattern")
});

/// Portuguese or English, never unknown: every line is fixed text.
pub fn portfolio_language(question: &str) -> Language {
    match detect(question) {
        Language::Unknown if PORTUGUESE_ASK.is_match(question) => Language::Portuguese,
        Language::Unknown => Language::English,
        known => known,
    }
}

/// The phrasing and number format of one language.
struct Words<'a> {
    portuguese: bool,
    /// The asker's preferred currency, added beside every dollar figure.
    conversion: Option<&'a Conversion>,
}

impl Words<'_> {
    fn either(&self, english: impl Into<String>, portuguese: impl Into<String>) -> String {
        if self.portuguese {
            portuguese.into()
        } else {
            english.into()
        }
    }

    fn usd(&self, value: &PyDecimal) -> String {
        let figure = self.figure(value.grouped(2));
        let second = beside(self.conversion, value);
        self.either(
            format!("${figure}{second}"),
            format!("US$ {figure}{second}"),
        )
    }

    fn figure(&self, figure: String) -> String {
        if self.portuguese {
            portuguese_digits(&figure)
        } else {
            figure
        }
    }

    /// A subtotal, which is a lower bound when something could not be read.
    fn subtotal(&self, value: &PyDecimal, complete: bool) -> String {
        let usd = self.usd(value);
        if complete {
            return usd;
        }
        self.either(format!("at least {usd}"), format!("pelo menos {usd}"))
    }

    fn section(&self, section: Section) -> String {
        match section {
            Section::Wallet => self.either("wallet balances", "saldo da carteira"),
            Section::Liquidity => "Uniswap".into(),
            Section::Lending => "Aave".into(),
        }
    }

    fn unread(&self, section: Section, reason: &str) -> String {
        let section = self.section(section);
        let translated = match reason {
            "timed out" => "tempo esgotado",
            "could not be reached" => "sem resposta",
            other => other,
        };
        self.either(
            format!("  ⚠️ Not read: {section} ({reason})"),
            format!("  ⚠️ Não lido: {section} ({translated})"),
        )
    }
}

// --- the answer ---------------------------------------------------------------

pub fn render_portfolio(
    wallets: &[WalletPortfolio],
    language: Language,
    conversion: Option<&Conversion>,
) -> String {
    let words = Words {
        portuguese: language == Language::Portuguese,
        conversion,
    };
    // The header is dropped from the body but quoted by the citation footer, which is posted too: it
    // names wallets the same way the body does.
    let tail = |w: &WalletPortfolio| format!("…{}", pytext::tail(&w.address, 4));
    let who: Vec<String> = wallets.iter().map(tail).collect();
    let who = who.join(", ");
    let mut lines = vec![words.either(
        format!("Portfolio for {who}"),
        format!("Portfólio de {who}"),
    )];
    for wallet in wallets {
        lines.push(String::new());
        if wallets.len() > 1 {
            lines.push(wallet_heading(wallet, &words));
        }
        lines.extend(chain_lines(&wallet.chains, &words));
    }
    lines.push(String::new());
    lines.push(headline(&total(wallets), &words));
    lines.extend(footer(wallets, &words));
    lines.join("\n")
}

fn wallet_heading(wallet: &WalletPortfolio, words: &Words) -> String {
    let subtotal = total(std::slice::from_ref(wallet));
    let usd = words.subtotal(&subtotal.usd, subtotal.complete());
    let tail = pytext::tail(&wallet.address, 4);
    words.either(
        format!("__Wallet …{tail}__ — {usd}"),
        format!("__Carteira …{tail}__ — {usd}"),
    )
}

/// Chains by value, largest first; chains holding nothing share one line.
fn chain_lines(chains: &[ChainPortfolio], words: &Words) -> Vec<String> {
    let (empty, mut held): (Vec<_>, Vec<_>) = chains.iter().partition(|c| c.is_empty());
    held.sort_by_key(|c| std::cmp::Reverse(c.usd()));
    let mut lines: Vec<String> = held
        .into_iter()
        .flat_map(|c| chain_block(c, words))
        .collect();
    if !empty.is_empty() {
        let name = |c: &&ChainPortfolio| format!("**{}**", c.chain().name);
        let names: Vec<String> = empty.iter().map(name).collect();
        let nothing = words.either("nothing held", "nada");
        lines.push(format!("{} — {nothing}", names.join(", ")));
    }
    lines
}

fn chain_block(chain: &ChainPortfolio, words: &Words) -> Vec<String> {
    let unreadable = chain.unreadable();
    let usd = words.subtotal(&chain.usd(), unreadable.is_empty());
    let mut lines = vec![format!("**{}** — {usd}", chain.chain().name)];
    if !chain.wallet.holdings.is_empty() {
        let label = words.either("Wallet", "Carteira");
        let usd = words.usd(&chain.wallet_usd());
        let items = holdings(&chain.wallet.holdings, words);
        lines.push(format!("  {label} {usd} · {items}"));
    }
    if !chain.liquidity.positions.is_empty() {
        lines.push(liquidity_line(chain, words));
    }
    if chain.lending.unreachable.is_empty() && !chain.lending.is_empty() {
        lines.push(lending_line(chain, words));
    }
    lines.extend(chain.liquidity.notes.iter().map(|n| format!("  _{n}._")));
    let unread = |(section, reason): (Section, &str)| words.unread(section, reason);
    lines.extend(unreadable.into_iter().map(unread));
    lines
}

/// The balances worth naming, most valuable first; dust is summed, not named.
fn holdings(holdings: &[Held], words: &Words) -> String {
    let worth_naming = |h: &&Held| h.usd().is_none_or(|usd| usd >= dust_usd());
    let mut shown: Vec<&Held> = holdings.iter().filter(worth_naming).collect();
    // An unpriced balance sorts last.
    shown.sort_by_key(|h| std::cmp::Reverse(h.usd()));
    let named = shown.iter().take(MAX_LISTED);
    let mut items: Vec<String> = named
        .map(|h| format!("{} {}", words.figure(amount(&h.amount)), h.symbol))
        .collect();
    if shown.len() > MAX_LISTED {
        let count = shown.len() - MAX_LISTED;
        items.push(words.either(format!("+{count} more"), format!("+{count} outros")));
    }
    if items.is_empty() {
        return words.usd(&PyDecimal::zero());
    }
    items.join(", ")
}

fn liquidity_line(chain: &ChainPortfolio, words: &Words) -> String {
    let positions = &chain.liquidity.positions;
    let usd = words.usd(&chain.liquidity_usd());
    let fees = chain.fees_usd();
    let fees = if fees >= dust_usd() {
        let usd = words.usd(&fees);
        words.either(
            format!(" (incl. {usd} uncollected fees)"),
            format!(" (inclui {usd} em taxas não coletadas)"),
        )
    } else {
        String::new()
    };
    let count = match positions.len() {
        1 => words.either("1 Uniswap position", "1 posição na Uniswap"),
        count => words.either(
            format!("{count} Uniswap positions"),
            format!("{count} posições na Uniswap"),
        ),
    };
    let in_range = positions.iter().filter(|p| p.in_range()).count();
    words.either(
        format!("  Liquidity {usd}{fees} · {count}, {in_range} in range"),
        format!("  Liquidez {usd}{fees} · {count}, {in_range} na faixa"),
    )
}

fn lending_line(chain: &ChainPortfolio, words: &Words) -> String {
    let assets = || chain.lending.assets.iter();
    let supplied: PyDecimal = assets()
        .filter_map(|a| Some(&a.supplied * a.usd_price.as_ref()?))
        .sum();
    let borrowed: PyDecimal = assets()
        .filter_map(|a| Some(&a.borrowed * a.usd_price.as_ref()?))
        .sum();
    let health = chain.lending.health_factor.as_ref();
    let health = health.map(|factor| format!(" · HF {}", words.figure(factor.fixed(2))));
    let health = health.unwrap_or_default();
    let net = words.usd(&chain.lending_net_usd());
    let (supplied, borrowed) = (words.usd(&supplied), words.usd(&borrowed));
    words.either(
        format!("  Aave net {net} · {supplied} supplied − {borrowed} borrowed{health}"),
        format!("  Aave líquido {net} · {supplied} depositados − {borrowed} emprestados{health}"),
    )
}

fn headline(grand: &Total, words: &Words) -> String {
    let usd = words.usd(&grand.usd);
    if grand.complete() {
        return format!("**Total ≈ {usd}**");
    }
    let mut by_chain: IndexMap<&str, Vec<String>> = IndexMap::new();
    for (chain, section) in &grand.missing {
        let sections = by_chain.entry(chain.name).or_default();
        sections.push(words.section(*section));
    }
    let one = |(name, sections): (&&str, &Vec<String>)| format!("{name} ({})", sections.join(", "));
    let missing: Vec<String> = by_chain.iter().map(one).collect();
    let missing = missing.join("; ");
    words.either(
        format!("**At least {usd}** — not read: {missing}"),
        format!("**Pelo menos {usd}** — não lido: {missing}"),
    )
}

const EXCLUDED_EN: &str = "_Not included: tokens other than USDC, USDT, DAI, WETH and each chain's \
    Aave v3 assets; other exchanges and protocols (Aerodrome, SushiSwap, Uniswap v2 LP tokens); \
    other Aave markets._";
const EXCLUDED_PT: &str = "_Não incluído: tokens além de USDC, USDT, DAI, WETH e dos ativos do Aave \
    v3 de cada rede; outras exchanges e protocolos (Aerodrome, SushiSwap, tokens de LP da Uniswap \
    v2); outros mercados do Aave._";
const DETAILS_EN: &str =
    "_Ask \"details of my pools\" or \"my Aave positions\" for each position._";
const DETAILS_PT: &str = "_Pergunte \"detalhes das minhas pools\" ou \"minhas posições no Aave\" \
    para ver cada posição._";

fn footer(wallets: &[WalletPortfolio], words: &Words) -> Vec<String> {
    let chains = || wallets.iter().flat_map(|w| &w.chains);
    let mut lines = Vec::new();
    let unpriced: BTreeSet<String> = chains().flat_map(ChainPortfolio::unpriced).collect();
    if !unpriced.is_empty() {
        let items = unpriced.into_iter().collect::<Vec<_>>().join(", ");
        lines.push(words.either(
            format!("_No market price, so not counted: {items}._"),
            format!("_Sem preço de mercado, então não somado: {items}._"),
        ));
    }
    lines.push(words.either(EXCLUDED_EN, EXCLUDED_PT));
    let sources = chains().map(|c| &*c.wallet.fallback_source);
    let sources: BTreeSet<&str> = sources.filter(|source| !source.is_empty()).collect();
    let fallback = if sources.is_empty() {
        String::new()
    } else {
        let source = sources.into_iter().collect::<Vec<_>>().join("/");
        words.either(
            format!(", ETH from {source} where the oracle did not answer"),
            format!(", ETH pela {source} onde o oráculo não respondeu"),
        )
    };
    lines.push(words.either(
        format!("_Prices: each chain's Aave oracle{fallback}._"),
        format!("_Preços: oráculo do Aave de cada rede{fallback}._"),
    ));
    if chains().any(|c| !c.liquidity.positions.is_empty() || !c.lending.is_empty()) {
        lines.push(words.either(DETAILS_EN, DETAILS_PT));
    }
    lines.extend(rate_lines(words.conversion));
    lines
}
