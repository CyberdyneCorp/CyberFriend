//! Liquidity, lending, activity and portfolio, as a local tool session behind the guard.
//!
//! The same clearance as wallet balances: the address must be one the asker typed or saved about
//! themselves, it is refused rather than trimmed, and every call is budgeted and rate limited.
//!
//! Three positions tools rather than one with a "kind" argument: the route decides which kind a
//! question is about and offers exactly one of them, so the model's only job is to copy the address.
//!
//! `wallet_activity` takes its span from the asker's cleared question rather than from any argument,
//! and writes counterparties out only when the asker alone reads the answer. `portfolio_summary` adds
//! up everything over the asker's few own wallets.
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
    time::Duration,
};

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        authorization::Arguments,
        clock::{Clock, system_clock},
        currency::{UsdRates, asker_conversion, rate_lines},
        egress::DEFI_POSITIONS_PROVIDER,
        wallet_activity::activity_window,
    },
    pytext,
};
use serde_json::{Value, json};

use super::{
    aave::{AaveReader, ReserveCache, WrapperCache},
    activity_reader::ActivityReader,
    activity_render::{activity_language, render_activity},
    clearance::{BudgetPer, Cleared, Gate, MAX_ADDRESSES},
    deployments::Deployment,
    node::Node,
    portfolio::ChainWallet,
    portfolio_reader::PortfolioReader,
    portfolio_render::{portfolio_language, render_portfolio},
    positions::{ChainLending, ChainLiquidity, TokenDirectory},
    positions_render::{render_lending, render_liquidity},
    provider::{NoChains, PriceLookup},
    tokens::Chain,
    uniswap::UniswapReader,
    watch::endpoint,
};
use crate::{
    http::{self, HttpClient},
    mcp_client::session::{DiscoveredTool, ToolResult, ToolSession},
    web::{
        limits::{CallBudget, RateLimiter},
        local::{answered, read_only_tool, refusal},
    },
};

pub const LIQUIDITY_TOOL: &str = "liquidity_positions";
pub const LENDING_TOOL: &str = "lending_positions";
pub const ALL_POSITIONS_TOOL: &str = "defi_positions";
pub const PORTFOLIO_TOOL: &str = "portfolio_summary";
pub const ACTIVITY_TOOL: &str = "wallet_activity";
pub const TOOLS: [&str; 5] = [
    LIQUIDITY_TOOL,
    LENDING_TOOL,
    ALL_POSITIONS_TOOL,
    PORTFOLIO_TOOL,
    ACTIVITY_TOOL,
];

/// Per chain; chains are read one after another. A wallet with a hundred withdrawn position NFTs is
/// still several multicalls, plus one simulated `collect` per open position.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(25);

static SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "object",
        "properties": {
            "address": {
                "type": "string",
                "description":
                    "The wallet address, exactly as the person wrote it. Must be a 0x-prefixed \
                     40-character address.",
            }
        },
        "required": ["address"],
        "additionalProperties": false,
    })
});

static PORTFOLIO_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "object",
        "properties": {
            "addresses": {
                "type": "string",
                "description": format!(
                    "Every wallet address in the question, exactly as written, separated by spaces \
                     (at most {MAX_ADDRESSES}). Each must be a 0x-prefixed 40-character address."
                ),
            }
        },
        "required": ["addresses"],
        "additionalProperties": false,
    })
});

const LIQUIDITY_DESCRIPTION: &str = "Open Uniswap v3 and v4 liquidity positions (closed ones are \
     left out) of a wallet on Ethereum, Base and Arbitrum: pair, fee tier, amounts and USD value, in \
     or out of range, min/max price and uncollected fees.";
const LENDING_DESCRIPTION: &str = "Aave v3 positions of a wallet on Ethereum, Base and Arbitrum: \
     supplied and borrowed assets with USD values and APYs, collateral, debt and health factor.";
const ALL_POSITIONS_DESCRIPTION: &str = "Both the Uniswap liquidity positions and the Aave supplies \
     and borrows of a wallet on Ethereum, Base and Arbitrum.";
