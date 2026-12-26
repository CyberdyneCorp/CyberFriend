//! Outbound HTTP, answered by host.
//!
//! Every provider sends through [`FakeWeb`], and so does the download of a voice message. A host that
//! nobody scripted is refused and written down, so the turn fails even where the provider swallows the
//! error: a scenario that reaches somewhere new has changed, and should say so.
//!
//! The default answers are shaped like the real ones and hold nothing: a wallet with no positions on
//! any chain, and no prices.
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use async_trait::async_trait;
use cyberfriend_adapters::{
    chain::node::MULTICALL3,
    http::{HttpClient, HttpError, Request, Response},
};
use cyberfriend_core::{app::documents::ports::ContentFetcher, testing::Shared};
use reqwest::Method;
use serde_json::{Value, json};

pub use crate::chain::Client as Handler;
use crate::chain::{body, client, decode_aggregate3_call, encode_aggregate3_result, hexed};

pub const INFURA_HOSTS: [&str; 3] = [
    "mainnet.infura.io",
    "base-mainnet.infura.io",
    "arbitrum-mainnet.infura.io",
];
pub const BLOCKSCOUT_HOSTS: [&str; 3] = [
    "eth.blockscout.com",
    "base.blockscout.com",
    "arbitrum.blockscout.com",
];
pub const PRICE_HOST: &str = "api.coingecko.com";
pub const CDN_HOST: &str = "cdn.discordapp.com";
/// Where voice questions are transcribed, unless `MEDIA_BASE_URL` says otherwise.
pub const MEDIA_HOST: &str = "api.openai.com";

fn rpc_result(call: &Value) -> Value {
    let zeros = |words: usize| json!(format!("0x{}", "0".repeat(64 * words)));
    let asked = &call["params"][0];
    match call["method"].as_str() {
        Some("eth_blockNumber") => json!("0x1312d00"),
        Some("eth_getLogs") => json!([]),
        Some("eth_call")
            if asked["to"]
                .as_str()
                .is_some_and(|to| to.to_lowercase() == MULTICALL3) =>
        {
            // As many zeros as were asked for: a batch that comes back short is an error of the node,
            // not a wallet that holds nothing.
            let count = decode_aggregate3_call(asked["data"].as_str().unwrap()).len();
            json!(hexed(&encode_aggregate3_result(&vec![
                Some(vec![0; 32]);
                count
            ])))
        }
        // Wide enough for any tuple that is read, and empty to anything of variable length.
        Some("eth_call") => zeros(12),
        _ => zeros(1),
    }
}

/// A node that knows of nothing: every read is zero, every search of the logs empty.
pub fn empty_node() -> Handler {
    client(|request| {
        let answer =
            |call: &Value| json!({"jsonrpc": "2.0", "id": call["id"], "result": rpc_result(call)});
        let asked = body(request);
        let replies = match asked.as_array() {
            Some(calls) => calls.iter().map(answer).collect(),
            None => answer(&asked),
        };
        Ok(Response::json(200, &replies))
    })
}

/// The same document for everything.
pub fn document(document: Value) -> Handler {
    client(move |_| Ok(Response::json(200, &document)))
}

/// A CDN that answers every path with `data`.
pub fn bytes(data: Vec<u8>) -> Handler {
    client(move |_| Ok(Response::new(200, data.clone())))
}

/// An OpenAI-compatible transcription that hears these words in whatever it is sent.
pub fn transcription(words: &'static str) -> Handler {
    client(move |request| {
        let asked =
            request.method == Method::POST && request.url.path().ends_with("/audio/transcriptions");
        Ok(match asked {
            true => Response::json(200, &json!({"text": words})),
            false => Response::json(404, &json!({"error": "not found"})),
        })
    })
}

/// Every request the process makes, answered by host and kept.
pub struct FakeWeb {
    handlers: Shared<BTreeMap<String, Handler>>,
    pub calls: Shared<Vec<Request>>,
    /// Kept, because the provider that asked swallows the error.
    pub refused: Shared<Vec<String>>,
}

impl Default for FakeWeb {
    fn default() -> Self {
        let web = Self::empty();
        for host in INFURA_HOSTS {
            web.script(host, empty_node());
        }
        for host in BLOCKSCOUT_HOSTS {
            web.script(
                host,
                document(json!({"items": [], "next_page_params": null})),
            );
        }
        web.script(PRICE_HOST, document(json!({})));
        web
    }
}

impl FakeWeb {
    /// One that answers for no host.
    pub fn empty() -> Self {
        Self {
            handlers: Shared::default(),
            calls: Shared::default(),
            refused: Shared::default(),
        }
    }

    /// Answers `host` with `handler` from now on.
    pub fn script(&self, host: &str, handler: Handler) {
        self.handlers.lock().insert(host.to_owned(), handler);
    }

    /// Answers for `host` no more, as if nothing ever had.
    pub fn unscript(&self, host: &str) {
        self.handlers.lock().remove(host).unwrap();
    }

    pub fn hosts_since(&self, count: usize) -> BTreeSet<String> {
        let calls = self.calls.lock();
        calls[count..]
            .iter()
            .map(|call| call.host().to_owned())
            .collect()
    }

    /// The requests to one host.
    pub fn sent_to(&self, host: &str) -> Vec<Request> {
        let calls = self.calls.lock();
        calls
            .iter()
            .filter(|call| call.host() == host)
            .cloned()
            .collect()
    }

    pub fn count(&self) -> usize {
        self.calls.lock().len()
    }

    /// Whether a chain was read about `address` since the first `count` requests.
    pub fn read_about(&self, address: &str, count: usize) -> bool {
        let holder = address.to_lowercase();
        let calls = self.calls.lock()[count..].to_vec();
        let explored = calls
            .iter()
            .filter_map(|call| call.param("holder_address_hash"));
        let asked = self.rpc_calls_since(count);
        let mut asked = asked.iter().map(|call| call.to_string().to_lowercase());
        explored
            .map(|hash| hash.to_lowercase())
            .any(|hash| hash == holder)
            || asked.any(|call| call.contains(&holder[2..]))
    }

    /// Every call sent to a node since the first `count` requests, batches unfolded.
    pub fn rpc_calls_since(&self, count: usize) -> Vec<Value> {
        let calls = self.calls.lock();
        let to_nodes = calls[count..]
            .iter()
            .filter(|call| INFURA_HOSTS.contains(&call.host()));
        to_nodes
            .flat_map(|call| match body(call) {
                Value::Array(calls) => calls,
                call => vec![call],
            })
            .collect()
    }
}

#[async_trait]
impl HttpClient for FakeWeb {
    async fn send(&self, request: Request) -> Result<Response, HttpError> {
        self.calls.lock().push(request.clone());
        let handler = self.handlers.lock().get(request.host()).cloned();
        let Some(handler) = handler else {
            let host = request.host().to_owned();
            self.refused.lock().push(host.clone());
            return Err(HttpError::Connection(format!("no fixture for {host}")));
        };
        handler.send(request).await
    }
}

/// Downloads as the real one does: a refusal, a redirect or too much is no file.
#[async_trait]
impl ContentFetcher for FakeWeb {
    async fn fetch(
        &self,
        url: &str,
        max_bytes: usize,
        _timeout: Duration,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        let response = self.send(Request::get(url)?).await;
        let Ok(file) = response.and_then(Response::successful) else {
            return Ok(None);
        };
        Ok((file.body.len() <= max_bytes).then_some(file.body))
    }
}
