//! What a wallet did on one chain, classified from explorer rows without a model.
//!
//! Rows are grouped by transaction, and each transaction's legs -- what moved in or out of the
//! wallet, and with whom -- decide what it was, in this order:
//!
//! 1. **Liquidity**: a Uniswap position NFT moved, or the position manager was called or paid. Open,
//!    add, remove or collect from the multicall's inner calls when the wallet sent it; from the flows
//!    otherwise.
//! 2. **Lending**: an Aave aToken or debt token moved. Amounts are the underlying's, because an
//!    aToken mint includes accrued interest.
//! 3. **Swap**: one asset out and a different one in.
//! 4. **Sent / received**: everything left, with the full counterparty.
//! 5. **Other**: a transaction the wallet sent that moved nothing, named by its method, never by a
//!    guess.
//!
//! What is hidden, by rule and counted, because address poisoning is in the real data: a token nobody
//! listed in a transaction the wallet did not send, a zero-value transfer, and a deposit from a third
//! party worth under a cent. A hidden row whose counterparty shares its first and last four
//! characters with a real one is a lookalike, and the answer warns about it.
//!
//! A payment to a plain address inside a larger transaction is shown as its own transfer. It is not
//! called a fee: nothing on chain says it is one.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use anyhow::Context as _;
use chrono::{DateTime, Utc};
use cyberfriend_core::pydecimal::{Context, PyDecimal};
use indexmap::IndexMap;
use regex::Regex;
use serde_json::Value;

use super::{
    aave::{Wrapper, Wrapping},
    activity_explorer::{MULTICALL, Row, moment},
    deployments::NATIVE,
    positions::TokenInfo,
    positions_render::dust_usd,
    tokens::Chain,
};

const ETHER_DECIMALS: i64 = 18;

/// How much of each end a poisoned address copies: what a wallet shows.
const LOOKALIKE_CHARS: usize = 4;

/// Past this an exponent is not a token's.
const MAX_TOKEN_DECIMALS: i64 = 9_999;

pub type Prices = BTreeMap<String, PyDecimal>;

/// The inner calls of a multicall, by transaction hash.
pub type Selectors = BTreeMap<String, BTreeSet<String>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Liquidity,
    Lending,
    Swap,
    Sent,
    Received,
    Other,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Liquidity => "liquidity",
            Self::Lending => "lending",
            Self::Swap => "swap",
            Self::Sent => "sent",
            Self::Received => "received",
            Self::Other => "other",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HiddenReason {
    Unsolicited,
    ZeroValue,
    Dust,
}

/// A hidden row: why, and with whom it was.
type HiddenRow = (HiddenReason, String);

/// One movement into (+) or out of (-) the wallet, in whole units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leg {
    pub token: String,
    pub symbol: String,
    pub amount: PyDecimal,
    pub counterparty: String,
    /// Set for an aToken or a debt token.
    pub wrapper: Option<Wrapper>,
    /// The counterparty is a contract, or the zero address of a mint or burn.
    pub to_contract: bool,
    /// The token is one this deployment recognises (named, or an Aave asset).
    pub known: bool,
}

impl Leg {
    /// The asset behind the leg: the underlying for an Aave token.
    pub fn asset(&self) -> &str {
        let wrapper = self.wrapper.as_ref();
        wrapper.map_or(&self.token, |w| &w.underlying.address)
    }
}

/// One thing a lending transaction did: "supplied 0.02 ETH".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub verb: &'static str,
    pub amount: PyDecimal,
    pub symbol: String,
    pub asset: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    pub at: DateTime<Utc>,
    pub kind: Kind,
    pub legs: Vec<Leg>,
    /// Liquidity: open, add, remove, collect, withdrawal or change. Other: the method name or
    /// selector.
    pub detail: String,
    pub parts: Vec<Part>,
    /// For a transaction that moved nothing: the contract it called.
    pub called: String,
    pub token_id: String,
}