const PORTFOLIO_DESCRIPTION: &str = "Portfolio total: what one or more wallets are worth in total on \
     Ethereum, Base and Arbitrum -- balances, Uniswap positions with uncollected fees and the Aave \
     net, per chain and per wallet, with a grand total in USD (net worth, patrimônio, quanto tenho \
     no total).";
/// The period words are here for the tool router, which ranks tools by the words they share with the
/// question: without "week" this tool lost the tie for "what did my wallet do this week".
const ACTIVITY_DESCRIPTION: &str = "Wallet activity: what a wallet did recently -- today, yesterday, \
     this week, this month or the last days -- on Ethereum, Base and Arbitrum: swaps, Uniswap \
     liquidity, Aave supplies and borrows, transfers in and out, and gas paid (history, \
     transactions, txs, done, o que a carteira fez, transações, movimentações, histórico, hoje, \
     ontem, semana, mês, dias). The period is taken from the question.";

/// The whole portfolio lookup's deadline, however many wallets it covers.
///
/// Room for the three sections of every chain once. Retries and further wallets spend what the first
/// pass left; a section still unread at the deadline is reported as not read, so the answer says "at
/// least" rather than arriving after Discord gave up.
pub fn portfolio_budget(chains: usize, timeout: Duration) -> Duration {
    timeout * u32::try_from(3 * chains).unwrap_or(u32::MAX)
}

/// One chain's readers, built per lookup so nothing is shared between askers. The caches are the
/// exception, and hold nothing about anyone.
pub struct ChainPositions {
    pub deployment: Deployment,
    pub node: Arc<Node>,
    pub aave: Arc<AaveReader>,
    pub uniswap: UniswapReader,
}

impl ChainPositions {
    pub fn new(
        deployment: Deployment,
        node: Arc<Node>,
        explorer: Arc<dyn HttpClient>,
        reserves: Arc<ReserveCache>,
        wrappers: Arc<WrapperCache>,
    ) -> Self {
        let tokens = Arc::new(TokenDirectory::new(node.clone()));
        let aave = AaveReader::new(node.clone(), deployment, tokens.clone());
        let aave = Arc::new(aave.with_caches(reserves, wrappers));
        let uniswap = UniswapReader::new(node.clone(), deployment, tokens, aave.clone(), explorer);
        Self {
            deployment,
            node,
            aave,
            uniswap,
        }
    }
}

/// A part of an answer that can say why it was not read.
pub(super) trait Section {
    fn unread(chain: Chain, reason: String) -> Self;
}

impl Section for ChainWallet {
    fn unread(chain: Chain, unreachable: String) -> Self {
        Self {
            unreachable,
            ..Self::new(chain)
        }
    }
}

impl Section for ChainLiquidity {
    fn unread(chain: Chain, unreachable: String) -> Self {
        Self {
            unreachable,
            ..Self::new(chain)
        }
    }
}

impl Section for ChainLending {
    fn unread(chain: Chain, unreachable: String) -> Self {
        Self {
            unreachable,
            ..Self::new(chain)
        }
    }
}

/// Positions for one address across every configured chain.
pub struct PositionsProvider {
    deployments: Vec<Deployment>,
    key: String,
    client: Arc<dyn HttpClient>,
    budget: CallBudget,
    limiter: RateLimiter,
    timeout: Duration,
    endpoints: HashMap<String, String>,
    /// Ether's price when an Aave oracle does not answer; portfolio only.
    prices: Option<Arc<dyn PriceLookup>>,
    reserves: Arc<ReserveCache>,
    wrappers: Arc<WrapperCache>,
    /// "This week" is resolved against this, for the activity tool only.
    clock: Clock,
    /// Where the asker's preferred currency is priced from; `None` adds nothing.
    rates: Option<Arc<dyn UsdRates>>,
}

