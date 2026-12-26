//! Reading a portfolio: every wallet, chain by chain, each section retried once.
//!
//! One `Node` and one set of readers per chain for the whole lookup, however many wallets it covers,
//! so the rate limiter sees one steady stream per chain. Chains are read one after another, as
//! positions are, for the same reason.
//!
//! A section that fails is tried once more: the rate limiter is the usual cause, and a moment later
//! the same read answers. Everything shares one deadline, so a slow chain costs the others their retry
//! rather than making the whole answer late.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use cyberfriend_core::{pydecimal::PyDecimal, pytext};
use ruint::aliases::U256;
use tokio::time::{Instant, timeout};

use super::{
    abi,
    deployments::NATIVE,
    liquidity_math::{integer, whole},
    node::Call,
    portfolio::{ChainPortfolio, ChainWallet, Held, WalletPortfolio},
    positions::TokenInfo,
    positions_provider::{ChainPositions, Section},
    provider::PriceLookup,
    tokens::tokens_for,
};
use crate::http::redact;

/// A section is read at most twice: once, and once more after a failure.
const ATTEMPTS: usize = 2;

/// One portfolio lookup. Built per question, like [`ChainPositions`].
pub struct PortfolioReader<'a> {
    chains: &'a [ChainPositions],
    timeout: Duration,
    deadline: Instant,
    /// Ether's price when a chain's oracle does not answer.
    fallback: Option<Arc<dyn PriceLookup>>,
    /// Kept out of every log line.
    secret: &'a str,
}

impl<'a> PortfolioReader<'a> {
    pub fn new(
        chains: &'a [ChainPositions],
        timeout: Duration,
        budget: Duration,
        fallback: Option<Arc<dyn PriceLookup>>,
        secret: &'a str,
    ) -> Self {
        Self {
            chains,
            timeout,
            deadline: Instant::now() + budget,
            fallback,
            secret,
        }
    }

    pub async fn read(&self, address: &str) -> WalletPortfolio {
        let mut chains = Vec::new();
        for chain in self.chains {
            chains.push(ChainPortfolio {
                wallet: self.section(chain, || self.wallet(chain, address)).await,
                liquidity: self
                    .section(chain, || chain.uniswap.liquidity(address))
                    .await,
                lending: self.section(chain, || chain.aave.lending(address)).await,
            });
        }
        WalletPortfolio {
            address: address.into(),
            chains,
        }
    }

    /// The section, or its failure as a value after a second try.
    async fn section<S, F>(&self, chain: &ChainPositions, work: impl Fn() -> F) -> S
    where
        S: Section,
        F: Future<Output = anyhow::Result<S>>,
    {
        let mut reason = "timed out";
        for _ in 0..ATTEMPTS {
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match timeout(self.timeout.min(remaining), work()).await {
                Ok(Ok(section)) => return section,
                Ok(Err(error)) => {
                    reason = "could not be reached";
                    let error = self.safe(&error);
                    let chain = chain.deployment.chain.key;
                    tracing::warn!(chain, error, "chain.portfolio_section_failed");
                }
                Err(_) => reason = "timed out",
            }
        }
        S::unread(chain.deployment.chain, reason.into())
    }

    fn safe(&self, error: &anyhow::Error) -> String {
        let error = redact(&format!("{error:#}"), self.secret);
        pytext::head(&error, 300).into()
    }

    // --- the wallet itself --------------------------------------------------------

    async fn wallet(&self, chain: &ChainPositions, address: &str) -> anyhow::Result<ChainWallet> {
        let candidates = candidates(chain, chain.aave.reserve_tokens().await?);
        let native = chain.node.native_balance(address).await?;
        let data = abi::call(abi::BALANCE_OF, &[abi::address(address)]);
        let ask = |token: &TokenInfo| Call::new(&token.address, &data);
        let calls: Vec<Call> = candidates.iter().map(ask).collect();
        let results = chain.node.multicall(&calls).await?;
        let mut held = Vec::new();
        for (token, result) in candidates.into_iter().zip(&results) {
            // A call that reverted or said nothing is not a holding.
            let raw = abi::words(result.as_deref().unwrap_or_default());
            let raw = raw.first().copied().unwrap_or(U256::ZERO);
            if !raw.is_zero() {
                held.push((whole(&integer(raw), token.decimals), token));
            }
        }
        let assets = held.iter().map(|(_, token)| token.address.clone());
        let assets: BTreeSet<String> = assets.chain([NATIVE.to_owned()]).collect();
        let (prices, fallback_source) = self.prices(chain, &assets).await;

        let mut holdings = Vec::new();
        if !native.is_zero() {
            holdings.push(Held {
                symbol: chain.deployment.chain.native_symbol.into(),
                amount: whole(&integer(native), 18),
                usd_price: prices.get(NATIVE).cloned(),
            });
        }
        holdings.extend(held.into_iter().map(|(amount, token)| {
            // A dollar stablecoin the oracle does not list is still worth a dollar.
            let pegged = || token.is_stable().then(|| PyDecimal::from(1));
            Held {
                usd_price: prices.get(&token.address).cloned().or_else(pegged),
                symbol: token.symbol,
                amount,
            }
        }));
        Ok(ChainWallet {
            holdings,
            fallback_source,
            ..ChainWallet::new(chain.deployment.chain)
        })
    }

    /// The chain's Aave oracle, and the price lookup for ether if it did not answer, with the name of
    /// the source that priced it then.
    ///
    /// One source per chain: the same asset priced twice in one answer, a tenth of a percent apart,
    /// reads as a mistake even when both are right.
    async fn prices(
        &self,
        chain: &ChainPositions,
        assets: &BTreeSet<String>,
    ) -> (BTreeMap<String, PyDecimal>, String) {
        let quoted = chain.aave.usd_prices(assets).await;
        let mut prices = quoted.unwrap_or_else(|error| {
            // Unpriced, never unread.
            let error = self.safe(&error);
            tracing::warn!(error, "chain.portfolio_prices_failed");
            BTreeMap::new()
        });
        let ether = [NATIVE, chain.deployment.weth].into_iter();
        let unpriced: Vec<&str> = ether
            .filter(|asset| assets.contains(*asset) && !prices.contains_key(*asset))
            .collect();
        let Some(fallback) = self.fallback.as_ref().filter(|_| !unpriced.is_empty()) else {
            return (prices, String::new());
        };
        let Some(quoted) = fallback.usd_price("ETH").await else {
            return (prices, String::new());
        };
        let priced = unpriced.into_iter().map(|a| (a.into(), quoted.usd.clone()));
        prices.extend(priced);
        (prices, quoted.source.into())
    }
}

/// The named tokens, then every Aave reserve asset not already among them.
fn candidates(chain: &ChainPositions, reserves: Vec<TokenInfo>) -> Vec<TokenInfo> {
    let mut tokens: Vec<TokenInfo> = tokens_for(&chain.deployment.chain)
        .iter()
        .map(|t| TokenInfo::new(t.contract, t.symbol, t.decimals))
        .collect();
    let named = tokens.len();
    for token in reserves {
        let address = token.address.to_lowercase();
        if tokens[..named].iter().all(|t| t.address != address) {
            tokens.push(TokenInfo { address, ..token });
        }
    }
    tokens
}
