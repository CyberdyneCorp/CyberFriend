//! What an alert could watch, read once when somebody asks for one.
//!
//! Creation is the one time an alert discovers anything. A range alert runs the same `UniswapReader`
//! the positions answer runs, and keeps what the sweep needs so it never has to again: the pool, the
//! symbols, decimals and fee. The baseline is taken through `watch::lp_observation`, the function the
//! sweep reads with, so "in range" at creation and "in range" five minutes later are the same test. A
//! health alert needs only the account data, decoded by the sweep's own `health_reading`.
//!
//! Like the watcher, this sends an address with no per-call `clear_address` behind it. The caller only
//! hands over an address the asker typed or saved.
//!
//! Chains are read one after another, and a chain that fails is named rather than reported empty.
use std::{collections::HashMap, sync::Arc, time::Duration};

use async_trait::async_trait;
use cyberfriend_core::{
    ports::alerts::{
        AlertKind, AlertTargets, HealthCandidate, LpCandidate, LpProtocol, LpTarget, Observation,
        TargetsRead,
    },
    pytext,
};

use super::{
    aave::AaveReader,
    abi,
    deployments::{DEPLOYMENTS, Deployment},
    node::Node,
    positions::{LiquidityPosition, TokenDirectory},
    uniswap::UniswapReader,
    watch::{aave_pool, endpoint, health_reading, lp_observation},
};
use crate::{
    http::{self, HttpClient},
    web::limits::RateLimiter,
};

/// Per chain, as for the positions answer: Arbitrum v4 took 7.4s live.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(25);

/// Finds what an alert could watch, over Infura.
pub struct ChainTargets {
    key: String,
    client: Arc<dyn HttpClient>,
    deployments: Vec<Deployment>,
    limiter: RateLimiter,
    timeout: Duration,
    endpoints: HashMap<String, String>,
}

impl ChainTargets {
    pub fn new(infura_key: &str, client: Arc<dyn HttpClient>) -> Self {
        Self {
            key: infura_key.into(),
            client,
            deployments: DEPLOYMENTS.into(),
            limiter: RateLimiter::default(),
            timeout: DEFAULT_TIMEOUT,
            endpoints: HashMap::new(),
        }
    }

    pub fn with_deployments(self, deployments: &[Deployment]) -> Self {
        Self {
            deployments: deployments.into(),
            ..self
        }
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

    /// One chain's part of the read, or `None` when it could not be read.
    async fn read_chain(
        &self,
        kind: AlertKind,
        deployment: &Deployment,
        address: &str,
    ) -> Option<TargetsRead> {
        if !self.limiter.acquire().await {
            return None;
        }
        let chain = deployment.chain.key;
        let reading = async {
            match kind {
                AlertKind::LpRange => self.positions(deployment, address).await.map(Some),
                _ => self.account(deployment, address).await,
            }
        };
        match tokio::time::timeout(self.timeout, reading).await {
            Ok(Ok(read)) => read,
            Ok(Err(error)) => {
                let error = http::redact(&error.to_string(), &self.key);
                let error = pytext::head(&error, 300);
                tracing::warn!(chain, error, "alerts.targets_failed");
                None
            }
            Err(_) => {
                let timeout = self.timeout.as_secs_f64();
                tracing::warn!(chain, timeout, "alerts.targets_timeout");
                None
            }
        }
    }

    fn node(&self, deployment: &Deployment) -> Node {
        let endpoint = endpoint(deployment, &self.endpoints, &self.key);
        Node::new(endpoint, self.client.clone(), &self.key)
    }

    async fn positions(
        &self,
        deployment: &Deployment,
        address: &str,
    ) -> anyhow::Result<TargetsRead> {
        let node = Arc::new(self.node(deployment));
        let tokens = Arc::new(TokenDirectory::new(node.clone()));
        let prices = AaveReader::new(node.clone(), *deployment, tokens.clone());
        let explorer = self.client.clone();
        let reader = UniswapReader::new(node, *deployment, tokens, prices.into(), explorer);
        let found = reader.liquidity(address).await?;
        let chain = deployment.chain.key;
        let partial = !found.notes.is_empty();
        Ok(TargetsRead {
            lp: found
                .positions
                .iter()
                .filter_map(|p| candidate(chain, p))
                .collect(),
            incomplete: partial.then(|| chain.into()).into_iter().collect(),
            ..TargetsRead::default()
        })
    }

    async fn account(
        &self,
        deployment: &Deployment,
        address: &str,
    ) -> anyhow::Result<Option<TargetsRead>> {
        let node = self.node(deployment);
        let pool = aave_pool(&node, deployment).await?;
        let data = abi::call(abi::AAVE_ACCOUNT_DATA, &[abi::address(address)]);
        let answer = node.eth_call(&pool, &data).await?;
        let Observation::Health(reading) = health_reading(Some(&answer))? else {
            return Ok(None);
        };
        let account = HealthCandidate {
            chain: deployment.chain.key.into(),
            health_factor: reading.health_factor,
        };
        Ok(Some(TargetsRead {
            health: vec![account],
            ..TargetsRead::default()
        }))
    }
}

#[async_trait]
impl AlertTargets for ChainTargets {
    async fn read(
        &self,
        address: &str,
        kind: AlertKind,
        chain: Option<&str>,
    ) -> anyhow::Result<TargetsRead> {
        let mut all = TargetsRead::default();
        let chosen = |d: &&Deployment| chain.is_none_or(|chain| d.chain.key == chain);
        for deployment in self.deployments.iter().filter(chosen) {
            let Some(part) = self.read_chain(kind, deployment, address).await else {
                all.unreachable.push(deployment.chain.key.into());
                continue;
            };
            all.lp.extend(part.lp);
            all.health.extend(part.health);
            all.incomplete.extend(part.incomplete);
        }
        Ok(all)
    }
}

/// The alert-ready form of one open position, or `None` if it cannot be pinned.
fn candidate(chain: &str, position: &LiquidityPosition) -> Option<LpCandidate> {
    let protocols = [LpProtocol::UniswapV3, LpProtocol::UniswapV4];
    let protocol = protocols
        .into_iter()
        .find(|protocol| protocol.label() == position.protocol)?;
    if position.pool_ref.is_empty() {
        return None;
    }
    let target = LpTarget {
        protocol,
        token_id: position.token_id.to_string(),
        pool_ref: position.pool_ref.clone(),
        token0_symbol: position.token0.symbol.clone(),
        token1_symbol: position.token1.symbol.clone(),
        token0_decimals: position.token0.decimals,
        token1_decimals: position.token1.decimals,
        fee: i32::try_from(position.fee).ok()?,
    };
    let (lower, upper) = (position.tick_lower, position.tick_upper);
    let reading = lp_observation(&target, position.liquidity, position.tick, lower, upper);
    Some(LpCandidate {
        chain: chain.into(),
        target,
        state: reading.state(),
        tick: position.tick,
        price: reading.price,
        price_lower: reading.price_lower,
        price_upper: reading.price_upper,
        base_symbol: reading.base_symbol,
        quote_symbol: reading.quote_symbol,
    })
}
