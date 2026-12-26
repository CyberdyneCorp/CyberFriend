//! `eth_call`, many `eth_call`s folded into one, and `eth_getLogs`. All reads.
//!
//! The positions readers need hundreds of reads for a busy wallet. Sent as a JSON-RPC batch, Infura's
//! rate limiter rejected them; sent as one `eth_call` to Multicall3's `aggregate3`, the same reads
//! cost one request per chunk.
//!
//! There is no signer and no `eth_sendRawTransaction` here, so nothing built on this client can move
//! funds, whatever it is asked.
use std::{sync::Arc, time::Duration};

use cyberfriend_core::pytext;
use ruint::aliases::U256;
use serde_json::{Map, Value, json};

use super::abi;
use crate::http::{self, HttpClient, HttpError, Request, Response};

/// Same address on every chain this package reads (deterministic deployment).
pub const MULTICALL3: &str = "0xca11bde05977b3631167028862be2a173976ca11";

/// Calls per `aggregate3`. Infura accepted 134 on one key and refused 134 on another; 50 was
/// accepted by both, and a busy wallet is still a few requests.
pub const DEFAULT_CHUNK: usize = 50;

/// Back-off after each "Too Many Requests". Reading three chains at once bursts past Infura's
/// per-second limit even on a key that handles the volume; waiting a moment is enough.
pub const RATE_LIMIT_RETRIES: [Duration; 4] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

const RATE_LIMITED_CODE: i64 = -32005;

/// The node answered with an error, or not in JSON-RPC at all.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct NodeError(pub String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub target: String,
    pub data: String,
}

impl Call {
    pub fn new(target: impl Into<String>, data: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            data: data.into(),
        }
    }
}

/// One chain's JSON-RPC endpoint, read-only.
pub struct Node {
    endpoint: String,
    client: Arc<dyn HttpClient>,
    secret: String,
    chunk: usize,
    backoff: Vec<Duration>,
}

impl Node {
    /// `secret` is the key inside `endpoint`, kept out of every message.
    pub fn new(
        endpoint: impl Into<String>,
        client: Arc<dyn HttpClient>,
        secret: impl Into<String>,
    ) -> Self {
        Self {
            endpoint: endpoint.into(),
            client,
            secret: secret.into(),
            chunk: DEFAULT_CHUNK,
            backoff: RATE_LIMIT_RETRIES.into(),
        }
    }

    pub fn with_backoff(self, backoff: &[Duration]) -> Self {
        Self {
            backoff: backoff.into(),
            ..self
        }
    }

    pub fn with_chunk(self, chunk: usize) -> Self {
        Self {
            chunk: chunk.max(1),
            ..self
        }
    }

    pub fn redact(&self, text: &str) -> String {
        http::redact(text, &self.secret)
    }

    /// The start of an error's text. Redacted before it is cut, so that no part of a key is left.
    fn quoted(&self, text: &str) -> String {
        pytext::head(&self.redact(text), 200).to_owned()
    }

    pub async fn eth_call(&self, target: &str, data: &str) -> anyhow::Result<Vec<u8>> {
        let params = json!([{"to": target, "data": data}, "latest"]);
        self.call_with(params).await
    }

    /// `eth_call` as if sent by `sender`. Only a simulation: it changes no state, whoever it claims
    /// to be from.
    pub async fn eth_call_from(
        &self,
        sender: &str,
        target: &str,
        data: &str,
    ) -> anyhow::Result<Vec<u8>> {
        let params = json!([{"to": target, "data": data, "from": sender}, "latest"]);
        self.call_with(params).await
    }

    /// `eth_call` on the state as it was at `block`; Infura serves archive state.
    pub async fn eth_call_at(
        &self,
        block: u64,
        target: &str,
        data: &str,
    ) -> anyhow::Result<Vec<u8>> {
        let params = json!([{"to": target, "data": data}, format!("{block:#x}")]);
        self.call_with(params).await
    }

    async fn call_with(&self, params: Value) -> anyhow::Result<Vec<u8>> {
        let result = self.rpc("eth_call", params).await?;
        Ok(abi::to_bytes(result.as_str().unwrap_or("none"))?)
    }

