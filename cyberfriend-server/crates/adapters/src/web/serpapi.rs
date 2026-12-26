//! Google, through SerpApi, with a key that may simply not exist.
//!
//! Without a key this source is not built, so the tool never reaches the registry: a present but
//! failing tool would have the reasoning loop plan around a capability the deployment never bought.
//!
//! The key belongs to the deployment and buys the same public results for everyone. It travels as a
//! query parameter because the API takes no other form of auth, so no message here holds a URL.
use std::sync::Arc;

use anyhow::{bail, ensure};
use async_trait::async_trait;
use serde_json::Value;

use super::{
    provider::{WebSource, identified, web_tool},
    results::{SERPAPI_SERVER, WebResult, result, text_of},
};
use crate::{
    http::{HttpClient, Request},
    mcp_client::session::DiscoveredTool,
};

pub const SERPAPI_ENDPOINT: &str = "https://serpapi.com/search.json";
pub const SEARCH: &str = "search";
pub const TOOLS: [&str; 1] = [SEARCH];

const SEARCH_DESCRIPTION: &str = "Search the public web and internet with Google for current news, \
     documentation, docs, a product, prices, an outage or outages, a release, releases, versions, \
     errors, and anything latest, recent or outside this Discord server. Returns page titles, links \
     and snippets.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("SerpApi requires an API key; omit the provider instead")]
pub struct MissingKey;

/// SerpApi's Google engine.
pub struct SerpApi {
    client: Arc<dyn HttpClient>,
    endpoint: String,
    api_key: String,
}

impl SerpApi {
    pub fn new(client: Arc<dyn HttpClient>, api_key: &str) -> Result<Self, MissingKey> {
        if api_key.is_empty() {
            return Err(MissingKey);
        }
        Ok(Self {
            client: identified(client),
            endpoint: SERPAPI_ENDPOINT.into(),
            api_key: api_key.into(),
        })
    }

    pub fn with_endpoint(self, endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            ..self
        }
    }
}

#[async_trait]
impl WebSource for SerpApi {
    fn server(&self) -> &str {
        SERPAPI_SERVER
    }

    fn tools(&self) -> Vec<DiscoveredTool> {
        vec![web_tool(SEARCH, SEARCH_DESCRIPTION)]
    }

    fn secret(&self) -> &str {
        &self.api_key
    }

    async fn fetch(
        &self,
        _tool: &str,
        query: &str,
        max_results: usize,
    ) -> anyhow::Result<Vec<WebResult>> {
        // The query, the result count and the key. Nothing about the channel it was asked in, the
        // person who asked, or anything the corpus holds.
        let request = Request::get(&self.endpoint)?.query([
            ("engine", "google"),
            ("q", query),
            ("num", &max_results.to_string()),
            ("api_key", &self.api_key),
        ]);
        let response = self.client.send(request).await?;
        if response.status != 200 {
            bail!("serpapi returned HTTP {}", response.status);
        }
        let payload: Value = response.parse()?;
        ensure!(
            text_of(&payload["error"]).is_empty(),
            "serpapi reported an error for this query"
        );
        let hits = payload["organic_results"].as_array().into_iter().flatten();
        Ok(hits.map(organic).collect())
    }
}

fn organic(hit: &Value) -> WebResult {
    let [title, link, snippet] = ["title", "link", "snippet"].map(|field| text_of(&hit[field]));
    result(title, link, snippet, "Google").0
}
