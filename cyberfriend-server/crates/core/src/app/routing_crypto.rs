//! Which chain lookup a question is, as one label, in one order of precedence.
//!
//! A new chain route is a label, a predicate and a table row, never another branch in the answer
//! service. The precedence, and why:
//!
//! - `WALLET_ACTIVITY` first. "What did my wallet do this week" names a wallet, and "minhas
//!   transações de ontem" names nothing else: history was asked for, and a balance would answer a
//!   different question.
//! - `PORTFOLIO` next. "What's my wallet's total balance" names a wallet and a balance, and it is
//!   everything that was asked about.
//! - The positions labels next. "My pools on 0x..." names an address too, and it is positions that
//!   were asked about.
//! - `WALLET_BALANCE` last: an address alone, or a wallet with a balance word.
//!
//! A label is decided from the words alone. Whether there is an address to read is the service's to
//! settle, because only it holds the asker's saved values; with none, the answer is a request for
//! one.
use super::{
    routing::{
        PositionKind, asker_typed_address, defi_question, portfolio_question, wallet_question,
        wallet_reference,
    },
    wallet_activity::activity_question,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CryptoRoute {
    WalletActivity,
    Portfolio,
    DefiLiquidity,
    DefiLending,
    DefiBoth,
    WalletBalance,
}

impl CryptoRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WalletActivity => "WALLET_ACTIVITY",
            Self::Portfolio => "PORTFOLIO",
            Self::DefiLiquidity => "DEFI_LIQUIDITY",
            Self::DefiLending => "DEFI_LENDING",
            Self::DefiBoth => "DEFI_BOTH",
            Self::WalletBalance => "WALLET_BALANCE",
        }
    }
}

impl From<PositionKind> for CryptoRoute {
    fn from(kind: PositionKind) -> Self {
        match kind {
            PositionKind::Liquidity => Self::DefiLiquidity,
            PositionKind::Lending => Self::DefiLending,
            PositionKind::Both => Self::DefiBoth,
        }
    }
}

/// A chain question: what to read, and whose addresses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CryptoQuery {
    pub route: CryptoRoute,
    /// Written in the question, or carried from the asker's own earlier one.
    pub addresses: Vec<String>,
    /// The asker's saved wallet belongs in the lookup too: always when nothing was written, and for
    /// a portfolio also alongside what was.
    pub mine: bool,
    pub carried: bool,
    /// For a bare "a carteira que eu acabei de passar": the asker's own earlier chain question,
    /// asked again with the address they typed.
    pub asked: Option<String>,
}

impl CryptoQuery {
    /// About `address`, or about the asker's saved wallet when there is none.
    fn of(route: CryptoRoute, address: Option<String>, carried: bool) -> Self {
        Self {
            route,
            mine: address.is_none(),
            addresses: address.into_iter().collect(),
            carried,
            asked: None,
        }
    }
}

/// The chain lookup this question is, or `None` when it is not one.
///
/// `previous` is the asker's own earlier questions, oldest first, for a follow-up that names no
/// address ("and in total?", "show me the v4 one"). A message that only points back at a wallet
/// ("essa carteira") asks the latest chain question among them again.
pub fn crypto_route(text: &str, previous: &[String]) -> Option<CryptoQuery> {
    let asked_again = || {
        wallet_reference(text)
            .then(|| asked_again(previous))
            .flatten()
    };
    question_route(text, previous).or_else(asked_again)
}

/// The asker's latest chain question, with the latest address they typed.
///
/// With no address typed at all, none is invented: the route then asks for one. Never the saved
/// wallet, since "the wallet I just gave you" is not it.
fn asked_again(previous: &[String]) -> Option<CryptoQuery> {
    let (index, earlier) = (0..previous.len())
        .rev()
        .find_map(|i| Some((i, question_route(&previous[i], &previous[..i])?)))?;
    let mut addresses = earlier.addresses;
    if addresses.is_empty() {
        addresses.extend(asker_typed_address(previous));
    }
    Some(CryptoQuery {
        route: earlier.route,
        addresses,
        mine: false,
        carried: true,
        asked: Some(previous[index].clone()),
    })
}

fn question_route(text: &str, previous: &[String]) -> Option<CryptoQuery> {
    if let Some(activity) = activity_question(text, previous) {
        let route = CryptoRoute::WalletActivity;
        return Some(CryptoQuery::of(route, activity.address, activity.carried));
    }
    if let Some(portfolio) = portfolio_question(text, previous) {
        return Some(CryptoQuery {
            route: CryptoRoute::Portfolio,
            addresses: portfolio.addresses,
            mine: portfolio.mine,
            carried: portfolio.carried,
            asked: None,
        });
    }
    if let Some(defi) = defi_question(text, previous) {
        return Some(CryptoQuery::of(
            defi.kind.into(),
            defi.address,
            defi.carried,
        ));
    }
    let wallet = wallet_question(text)?;
    Some(CryptoQuery::of(
        CryptoRoute::WalletBalance,
        wallet.address,
        false,
    ))
}
