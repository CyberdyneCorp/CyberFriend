//! Balances over JSON-RPC, with two verbs and no way to acquire a third.
//!
//! `eth_getBalance` and `eth_call` are the whole surface. There is no signer, no private key and no
//! mnemonic in this package: that is the difference between a component that is read-only and one
//! that currently only reads.
//!
//! Failures are values. A chain that cannot be reached has to be reported as unreachable rather than
//! as an address holding nothing: once those two become prose they are indistinguishable.
use std::{collections::HashMap, sync::Arc, time::Duration};

use cyberfriend_core::{
    domain::chain::normalise,
    pydecimal::{Context, PyDecimal},
};
use serde_json::{Value, json};

use super::{
    abi,
    liquidity_math::integer,
    node::{RATE_LIMIT_RETRIES, send_with_backoff},
    tokens::{Chain, Token},
};
use crate::http::{self, HttpClient, Request};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holding {
    pub symbol: String,
    pub amount: PyDecimal,
    pub dollar_pegged: bool,
}

/// What one chain reported, or why it did not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainBalances {
    pub chain: Chain,
    pub native: Option<PyDecimal>,
    pub tokens: Vec<Holding>,
    /// Why it could not be read, or "".
    pub unreachable: String,
}

impl ChainBalances {
    pub fn ok(&self) -> bool {
        self.unreachable.is_empty()
    }

    fn unreachable(chain: Chain, reason: &str) -> Self {
        Self {
            chain,
            native: None,
            tokens: Vec::new(),
            unreachable: reason.into(),
        }
    }
}

fn units(hex_value: &str, decimals: i32) -> anyhow::Result<PyDecimal> {
    let raw = integer(abi::quantity(hex_value)?);
    Ok(raw / Context::DEFAULT.powi(&PyDecimal::from(10), i64::from(decimals)))
}

/// Reads balances for one chain over Infura.
pub struct ChainReader {
    pub chain: Chain,
    endpoint: String,
    client: Arc<dyn HttpClient>,
    timeout: Duration,
    backoff: Vec<Duration>,
    secret: String,
}

impl ChainReader {
    pub fn new(chain: Chain, api_key: &str, client: Arc<dyn HttpClient>) -> Self {
        Self {
            chain,
            endpoint: chain.endpoint(api_key),
            client,
            timeout: DEFAULT_TIMEOUT,
            backoff: RATE_LIMIT_RETRIES.into(),
            secret: api_key.into(),
        }
    }

    pub fn with_timeout(self, timeout: Duration) -> Self {
        Self { timeout, ..self }
    }

    pub fn with_backoff(self, backoff: &[Duration]) -> Self {
        Self {
            backoff: backoff.into(),
            ..self
        }
    }

    pub fn with_endpoint(self, endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            ..self
        }
    }

    pub fn redact(&self, text: &str) -> String {
        http::redact(text, &self.secret)
    }

    /// Native and token balances, or a report of why not. Never fails.
    pub async fn balances(&self, address: &str, tokens: &[Token]) -> ChainBalances {
        match tokio::time::timeout(self.timeout, self.read(address, tokens)).await {
            Ok(Ok(balances)) => balances,
            Ok(Err(error)) => {
                let error = self.redact(&error.to_string());
                tracing::warn!(chain = self.chain.key, error, "chain.failed");
                ChainBalances::unreachable(self.chain, "could not be reached")
            }
            Err(_) => {
                let timeout = self.timeout.as_secs_f64();
                tracing::warn!(chain = self.chain.key, timeout, "chain.timeout");
                ChainBalances::unreachable(self.chain, "timed out")
            }
        }
    }

    async fn read(&self, address: &str, tokens: &[Token]) -> anyhow::Result<ChainBalances> {
        // One batch rather than a request per token: a wallet with four known tokens is five round
        // trips otherwise, and the timeout is for the whole chain.
        let request = Request::post_json(&self.endpoint, &batch(&normalise(address), tokens))?;
        // The same back-off as `Node`. Without it a balance read straight after a positions read was
        // reported "could not be reached" on Arbitrum, and a retry a moment later answered.
        let response = send_with_backoff(&*self.client, &request, &self.backoff).await?;
        // A single error object comes back unbatched, and is not a list.
        let entries: Vec<Value> = response.successful()?.parse()?;
        let mut results: HashMap<u64, String> = HashMap::new();
        for entry in &entries {
            if let (Some(id), Some(result)) = (entry["id"].as_u64(), entry["result"].as_str()) {
                results.insert(id, result.into());
            }
        }
        let native = results
            .get(&0)
            .ok_or_else(|| anyhow::anyhow!("no native balance in response"))?;

        let mut holdings = Vec::new();
        for (id, token) in (1u64..).zip(tokens) {
            // A token that did not answer is skipped rather than reported as zero: "the contract did
            // not reply" is not "you hold none".
            let Some(raw) = results
                .get(&id)
                .filter(|raw| !["", "0x"].contains(&&***raw))
            else {
                continue;
            };
            let amount = units(raw, token.decimals)?;
            if amount.is_positive() {
                holdings.push(Holding {
                    symbol: token.symbol.into(),
                    amount,
                    dollar_pegged: token.dollar_pegged,
                });
            }
        }
        Ok(ChainBalances {
            chain: self.chain,
            native: Some(units(native, 18)?),
            tokens: holdings,
            unreachable: String::new(),
        })
    }
}

/// The native balance as id 0, then `balanceOf` of each token from id 1.
fn batch(who: &str, tokens: &[Token]) -> Vec<Value> {
    let native = json!(
        {"jsonrpc": "2.0", "id": 0, "method": "eth_getBalance", "params": [who, "latest"]}
    );
    let data = abi::call(abi::BALANCE_OF, &[abi::address(who)]);
    let balance = |(id, token): (u64, &Token)| {
        let params = json!([{"to": token.contract, "data": data}, "latest"]);
        json!({"jsonrpc": "2.0", "id": id, "method": "eth_call", "params": params})
    };
    std::iter::once(native)
        .chain((1..).zip(tokens).map(balance))
        .collect()
}
