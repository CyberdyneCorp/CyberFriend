//! What a portfolio lookup found, and the arithmetic that turns it into a total.
//!
//! Three sections per chain -- what the wallet holds, its Uniswap positions, its Aave account --
//! each read separately and each able to fail on its own. The total says which were not read: a chain
//! that could not be read must never quietly lower it, because "$1,800" and "at least $1,800" are
//! different answers.
//!
//! Nothing is counted twice, by construction. The wallet section reads underlying tokens only, never
//! an aToken or a debt token; a Uniswap position is an NFT whose tokens sit in the pool; native ETH
//! and WETH are separate balances.
//!
//! The Aave net is per asset, (supplied - borrowed) x oracle price, not the account's collateral
//! minus debt, which leaves out any supply not enabled as collateral.
use cyberfriend_core::pydecimal::PyDecimal;

use super::{
    positions::{ChainLending, ChainLiquidity, LiquidityPosition},
    tokens::Chain,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Wallet,
    Liquidity,
    Lending,
}

impl Section {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wallet => "wallet",
            Self::Liquidity => "liquidity",
            Self::Lending => "lending",
        }
    }
}

/// One balance in the wallet itself, in whole units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub symbol: String,
    pub amount: PyDecimal,
    /// USD per whole token, or `None` when nothing prices it. Unpriced is named in the answer and
    /// left out of the sum, never counted as zero.
    pub usd_price: Option<PyDecimal>,
}

impl Held {
    pub fn usd(&self) -> Option<PyDecimal> {
        self.usd_price.as_ref().map(|price| &self.amount * price)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainWallet {
    pub chain: Chain,
    pub holdings: Vec<Held>,
    /// Who priced ether because this chain's oracle did not answer (CoinGecko or Chainlink), or ""
    /// when the oracle priced everything.
    pub fallback_source: String,
    /// Why it could not be read, or "".
    pub unreachable: String,
}

impl ChainWallet {
    pub fn new(chain: Chain) -> Self {
        Self {
            chain,
            holdings: Vec::new(),
            fallback_source: String::new(),
            unreachable: String::new(),
        }
    }
}

/// One address on one chain: three sections, each read or not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainPortfolio {
    pub wallet: ChainWallet,
    pub liquidity: ChainLiquidity,
    pub lending: ChainLending,
}

impl ChainPortfolio {
    pub fn chain(&self) -> Chain {
        self.wallet.chain
    }

    /// The sections that could not be read, each with the reason.
    pub fn unreadable(&self) -> Vec<(Section, &str)> {
        let sections = [
            (Section::Wallet, &*self.wallet.unreachable),
            (Section::Liquidity, &*self.liquidity.unreachable),
            (Section::Lending, &*self.lending.unreachable),
        ];
        let failed = |(_, reason): &(Section, &str)| !reason.is_empty();
        sections.into_iter().filter(failed).collect()
    }

    pub fn wallet_usd(&self) -> PyDecimal {
        if !self.wallet.unreachable.is_empty() {
            return PyDecimal::zero();
        }
        self.wallet.holdings.iter().filter_map(Held::usd).sum()
    }

    /// Uncollected fees of the positions whose value is known.
    pub fn fees_usd(&self) -> PyDecimal {
        if !self.liquidity.unreachable.is_empty() {
            return PyDecimal::zero();
        }
        let positions = self.liquidity.positions.iter();
        positions
            .filter(|p| p.value_usd().is_some())
            .filter_map(LiquidityPosition::fees_usd)
            .sum()
    }

    /// What the positions hold, uncollected fees included: they are the owner's to collect, and
    /// leaving them out understates the position.
    pub fn liquidity_usd(&self) -> PyDecimal {
        if !self.liquidity.unreachable.is_empty() {
            return PyDecimal::zero();
        }
        let positions = self.liquidity.positions.iter();
        let held: PyDecimal = positions.filter_map(LiquidityPosition::value_usd).sum();
        held + self.fees_usd()
    }

    pub fn lending_net_usd(&self) -> PyDecimal {
        if !self.lending.unreachable.is_empty() {
            return PyDecimal::zero();
        }
        let assets = self.lending.assets.iter();
        assets
            .filter_map(|a| Some((&a.supplied - &a.borrowed) * a.usd_price.as_ref()?))
            .sum()
    }

    pub fn usd(&self) -> PyDecimal {
        self.wallet_usd() + self.liquidity_usd() + self.lending_net_usd()
    }

    /// What is held here and has no price, so is not in the sum.
    pub fn unpriced(&self) -> Vec<String> {
        let holdings = self.wallet.holdings.iter();
        let wallet = holdings
            .filter(|h| h.usd_price.is_none() && !h.amount.is_zero())
            .map(|h| h.symbol.clone());
        let positions = self.liquidity.positions.iter();
        let pools = positions
            .filter(|p| p.value_usd().is_none())
            .map(|p| format!("{} #{}", p.protocol, p.token_id));
        let assets = self.lending.assets.iter();
        let aave = assets
            .filter(|a| a.usd_price.is_none())
            .filter(|a| !a.supplied.is_zero() || !a.borrowed.is_zero())
            .map(|a| format!("Aave {}", a.token.symbol));
        wallet.chain(pools).chain(aave).collect()
    }

    /// Read in full and holding nothing at all.
    pub fn is_empty(&self) -> bool {
        self.unreadable().is_empty()
            && self.wallet.holdings.is_empty()
            && self.liquidity.positions.is_empty()
            && self.liquidity.notes.is_empty()
            && self.lending.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalletPortfolio {
    pub address: String,
    pub chains: Vec<ChainPortfolio>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Total {
    pub usd: PyDecimal,
    /// The sections that could not be read. Any at all makes the figure a lower bound, and the
    /// answer says "at least".
    pub missing: Vec<(Chain, Section)>,
}

impl Total {
    pub fn complete(&self) -> bool {
        self.missing.is_empty()
    }
}

/// The sum over every wallet and chain, and what it could not include.
pub fn total(wallets: &[WalletPortfolio]) -> Total {
    let mut missing = Vec::new();
    let mut usd = PyDecimal::zero();
    for chain in wallets.iter().flat_map(|w| &w.chains) {
        usd = usd + chain.usd();
        for (section, _) in chain.unreadable() {
            let part = (chain.chain(), section);
            if !missing.contains(&part) {
                missing.push(part);
            }
        }
    }
    Total { usd, missing }
}