    pub async fn block_number(&self) -> anyhow::Result<u64> {
        let number = self.quantity("eth_blockNumber", json!([])).await?;
        u64::try_from(number).map_err(|_| NodeError("impossible block number".into()).into())
    }

    /// `eth_getBalance`, in wei. Here so that a lookup that already holds this chain's node reads it
    /// with the same back-off as every other call.
    pub async fn native_balance(&self, address: &str) -> anyhow::Result<U256> {
        self.quantity("eth_getBalance", json!([address, "latest"]))
            .await
    }

    async fn quantity(&self, method: &str, params: Value) -> anyhow::Result<U256> {
        let result = self.rpc(method, params).await?;
        Ok(abi::quantity(result.as_str().unwrap_or_default())?)
    }

    /// `eth_getLogs` over a block range. Infura refuses ranges over 10,000.
    pub async fn logs(
        &self,
        address: &str,
        topics: &[Option<String>],
        from_block: u64,
        to_block: u64,
    ) -> anyhow::Result<Vec<Map<String, Value>>> {
        let query = json!([{
            "address": address,
            "topics": topics,
            "fromBlock": format!("{from_block:#x}"),
            "toBlock": format!("{to_block:#x}"),
        }]);
        let Value::Array(entries) = self.rpc("eth_getLogs", query).await? else {
            return Ok(Vec::new());
        };
        let object = |entry| match entry {
            Value::Object(fields) => Some(fields),
            _ => None,
        };
        Ok(entries.into_iter().filter_map(object).collect())
    }

    async fn rpc(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let request = Request::post_json(&self.endpoint, &body)?;
        let response = send_with_backoff(&*self.client, &request, &self.backoff).await?;
        if response.status >= 400 {
            let shown = self.quoted(&response.text());
            return Err(NodeError(format!("HTTP {}: {shown}", response.status)).into());
        }
        match response.parse()? {
            Value::Object(mut answer) if answer.contains_key("result") => {
                Ok(answer.remove("result").unwrap_or_default())
            }
            other => {
                let error = match &other {
                    Value::Object(answer) => answer.get("error").unwrap_or(&Value::Null),
                    whole => whole,
                };
                let shown = self.quoted(&error.to_string());
                Err(NodeError(format!("{method} failed: {shown}")).into())
            }
        }
    }

    /// Each call's return data in order, `None` where it reverted.
    ///
    /// Chunks run one after another: concurrency is what the rate limiter punishes, and the chunks
    /// are few.
    pub async fn multicall(&self, calls: &[Call]) -> anyhow::Result<Vec<Option<Vec<u8>>>> {
        let mut all = Vec::with_capacity(calls.len());
        for chunk in calls.chunks(self.chunk) {
            let pairs: Vec<_> = chunk.iter().map(|c| (&*c.target, &*c.data)).collect();
            let raw = self.eth_call(MULTICALL3, &abi::aggregate3(&pairs)?).await?;
            let results = abi::decode_aggregate3(&raw)?;
            if results.len() != chunk.len() {
                let message = "multicall returned a different number of results";
                return Err(NodeError(message.into()).into());
            }
            all.extend(results);
        }
        Ok(all)
    }
}

/// Sends `request`, and again after each of the `backoff` delays while the node says it is asked too
/// often.
pub async fn send_with_backoff(
    client: &dyn HttpClient,
    request: &Request,
    backoff: &[Duration],
) -> Result<Response, HttpError> {
    let mut response = client.send(request.clone()).await?;
    for delay in backoff {
        if !rate_limited(&response) {
            break;
        }
        tokio::time::sleep(*delay).await;
        response = client.send(request.clone()).await?;
    }
    Ok(response)
}

/// Whether Infura said "Too Many Requests", as a status or in the body.
///
/// A JSON-RPC batch carries the error per entry, so one rate-limited entry marks the whole batch: the
/// rest is retried with it rather than reported as an unreachable chain.
pub fn rate_limited(response: &Response) -> bool {
    let limited = |entry: &Value| entry["error"]["code"].as_i64() == Some(RATE_LIMITED_CODE);
    response.status == 429
        || match response.parse::<Value>() {
            Ok(Value::Array(entries)) => entries.iter().any(limited),
            Ok(entry) => limited(&entry),
            Err(_) => false,
        }
}
