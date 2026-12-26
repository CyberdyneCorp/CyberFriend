//! Reading one wallet's activity on every chain: explorer rows, then the node.
//!
//! The explorers are read at the same time: three hosts, each with its own rate limit. The node reads
//! stay one chain after another, as every other positions read does, because concurrent Infura bursts
//! are what made a chain come back "could not be reached" in production.
//!
//! A chain that could not be read must say so, and must never read as a chain where nothing happened.
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use chrono::TimeDelta;
use cyberfriend_core::{app::wallet_activity::ActivityWindow, pytext};
use futures_util::future::{join, join_all};
use tokio::time::timeout;

use super::{
    activity::{
        ChainActivity, Judged, Recognised, assets_moved, judge, needs_selectors, transactions,
    },
    activity_explorer::{MAX_PAGES, Rows, activity_rows, indexed_until, multicall_selectors},
    positions::TokenInfo,
    positions_provider::ChainPositions,
    tokens::tokens_for,
};
use crate::http::{HttpClient, HttpError, redact};

/// How far behind the window's end an explorer may be before the answer says so. Blocks index within
/// seconds when an explorer is healthy.
const STALE_AFTER: TimeDelta = TimeDelta::minutes(30);

/// Marks a chain whose explorer stops short of the window's end.
pub fn with_freshness(
    result: ChainActivity,
    rows: &Rows,
    window: &ActivityWindow,
) -> ChainActivity {
    let stale = |head: &_| *head < window.end - STALE_AFTER;
    ChainActivity {
        stale_until: rows.indexed_until.filter(stale),
        ..result
    }
}

/// One lookup's reads, bounded per chain.
pub struct ActivityReader<'a> {
    pub chains: &'a [ChainPositions],
    pub client: &'a dyn HttpClient,
    pub timeout: Duration,
    /// Kept out of every log line.
    pub secret: &'a str,
}

impl ActivityReader<'_> {
    /// Every chain's activity, and what each chain's tokens were known as, by chain key.
    pub async fn read(
        &self,
        address: &str,
        window: &ActivityWindow,
    ) -> anyhow::Result<(Vec<ChainActivity>, BTreeMap<&'static str, Recognised>)> {
        let fetching = self.chains.iter().map(|c| self.rows(c, address, window));
        let fetched = join_all(fetching).await;
        let mut results = Vec::new();
        let mut known = BTreeMap::new();
        for (chain, rows) in self.chains.iter().zip(fetched) {
            let name = chain.deployment.chain;
            let (recognised, result) = match rows {
                Ok(rows) => {
                    let recognised = self.recognised(chain).await;
                    let judged = self.judged(chain, address, &rows, &recognised).await?;
                    (recognised, with_freshness(judged, &rows, window))
                }
                Err(reason) => {
                    let failed = ChainActivity {
                        unreachable: Some(reason.into()),
                        ..ChainActivity::new(name)
                    };
                    (named_only(chain, true), failed)
                }
            };
            known.insert(name.key, recognised);
            results.push(result);
        }
        Ok((results, known))
    }

    /// The chain's rows, or why they could not be read.
    async fn rows(
        &self,
        chain: &ChainPositions,
        address: &str,
        window: &ActivityWindow,
    ) -> Result<Rows, &'static str> {
        let explorer = chain.deployment.blockscout;
        let ActivityWindow { start, end, .. } = *window;
        let rows = activity_rows(self.client, explorer, address, start, end, MAX_PAGES);
        let reads = join(rows, indexed_until(self.client, explorer));
        let chain = chain.deployment.chain.key;
        match timeout(self.timeout, reads).await {
            Ok((Ok(rows), indexed_until)) => Ok(Rows {
                indexed_until,
                ..rows
            }),
            Ok((Err(error), _)) => {
                let error = self.safe(&error, 300);
                tracing::warn!(chain, error, "chain.activity_failed");
                Err("could not be reached")
            }
            Err(_) => {
                let timeout = self.timeout.as_secs_f64();
                tracing::warn!(chain, timeout, "chain.activity_timeout");
                Err("timed out")
            }
        }
    }

    /// The named tokens, Aave's reserves and its aTokens and debt tokens.
    ///
    /// Without Aave's tokens the answer still stands on the named ones, and says that Aave actions may
    /// be missing from it.
    async fn recognised(&self, chain: &ChainPositions) -> Recognised {
        let reads = async {
            let reserves = self.in_time(chain.aave.reserve_tokens()).await?;
            anyhow::Ok((reserves, self.in_time(chain.aave.wrappers()).await?))
        };
        let (reserves, wrappers) = match reads.await {
            Ok(read) => read,
            Err(error) => {
                let error = self.safe(&error, 200);
                tracing::warn!(error, "chain.activity_wrappers_failed");
                return named_only(chain, false);
            }
        };
        let named = named_only(chain, true);
        let listed = reserves.into_iter().map(|t| (t.address.to_lowercase(), t));
        Recognised {
            // The named ones win.
            tokens: listed.chain(named.tokens).collect(),
            wrappers,
            ..named
        }
    }

    async fn judged(
        &self,
        chain: &ChainPositions,
        address: &str,
        rows: &Rows,
        known: &Recognised,
    ) -> anyhow::Result<ChainActivity> {
        let txs = transactions(&rows.items, address, known)?;
        let mut selectors = BTreeMap::new();
        if needs_selectors(&txs, known) {
            let explorer = chain.deployment.blockscout;
            let read = multicall_selectors(self.client, explorer, address);
            selectors = self.quietly(read).await;
        }
        let mut assets: BTreeSet<String> = assets_moved(&txs);
        assets.insert(known.weth.clone());
        let prices = self.quietly(chain.aave.usd_prices(&assets)).await;
        let Judged {
            actions,
            hidden,
            relayed,
            gas,
            gas_transactions,
        } = judge(&txs, known, &prices, &selectors);
        Ok(ChainActivity {
            actions,
            gas,
            gas_transactions,
            relayed,
            hidden,
            truncated: rows.truncated,
            prices,
            wrappers_known: known.wrappers_known,
            ..ChainActivity::new(chain.deployment.chain)
        })
    }

    /// A read that only adds detail: its failure leaves the detail out.
    async fn quietly<T: Default>(&self, work: impl Future<Output = anyhow::Result<T>>) -> T {
        self.in_time(work).await.unwrap_or_else(|error| {
            let error = self.safe(&error, 200);
            tracing::info!(error, "chain.activity_detail_missing");
            T::default()
        })
    }

    async fn in_time<T>(&self, work: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
        let done = timeout(self.timeout, work).await;
        done.unwrap_or_else(|_| Err(HttpError::Timeout.into()))
    }

    fn safe(&self, error: &anyhow::Error, limit: usize) -> String {
        let error = redact(&format!("{error:#}"), self.secret);
        pytext::head(&error, limit).into()
    }
}

/// What is known without the node: the named tokens and the managers.
fn named_only(chain: &ChainPositions, wrappers_known: bool) -> Recognised {
    let deployment = &chain.deployment;
    let named = tokens_for(&deployment.chain).iter();
    let token = |t: &super::tokens::Token| TokenInfo::new(t.contract, t.symbol, t.decimals);
    let managers = [
        deployment.v3_position_manager,
        deployment.v4_position_manager,
    ];
    Recognised {
        tokens: named.map(|t| (t.contract.into(), token(t))).collect(),
        wrappers: BTreeMap::new(),
        position_managers: managers.map(Into::into).into(),
        weth: deployment.weth.into(),
        native_symbol: deployment.chain.native_symbol.into(),
        wrappers_known,
    }
}