impl PositionsProvider {
    pub fn new(
        deployments: &[Deployment],
        infura_key: &str,
        client: Arc<dyn HttpClient>,
        budget: CallBudget,
    ) -> Result<Self, NoChains> {
        if deployments.is_empty() {
            return Err(NoChains);
        }
        Ok(Self {
            deployments: deployments.into(),
            key: infura_key.into(),
            client,
            budget,
            limiter: RateLimiter::default(),
            timeout: DEFAULT_TIMEOUT,
            endpoints: HashMap::new(),
            prices: None,
            reserves: Arc::default(),
            wrappers: Arc::default(),
            clock: system_clock(),
            rates: None,
        })
    }

    pub fn with_limiter(self, limiter: RateLimiter) -> Self {
        Self { limiter, ..self }
    }

    pub fn with_timeout(self, timeout: Duration) -> Self {
        Self { timeout, ..self }
    }

    /// Endpoints to use instead of Infura's, by chain key.
    pub fn with_endpoints(self, endpoints: HashMap<String, String>) -> Self {
        Self { endpoints, ..self }
    }

    pub fn with_prices(self, prices: Option<Arc<dyn PriceLookup>>) -> Self {
        Self { prices, ..self }
    }

    pub fn with_clock(self, clock: Clock) -> Self {
        Self { clock, ..self }
    }

    pub fn with_rates(self, rates: Option<Arc<dyn UsdRates>>) -> Self {
        Self { rates, ..self }
    }

    fn chains(&self) -> Vec<ChainPositions> {
        let chain = |deployment: &Deployment| {
            let endpoint = endpoint(deployment, &self.endpoints, &self.key);
            ChainPositions::new(
                *deployment,
                Arc::new(Node::new(endpoint, self.client.clone(), &self.key)),
                self.client.clone(),
                self.reserves.clone(),
                self.wrappers.clone(),
            )
        };
        self.deployments.iter().map(chain).collect()
    }

    // --- reading --------------------------------------------------------------------

    /// The rendered positions. Assumes the address is already cleared.
    ///
    /// `question` is the cleared question: what the second figure's notation is taken from, when the
    /// asker has a preferred currency.
    pub async fn report(&self, tool: &str, address: &str, question: &str) -> String {
        let chains = self.chains();
        let conversion = asker_conversion(self.rates.as_deref(), question, None).await;
        let conversion = conversion.as_ref();
        let mut parts = Vec::new();
        // One chain at a time. Concurrent reads of three chains burst past Infura's per-second limit
        // in production; a few seconds slower beats a chain reported unreadable.
        if [LIQUIDITY_TOOL, ALL_POSITIONS_TOOL].contains(&tool) {
            let mut found: Vec<ChainLiquidity> = Vec::new();
            for chain in &chains {
                found.push(self.bounded(chain, chain.uniswap.liquidity(address)).await);
            }
            parts.push(render_liquidity(address, &found, conversion));
        }
        if [LENDING_TOOL, ALL_POSITIONS_TOOL].contains(&tool) {
            let mut found: Vec<ChainLending> = Vec::new();
            for chain in &chains {
                found.push(self.bounded(chain, chain.aave.lending(address)).await);
            }
            let text = render_lending(address, &found, conversion);
            // One header for the whole answer: the verbatim path drops the first line, and a second
            // header in the middle would read as noise.
            parts.push(if parts.is_empty() {
                text
            } else {
                pytext::lines(&text).skip(1).collect::<Vec<_>>().join("\n")
            });
        }
        // The rate once, after both kinds, rather than once per kind.
        parts.extend(rate_lines(conversion));
        parts.join("\n")
    }

    /// Every cleared wallet, summed. Assumes the addresses are cleared.
    pub async fn portfolio(&self, cleared: &Cleared) -> String {
        let chains = self.chains();
        let budget = portfolio_budget(chains.len(), self.timeout);
        let prices = self.prices.clone();
        let reader = PortfolioReader::new(&chains, self.timeout, budget, prices, &self.key);
        let mut wallets = Vec::new();
        for address in &cleared.addresses {
            wallets.push(reader.read(address).await);
        }
        let language = portfolio_language(&cleared.question);
        let rates = self.rates.as_deref();
        let conversion = asker_conversion(rates, &cleared.question, Some(language)).await;
        render_portfolio(&wallets, language, conversion.as_ref())
    }