impl Action {
    pub fn new(at: DateTime<Utc>, kind: Kind, legs: Vec<Leg>) -> Self {
        Self {
            at,
            kind,
            legs,
            detail: String::new(),
            parts: Vec::new(),
            called: String::new(),
            token_id: String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hidden {
    pub unsolicited: usize,
    pub zero_value: usize,
    pub dust: usize,
    /// Of the hidden rows, those whose counterparty imitates a real one.
    pub lookalike: usize,
}

impl Hidden {
    pub fn total(&self) -> usize {
        self.unsolicited + self.zero_value + self.dust
    }
}

/// One chain's answer, or why it could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainActivity {
    pub chain: Chain,
    pub actions: Vec<Action>,
    pub gas: PyDecimal,
    pub gas_transactions: usize,
    pub relayed: usize,
    pub hidden: Hidden,
    pub truncated: bool,
    pub unreachable: Option<String>,
    /// The explorer only knows the chain up to here, and the window runs past it: later activity is
    /// missing, not absent.
    pub stale_until: Option<DateTime<Utc>>,
    /// USD per whole token, now, by token address (native ether included).
    pub prices: Prices,
    /// `false` when Aave's tokens could not be read, so its actions may be hidden.
    pub wrappers_known: bool,
}

impl ChainActivity {
    pub fn new(chain: Chain) -> Self {
        Self {
            chain,
            actions: Vec::new(),
            gas: PyDecimal::zero(),
            gas_transactions: 0,
            relayed: 0,
            hidden: Hidden::default(),
            truncated: false,
            unreachable: None,
            stale_until: None,
            prices: Prices::new(),
            wrappers_known: true,
        }
    }
}

/// What this deployment knows about one chain's contracts and tokens.
#[derive(Clone, Debug)]
pub struct Recognised {
    pub tokens: BTreeMap<String, TokenInfo>,
    pub wrappers: BTreeMap<String, Wrapper>,
    pub position_managers: BTreeSet<String>,
    pub weth: String,
    pub native_symbol: String,
    pub wrappers_known: bool,
}

/// Everything the rows say about one transaction, before it is judged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transaction {
    pub hash: String,
    pub at: DateTime<Utc>,
    pub sent: bool,
    pub fee: PyDecimal,
    pub method: String,
    pub called: Vec<String>,
    pub legs: Vec<Leg>,
    pub minted_nft: String,
    pub moved_nft: bool,
    pub hidden: Vec<HiddenRow>,
}

impl Transaction {
    fn new(hash: String, at: DateTime<Utc>) -> Self {
        Self {
            hash,
            at,
            sent: false,
            fee: PyDecimal::zero(),
            method: String::new(),
            called: Vec::new(),
            legs: Vec::new(),
            minted_nft: String::new(),
            moved_nft: false,
            hidden: Vec::new(),
        }
    }
}

// --- reading rows -------------------------------------------------------------

static PLAIN_SYMBOL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[A-Za-z0-9.$+-]{1,16}\z").expect("valid pattern"));
static PLAIN_METHOD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[A-Za-z0-9_]{1,64}\z").expect("valid pattern"));

/// The explorer's symbol if it is plain, else "" (rendered as unlisted).
///
/// A token symbol is whatever the contract's author wrote: a token that joins the wallet's own
/// transaction could otherwise put markdown, such as a masked link, into a reply the bot posts
/// verbatim.
pub fn plain_symbol(raw: &str) -> &str {
    if PLAIN_SYMBOL.is_match(raw) { raw } else { "" }
}

/// The explorer's method name or selector if it is plain, else "".
pub fn plain_method(raw: &str) -> &str {
    if PLAIN_METHOD.is_match(raw) { raw } else { "" }
}

/// A field as text: "" for one that is missing, null or not a scalar.
fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

/// The rows grouped by transaction, newest first, as the explorer lists them.
pub fn transactions(
    rows: &[Row],
    wallet: &str,
    known: &Recognised,
) -> anyhow::Result<Vec<Transaction>> {
    let wallet = wallet.to_lowercase();
    let mut grouped: IndexMap<String, Transaction> = IndexMap::new();
    for row in rows {
        let hash = text(row.get("hash")).to_lowercase();
        if !grouped.contains_key(&hash) {
            let at = moment(&text(row.get("timestamp"))).context("a row without a time")?;
            grouped.insert(hash.clone(), Transaction::new(hash.clone(), at));
        }
        read_row(&mut grouped[&hash], row, &wallet, known)?;
    }
    Ok(grouped.into_values().collect())
}

fn read_row(
    tx: &mut Transaction,
    row: &Row,
    wallet: &str,
    known: &Recognised,
) -> anyhow::Result<()> {
    match row.get("type").and_then(Value::as_str) {
        Some("ERC-20") => token_row(tx, row, wallet, known),
        Some("ERC-721" | "ERC-1155" | "ERC-404") => {
            nft_row(tx, row, wallet, known);
            Ok(())
        }
        _ => native_row(tx, row, wallet, known),
    }
}

fn native_row(
    tx: &mut Transaction,
    row: &Row,
    wallet: &str,
    known: &Recognised,
) -> anyhow::Result<()> {
    let (sender, receiver) = (party(row, "from"), party(row, "to"));
    let sends = sender == wallet;
    let internal = row
        .get("internal_transaction_index")
        .is_some_and(|index| !index.is_null());
    if sends && !internal {
        // Only here is the fee the wallet's: on a relayed, internal or token row it is somebody
        // else's gas.
        tx.sent = true;
        tx.fee = &tx.fee + &units(row.get("fee"), ETHER_DECIMALS)?;
        tx.method = plain_method(&text(row.get("method"))).into();
    }
    if sends && !receiver.is_empty() && receiver != wallet {
        tx.called.push(receiver.clone());
    }
    let value = units(row.get("value"), ETHER_DECIMALS)?;
    if value.is_zero() || sender == receiver {
        return Ok(());
    }
    let (amount, counterparty, side) = if sends {
        (-&value, receiver, "to")
    } else if receiver == wallet {
        (value, sender, "from")
    } else {
        return Ok(());
    };
    tx.legs.push(Leg {
        token: NATIVE.into(),
        symbol: known.native_symbol.clone(),
        amount,
        counterparty,
        wrapper: None,
        to_contract: is_contract(row, side),
        known: true,
    });
    Ok(())
}

fn token_row(
    tx: &mut Transaction,
    row: &Row,
    wallet: &str,
    known: &Recognised,
) -> anyhow::Result<()> {
    let (sender, receiver) = (party(row, "from"), party(row, "to"));
    let outgoing = sender == wallet;
    let (counterparty, side) = if outgoing {
        (receiver, "to")
    } else {
        (sender, "from")
    };
    let amount = units(field(row, "total", "value"), token_decimals(row)?)?;
    if amount.is_zero() {
        tx.hidden.push((HiddenReason::ZeroValue, counterparty));
        return Ok(());
    }
    let token = text(field(row, "token", "address_hash")).to_lowercase();
    let wrapper = known.wrappers.get(&token).cloned();
    let info = known.tokens.get(&token);
    let listed = wrapper.as_ref().map(|w| &w.underlying).or(info);
    let symbol = listed.map_or_else(
        || plain_symbol(&text(field(row, "token", "symbol"))).to_owned(),
        |listed| listed.symbol.clone(),
    );
    tx.legs.push(Leg {
        known: listed.is_some(),
        token,
        symbol,
        amount: if outgoing { -&amount } else { amount },
        counterparty,
        wrapper,
        to_contract: is_contract(row, side),
    });
    Ok(())
}

fn nft_row(tx: &mut Transaction, row: &Row, wallet: &str, known: &Recognised) {
    let token = text(field(row, "token", "address_hash")).to_lowercase();
    let sender = party(row, "from");
    if !known.position_managers.contains(&token) {
        tx.hidden.push((HiddenReason::Unsolicited, sender));
        return;
    }
    tx.moved_nft = true;
    if sender == NATIVE && party(row, "to") == wallet {
        tx.minted_nft = text(field(row, "total", "token_id"));
    }
}

fn field<'a>(row: &'a Row, outer: &str, inner: &str) -> Option<&'a Value> {
    row.get(outer)?.get(inner)
}

