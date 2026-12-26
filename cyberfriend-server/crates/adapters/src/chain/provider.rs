//! Wallet balances, as a local tool session behind the egress guard.
//!
//! The clearance rule is `web`'s and not `market`'s: addresses have no fixed set to be a member of, so
//! an address must be one the asker wrote. See `clearance` for every check, in order.
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        authorization::Arguments,
        currency::{Conversion, UsdRates, asker_conversion, beside_in_brackets, rate_lines},
        egress::CHAIN_BALANCES_PROVIDER,
    },
    pydecimal::PyDecimal,
};
use futures_util::future::join_all;
use serde_json::{Value, json};

use super::{
    clearance::{BudgetPer, Gate},
    rpc::{ChainBalances, ChainReader, Holding},
    tokens::tokens_for,
};
use crate::{
    mcp_client::session::{DiscoveredTool, ToolResult, ToolSession},
    web::{
        limits::{CallBudget, RateLimiter},
        local::{answered, read_only_tool, refusal},
    },
};

pub const WALLET_TOOL: &str = "wallet_balances";

pub static WALLET_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "object",
        "properties": {
            "address": {
                "type": "string",
                "description":
                    "The wallet address to look up, exactly as the person wrote it. Must be a \
                     0x-prefixed 40-character address.",
            }
        },
        "required": ["address"],
        "additionalProperties": false,
    })
});

pub const WALLET_DESCRIPTION: &str = "Current balances held by a wallet address on Ethereum, Base \
     and Arbitrum: the native ETH balance and known tokens such as USDC, USDT, DAI and WETH. Use \
     when someone gives a 0x address and asks what it holds, its balance, or how much is in it. \
     Reports figures only.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PricedAsset {
    pub symbol: String,
    pub usd: PyDecimal,
    pub as_of: String,
    /// Who quoted it: CoinGecko, or the Chainlink feed when CoinGecko did not.
    pub source: &'static str,
}

/// What the presenter needs of a price source.
#[async_trait]
pub trait PriceLookup: Send + Sync {
    /// The price, or `None`: a missing price omits a figure, it never fails a balance that has
    /// already been read.
    async fn usd_price(&self, symbol: &str) -> Option<PricedAsset>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a wallet or positions provider needs at least one chain to read")]
pub struct NoChains;

/// Balances for one address across every configured chain.
pub struct WalletProvider {
    readers: Vec<ChainReader>,
    budget: CallBudget,
    limiter: RateLimiter,
    prices: Option<Arc<dyn PriceLookup>>,
    /// Where the asker's preferred currency is priced from; `None` adds nothing.
    rates: Option<Arc<dyn UsdRates>>,
}

impl WalletProvider {
    pub fn new(readers: Vec<ChainReader>, budget: CallBudget) -> Result<Self, NoChains> {
        if readers.is_empty() {
            return Err(NoChains);
        }
        Ok(Self {
            readers,
            budget,
            limiter: RateLimiter::default(),
            prices: None,
            rates: None,
        })
    }

    pub fn with_limiter(self, limiter: RateLimiter) -> Self {
        Self { limiter, ..self }
    }

    pub fn with_prices(self, prices: Option<Arc<dyn PriceLookup>>) -> Self {
        Self { prices, ..self }
    }

    pub fn with_rates(self, rates: Option<Arc<dyn UsdRates>>) -> Self {
        Self { rates, ..self }
    }

    // --- presentation -----------------------------------------------------------

    async fn render(
        &self,
        address: &str,
        results: &[ChainBalances],
        conversion: Option<&Conversion>,
    ) -> String {
        let mut lines = vec![format!("Balances for `{address}`")];
        for result in results {
            lines.push(String::new());
            lines.extend(self.chain_lines(result, conversion).await);
        }
        lines.push(String::new());
        lines.push(
            "Token balances cover a named set (USDC, USDT, DAI, WETH); anything else held is not \
             visible to this lookup rather than absent."
                .into(),
        );
        lines.extend(rate_lines(conversion));
        lines.join("\n")
    }

    async fn chain_lines(
        &self,
        result: &ChainBalances,
        conversion: Option<&Conversion>,
    ) -> Vec<String> {
        let chain = &result.chain;
        if !result.ok() {
            // Named as unreachable, never rendered as empty: once they are prose the two are
            // indistinguishable, and only one of them is a reason to worry.
            let reason = &result.unreachable;
            return vec![format!("**{}** — could not be read ({reason})", chain.name)];
        }
        let native = result.native.clone().unwrap_or_default();
        let worth = self.usd(chain.price_symbol, &native, conversion).await;
        let mut lines = vec![
            format!("**{}**", chain.name),
            format!("- {} {}{worth}", native.fixed(6), chain.native_symbol),
        ];
        for holding in &result.tokens {
            lines.push(self.token_line(holding, conversion).await);
        }
        if result.tokens.is_empty() {
            lines.push("- no tokens held from the set this deployment tracks".into());
        }
        lines
    }

    async fn token_line(&self, holding: &Holding, conversion: Option<&Conversion>) -> String {
        let Holding { symbol, amount, .. } = holding;
        // A dollar-pegged token is worth a dollar, without spending a price lookup on it.
        let worth = if holding.dollar_pegged {
            let second = beside_in_brackets(conversion, amount);
            format!(" (~${}{second})", amount.grouped(2))
        } else {
            self.usd(symbol, amount, conversion).await
        };
        format!("- {} {symbol}{worth}", amount.grouped(6))
    }

    async fn usd(
        &self,
        symbol: &str,
        amount: &PyDecimal,
        conversion: Option<&Conversion>,
    ) -> String {
        let Some(prices) = &self.prices else {
            return String::new();
        };
        if symbol.is_empty() || !amount.is_positive() {
            return String::new();
        }
        let Some(priced) = prices.usd_price(symbol).await else {
            return String::new();
        };
        let value = amount * &priced.usd;
        let second = beside_in_brackets(conversion, &value);
        format!(" (~${}{second} at {})", value.grouped(2), priced.as_of)
    }
}

#[async_trait]
impl ToolSession for WalletProvider {
    async fn list_tools(&self) -> anyhow::Result<Vec<DiscoveredTool>> {
        let tool = read_only_tool(WALLET_TOOL, WALLET_DESCRIPTION, &WALLET_SCHEMA);
        Ok(vec![tool])
    }

    async fn call_tool(&self, name: &str, _arguments: &Arguments) -> anyhow::Result<ToolResult> {
        let server = CHAIN_BALANCES_PROVIDER;
        if name != WALLET_TOOL {
            return Ok(refusal(server, name, "unknown_tool"));
        }
        let gate = Gate {
            server,
            tool: name,
            budget: &self.budget,
            limiter: &self.limiter,
        };
        let cleared = match gate.clear_address(BudgetPer::Address).await {
            Ok(cleared) => cleared,
            Err(refused) => return Ok(refused),
        };
        let address = &cleared.addresses[0];
        // Every chain at once: one being slow must not make the others late, and each reader is
        // bounded and returns its failure as a value.
        let reads = self.readers.iter();
        let results = join_all(reads.map(|r| r.balances(address, tokens_for(&r.chain)))).await;
        let conversion = asker_conversion(self.rates.as_deref(), &cleared.question, None).await;
        let text = self.render(address, &results, conversion.as_ref()).await;
        Ok(answered(text))
    }
}