    /// What the cleared wallet did. The span is the cleared question's.
    pub async fn activity(&self, cleared: &Cleared) -> anyhow::Result<String> {
        let address = &cleared.addresses[0];
        let window = activity_window(&cleared.question, (self.clock)());
        let chains = self.chains();
        let reader = ActivityReader {
            chains: &chains,
            client: &*self.client,
            timeout: self.timeout,
            secret: &self.key,
        };
        let (found, known) = reader.read(address, &window).await?;
        let language = activity_language(&cleared.question);
        let rates = self.rates.as_deref();
        let conversion = asker_conversion(rates, &cleared.question, Some(language)).await;
        Ok(render_activity(
            address,
            &window,
            &found,
            &known,
            language,
            cleared.private,
            conversion.as_ref(),
        ))
    }

    /// The chain's result, or its failure as a value.
    async fn bounded<S: Section>(
        &self,
        chain: &ChainPositions,
        work: impl Future<Output = anyhow::Result<S>>,
    ) -> S {
        let name = chain.deployment.chain;
        let reason = match tokio::time::timeout(self.timeout, work).await {
            Ok(Ok(section)) => return section,
            Ok(Err(error)) => {
                let error = http::redact(&format!("{error:#}"), &self.key);
                let error = pytext::head(&error, 300);
                tracing::warn!(chain = name.key, error, "chain.positions_failed");
                "could not be reached"
            }
            Err(_) => {
                let timeout = self.timeout.as_secs_f64();
                tracing::warn!(chain = name.key, timeout, "chain.positions_timeout");
                "timed out"
            }
        };
        S::unread(name, reason.into())
    }

    async fn answer(&self, tool: &str) -> Result<anyhow::Result<String>, ToolResult> {
        let gate = Gate {
            server: DEFI_POSITIONS_PROVIDER,
            tool,
            budget: &self.budget,
            limiter: &self.limiter,
        };
        if tool == PORTFOLIO_TOOL {
            let cleared = gate.clear_addresses(MAX_ADDRESSES).await?;
            return Ok(Ok(self.portfolio(&cleared).await));
        }
        let cleared = gate.clear_address(BudgetPer::ToolAndAddress).await?;
        if tool == ACTIVITY_TOOL {
            return Ok(self.activity(&cleared).await);
        }
        let address = &cleared.addresses[0];
        Ok(Ok(self.report(tool, address, &cleared.question).await))
    }
}

/// Every tool of a [`PositionsProvider`], as the model reads it.
fn definitions() -> Vec<DiscoveredTool> {
    let tools = [
        (LIQUIDITY_TOOL, LIQUIDITY_DESCRIPTION, &SCHEMA),
        (LENDING_TOOL, LENDING_DESCRIPTION, &SCHEMA),
        (ALL_POSITIONS_TOOL, ALL_POSITIONS_DESCRIPTION, &SCHEMA),
        (PORTFOLIO_TOOL, PORTFOLIO_DESCRIPTION, &PORTFOLIO_SCHEMA),
        (ACTIVITY_TOOL, ACTIVITY_DESCRIPTION, &SCHEMA),
    ];
    let tool = |(name, description, schema): (_, _, &LazyLock<Value>)| {
        read_only_tool(name, description, schema)
    };
    tools.map(tool).into()
}

#[async_trait]
impl ToolSession for PositionsProvider {
    async fn list_tools(&self) -> anyhow::Result<Vec<DiscoveredTool>> {
        Ok(definitions())
    }

    async fn call_tool(&self, name: &str, _arguments: &Arguments) -> anyhow::Result<ToolResult> {
        if !TOOLS.contains(&name) {
            return Ok(refusal(DEFI_POSITIONS_PROVIDER, name, "unknown_tool"));
        }
        match self.answer(name).await {
            Ok(text) => Ok(answered(text?)),
            Err(refused) => Ok(refused),
        }
    }
}