fn party(row: &Row, side: &str) -> String {
    text(field(row, side, "hash")).to_lowercase()
}

fn is_contract(row: &Row, side: &str) -> bool {
    let flagged = field(row, side, "is_contract").and_then(Value::as_bool);
    party(row, side) == NATIVE || flagged.unwrap_or(false)
}

fn token_decimals(row: &Row) -> anyhow::Result<i64> {
    let decimals = text(field(row, "total", "decimals"));
    if decimals.is_empty() {
        return Ok(0);
    }
    let decimals = decimals.parse().context("a token without decimals")?;
    anyhow::ensure!(
        (0..=MAX_TOKEN_DECIMALS).contains(&decimals),
        "a token with impossible decimals"
    );
    Ok(decimals)
}

fn units(raw: Option<&Value>, decimals: i64) -> anyhow::Result<PyDecimal> {
    let raw = text(raw);
    if raw.is_empty() {
        return Ok(PyDecimal::zero());
    }
    let raw: PyDecimal = raw.parse().context("a row with an unreadable amount")?;
    Ok(raw / Context::DEFAULT.powi(&PyDecimal::from(10), decimals))
}

/// The assets to price: every recognised leg's, Aave's as the underlying.
pub fn assets_moved(txs: &[Transaction]) -> BTreeSet<String> {
    let shown = |tx: &Transaction, leg: &Leg| leg.known || tx.sent;
    txs.iter()
        .flat_map(|tx| tx.legs.iter().filter(move |leg| shown(tx, leg)))
        .map(|leg| leg.asset().to_owned())
        .collect()
}

// --- judging transactions -----------------------------------------------------

/// Uniswap v3 position manager calls, by selector and by the method name the explorer gives a
/// verified contract. Checked in this order: a removal always carries a collect, so collect alone
/// means fees only.
const POSITION_CALLS: [(&str, [&str; 2]); 4] = [
    ("open", ["0x88316456", "mint"]),
    ("remove", ["0x0c49ccbe", "decreaseliquidity"]),
    ("add", ["0x219f5d17", "increaseliquidity"]),
    ("collect", ["0xfc6f7865", "collect"]),
];

/// Whether a position manager multicall the wallet sent is among these.
pub fn needs_selectors(txs: &[Transaction], known: &Recognised) -> bool {
    txs.iter().any(|tx| {
        let multicall = ["multicall", MULTICALL].contains(&&*tx.method.to_lowercase());
        let managers = &known.position_managers;
        tx.sent && multicall && tx.called.iter().any(|called| managers.contains(called))
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Judged {
    pub actions: Vec<Action>,
    pub hidden: Hidden,
    pub relayed: usize,
    pub gas: PyDecimal,
    pub gas_transactions: usize,
}

/// Every transaction's actions, what was hidden and why, and the gas paid.
pub fn judge(
    txs: &[Transaction],
    known: &Recognised,
    prices: &Prices,
    selectors: &Selectors,
) -> Judged {
    let mut actions = Vec::new();
    let mut hidden = Vec::new();
    let mut relayed = 0;
    for tx in txs {
        let (legs, dropped) = visible(tx, prices, known);
        hidden.extend(dropped);
        let found = actions_of(tx, &legs, known, selectors);
        if !found.is_empty() && !tx.sent && legs.iter().any(|leg| leg.amount.is_negative()) {
            relayed += 1;
        }
        actions.extend(found);
    }
    let sent = || txs.iter().filter(|tx| tx.sent);
    Judged {
        hidden: count_hidden(&hidden, &actions),
        actions,
        relayed,
        gas: sent().map(|tx| tx.fee.clone()).sum(),
        gas_transactions: sent().count(),
    }
}

/// The legs shown, and the ones hidden with their reason.
fn visible(tx: &Transaction, prices: &Prices, known: &Recognised) -> (Vec<Leg>, Vec<HiddenRow>) {
    let because = |reason| move |leg: &Leg| (reason, leg.counterparty.clone());
    let mut hidden = tx.hidden.clone();
    let shown = |leg: &Leg| leg.known || tx.sent;
    let (legs, unlisted): (Vec<Leg>, Vec<Leg>) = tx.legs.iter().cloned().partition(shown);
    hidden.extend(unlisted.iter().map(because(HiddenReason::Unsolicited)));
    if is_dust(tx, &legs, prices, known) {
        hidden.extend(legs.iter().map(because(HiddenReason::Dust)));
        return (Vec::new(), hidden);
    }
    (legs, hidden)
}

/// A third party's deposit worth under a cent: the poisoner's calling card.
fn is_dust(tx: &Transaction, legs: &[Leg], prices: &Prices, known: &Recognised) -> bool {
    let outgoing = legs.iter().any(|leg| leg.amount.is_negative());
    if tx.sent || tx.moved_nft || legs.is_empty() || outgoing {
        return false;
    }
    let worth: Option<Vec<PyDecimal>> = legs.iter().map(|l| leg_usd(l, prices, known)).collect();
    worth.is_some_and(|worth| worth.into_iter().sum::<PyDecimal>() < dust_usd())
}

/// The leg's worth now, or `None` when nothing prices it.
pub fn leg_usd(leg: &Leg, prices: &Prices, known: &Recognised) -> Option<PyDecimal> {
    let asset = leg.asset();
    let wrapped = (asset == NATIVE).then(|| prices.get(&known.weth)).flatten();
    if let Some(price) = prices.get(asset).or(wrapped) {
        return Some(leg.amount.abs() * price);
    }
    let pegged = known.tokens.get(asset).is_some_and(TokenInfo::is_stable);
    pegged.then(|| leg.amount.abs())
}

/// The transaction's main action, then any side payments as transfers.
fn actions_of(
    tx: &Transaction,
    legs: &[Leg],
    known: &Recognised,
    selectors: &Selectors,
) -> Vec<Action> {
    let side = side_payments(legs);
    let main: Vec<Leg> = legs.iter().filter(|l| !side.contains(l)).cloned().collect();
    let mut found = Vec::new();
    if !main.is_empty() || tx.moved_nft {
        found.push(main_action(tx, main, known, selectors));
    } else if tx.sent && side.is_empty() {
        found.push(Action {
            detail: tx.method.clone(),
            called: tx.called.first().cloned().unwrap_or_default(),
            ..Action::new(tx.at, Kind::Other, Vec::new())
        });
    }
    let sent = |leg| Action::new(tx.at, Kind::Sent, vec![leg]);
    found.extend(side.into_iter().map(sent));
    found
}

/// Outgoing legs to a plain address, inside a transaction doing more.
fn side_payments(legs: &[Leg]) -> Vec<Leg> {
    let paid = |leg: &&Leg| leg.amount.is_negative() && !leg.to_contract;
    let side: Vec<Leg> = legs.iter().filter(paid).cloned().collect();
    if side.len() < legs.len() {
        side
    } else {
        Vec::new()
    }
}

fn main_action(
    tx: &Transaction,
    legs: Vec<Leg>,
    known: &Recognised,
    selectors: &Selectors,
) -> Action {
    let mut parties = legs.iter().map(|l| &l.counterparty).chain(&tx.called);
    if tx.moved_nft || parties.any(|party| known.position_managers.contains(party)) {
        return Action {
            detail: liquidity_detail(tx, &legs, selectors.get(&tx.hash)).into(),
            token_id: tx.minted_nft.clone(),
            ..Action::new(tx.at, Kind::Liquidity, legs)
        };
    }
    if legs.iter().any(|leg| leg.wrapper.is_some()) {
        return Action {
            parts: lending_parts(&legs, known),
            ..Action::new(tx.at, Kind::Lending, legs)
        };
    }
    let net = net_by_asset(&legs);
    let kind = match (
        net.values().any(PyDecimal::is_negative),
        net.values().any(PyDecimal::is_positive),
    ) {
        (true, true) => Kind::Swap,
        (_, false) => Kind::Sent,
        (false, true) => Kind::Received,
    };
    Action::new(tx.at, kind, legs)
}

fn liquidity_detail(
    tx: &Transaction,
    legs: &[Leg],
    inner: Option<&BTreeSet<String>>,
) -> &'static str {
    if !tx.minted_nft.is_empty() {
        return "open";
    }
    let method = tx.method.to_lowercase();
    let made = |name: &&str| method == **name || inner.is_some_and(|calls| calls.contains(*name));
    let called = POSITION_CALLS
        .iter()
        .find(|(_, names)| names.iter().any(&made));
    if let Some((detail, _)) = called {
        return detail;
    }
    if legs.is_empty() {
        "change"
    } else if legs.iter().all(|leg| leg.amount.is_negative()) {
        "add"
    } else if legs.iter().all(|leg| leg.amount.is_positive()) {
        // Relayed, so no input to read: liquidity, fees, or both.
        "withdrawal"
    } else {
        "change"
    }
}

/// What each token changed by, without the ones that came out even.
pub fn net_by_asset(legs: &[Leg]) -> IndexMap<String, PyDecimal> {
    let mut net: IndexMap<String, PyDecimal> = IndexMap::new();
    for leg in legs {
        let total = net.entry(leg.token.clone()).or_default();
        *total = &*total + &leg.amount;
    }
    net.retain(|_, amount| !amount.is_zero());
    net
}

// --- lending ------------------------------------------------------------------

/// One reserve's nets within a transaction.
#[derive(Default)]
struct Reserve {
    symbol: String,
    plain: PyDecimal,
    plain_symbol: String,
    supply: PyDecimal,
    debt: PyDecimal,
}

/// What an Aave transaction did, reserve by reserve, in underlying units.
pub fn lending_parts(legs: &[Leg], known: &Recognised) -> Vec<Part> {
    let mut reserves: IndexMap<&str, Reserve> = IndexMap::new();
    for leg in legs {
        let key = if leg.token == NATIVE {
            &known.weth
        } else {
            leg.asset()
        };
        let reserve = reserves.entry(key).or_insert_with(|| Reserve {
            symbol: leg.symbol.clone(),
            ..Reserve::default()
        });
        add_leg(reserve, leg);
    }
    let parts = |(asset, reserve): (&str, Reserve)| reserve_parts(asset, reserve);
    reserves.into_iter().flat_map(parts).collect()
}

fn add_leg(reserve: &mut Reserve, leg: &Leg) {
    let net = match leg.wrapper.as_ref().map(|w| w.kind) {
        None => {
            reserve.plain_symbol.clone_from(&leg.symbol);
            &mut reserve.plain
        }
        Some(Wrapping::Supply) => &mut reserve.supply,
        Some(Wrapping::Debt) => &mut reserve.debt,
    };
    *net = &*net + &leg.amount;
}

fn reserve_parts(asset: &str, mut r: Reserve) -> Vec<Part> {
    if r.plain_symbol.is_empty() {
        r.plain_symbol.clone_from(&r.symbol);
    }
    let part = |verb, amount: &PyDecimal, symbol: &str| Part {
        verb,
        amount: amount.abs(),
        symbol: symbol.into(),
        asset: asset.into(),
    };
    let mut parts = Vec::new();
    if !r.debt.is_zero() {
        let borrowing = r.debt.is_positive();
        let verb = if borrowing { "borrowed" } else { "repaid" };
        parts.push(part(verb, &r.debt, &r.symbol));
        // The borrowed asset arriving, or the repaid one leaving, is the same money as the debt
        // change and is not said twice.
        if !r.plain.is_zero() && borrowing == r.plain.is_positive() {
            r.plain = if r.plain.abs() > r.debt.abs() {
                &r.plain - &r.debt
            } else {
                PyDecimal::zero()
            };
        }
    }
    if !r.supply.is_zero() {
        let supplying = r.supply.is_positive();
        let verb = if supplying { "supplied" } else { "withdrew" };
        // The underlying is the true figure -- the aToken mint carries interest -- but only when it
        // is most of the aToken change; a crumb of leftover underlying beside a large aToken move is
        // reported on its own line.
        let opposite = !r.plain.is_zero() && supplying == r.plain.is_negative();
        if opposite && r.plain.abs() * PyDecimal::from(2) >= r.supply.abs() {
            parts.push(part(verb, &r.plain, &r.plain_symbol));
            r.plain = PyDecimal::zero();
        } else {
            parts.push(part(verb, &r.supply, &r.symbol));
        }
    }
    if !r.plain.is_zero() {
        let received = r.plain.is_positive();
        let verb = if received { "received" } else { "paid" };
        parts.push(part(verb, &r.plain, &r.plain_symbol));
    }
    parts
}

// --- hidden rows --------------------------------------------------------------

fn count_hidden(hidden: &[HiddenRow], actions: &[Action]) -> Hidden {
    let counterparties = actions
        .iter()
        .flat_map(|a| &a.legs)
        .map(|l| &l.counterparty);
    let real: BTreeSet<&String> = counterparties
        .filter(|party| !party.is_empty() && *party != NATIVE)
        .collect();
    let count = |wanted| {
        hidden
            .iter()
            .filter(|(reason, _)| *reason == wanted)
            .count()
    };
    let imitates = |(_, party): &&HiddenRow| real.iter().any(|r| looks_like(party, r));
    Hidden {
        unsolicited: count(HiddenReason::Unsolicited),
        zero_value: count(HiddenReason::ZeroValue),
        dust: count(HiddenReason::Dust),
        lookalike: hidden.iter().filter(imitates).count(),
    }
}

/// A different address with the same first and last four characters.
pub fn looks_like(candidate: &str, real: &str) -> bool {
    let (a, b) = (candidate.to_lowercase(), real.to_lowercase());
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a == b || a.len() != b.len() || a.len() < 2 + 2 * LOOKALIKE_CHARS {
        return false;
    }
    let (start, end) = (2..2 + LOOKALIKE_CHARS, a.len() - LOOKALIKE_CHARS..);
    a[start.clone()] == b[start] && a[end.clone()] == b[end]
}
