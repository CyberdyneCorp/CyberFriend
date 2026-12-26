//! Wikipedia, read-only, with no credential to hold.
//!
//! It needs no key, so a deployment that has configured nothing still has one way to say "the
//! internet says".
//!
//! Two tools, because a person asks two different questions: `search` is "what pages are there about
//! this", and `summary` is "tell me what this is", the lead extract of the best match. Both read the
//! MediaWiki action API. The REST summary endpoint takes an exact title, which would mean a second
//! round trip and a title guessed by the model.
use std::sync::Arc;

use async_trait::async_trait;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;

use super::{
    provider::{WebSource, identified, web_tool},
    results::{WIKIPEDIA_SERVER, WebResult, result, text_of},
};
use crate::{
    http::{HttpClient, Request},
    mcp_client::session::DiscoveredTool,
};

pub const WIKIPEDIA_ENDPOINT: &str = "https://en.wikipedia.org/w/api.php";
pub const SEARCH: &str = "search";
pub const SUMMARY: &str = "summary";
pub const TOOLS: [&str; 2] = [SEARCH, SUMMARY];

/// Extract length is capped by the API as well as locally: asking for less costs less to transfer.
const EXTRACT_CHARS: &str = "1200";
const SUMMARY_CANDIDATES: &str = "3";

const SEARCH_DESCRIPTION: &str = "Search Wikipedia encyclopedia articles on the public internet for \
     background information, a definition, definitions, history, a person, people, places, \
     companies, science and technology. Returns article titles, links and matching snippets.";
const SUMMARY_DESCRIPTION: &str = "Read the Wikipedia summary of a public topic from the internet: \
     what something is, who someone is, an overview, a definition, the meaning or history of a term, \
     with a link to the full encyclopedia article.";

/// Everything but what Python's `quote` leaves alone.
const IN_A_TITLE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~');

/// The MediaWiki action API.
pub struct Wikipedia {
    client: Arc<dyn HttpClient>,
    endpoint: String,
}

impl Wikipedia {
    pub fn new(client: Arc<dyn HttpClient>) -> Self {
        Self {
            client: identified(client),
            endpoint: WIKIPEDIA_ENDPOINT.into(),
        }
    }

    pub fn with_endpoint(self, endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            ..self
        }
    }

    async fn search(&self, query: &str, max_results: usize) -> anyhow::Result<Vec<WebResult>> {
        let limit = max_results.to_string();
        let parameters = [
            ("action", "query"),
            ("list", "search"),
            ("srsearch", query),
            ("srlimit", &limit),
            ("srprop", "snippet"),
            ("format", "json"),
            ("formatversion", "2"),
        ];
        let found = self.get(&parameters).await?;
        let hits = found["search"].as_array().into_iter().flatten();
        Ok(hits.map(|hit| self.article(hit, "snippet")).collect())
    }

    async fn summary(&self, query: &str) -> anyhow::Result<Vec<WebResult>> {
        let parameters = [
            ("action", "query"),
            ("generator", "search"),
            ("gsrsearch", query),
            ("gsrlimit", SUMMARY_CANDIDATES),
            ("prop", "extracts|info"),
            // The lead section only, as plain text: the full article is megabytes and the lead is the
            // part that answers "what is".
            ("exintro", "1"),
            ("explaintext", "1"),
            ("exchars", EXTRACT_CHARS),
            ("exlimit", "max"),
            ("inprop", "url"),
            ("format", "json"),
            ("formatversion", "2"),
        ];
        let found = self.get(&parameters).await?;
        let mut pages: Vec<_> = found["pages"].as_array().into_iter().flatten().collect();
        // A generator returns pages in arbitrary order and states the search rank separately.
        let last = i64::try_from(pages.len())?;
        pages.sort_by_key(|page| page["index"].as_i64().unwrap_or(last));
        let article = |page| self.article(page, "extract");
        Ok(pages.into_iter().map(article).collect())
    }

    /// The `query` part of the answer.
    async fn get(&self, parameters: &[(&str, &str)]) -> anyhow::Result<Value> {
        let request = Request::get(&self.endpoint)?.query(parameters.iter().copied());
        let mut answer: Value = self.client.send(request).await?.successful()?.parse()?;
        Ok(answer.get_mut("query").map(Value::take).unwrap_or_default())
    }

    fn article(&self, page: &Value, body: &str) -> WebResult {
        let [title, url, body] = ["title", "fullurl", body].map(|field| text_of(&page[field]));
        let url = match url {
            "" => self.article_url(title),
            url => url.into(),
        };
        result(title, &url, body, "Wikipedia").0
    }

    /// On the wiki the API belongs to, so that a deployment pointed at another language or a mirror
    /// still returns links that resolve.
    fn article_url(&self, title: &str) -> String {
        if title.is_empty() {
            return String::new();
        }
        let host = self.endpoint.find("://").map_or(0, |at| at + 3);
        let path = self.endpoint[host..].find(['/', '?', '#']);
        let root = &self.endpoint[..path.map_or(self.endpoint.len(), |at| host + at)];
        let title = title.replace(' ', "_");
        format!("{root}/wiki/{}", utf8_percent_encode(&title, IN_A_TITLE))
    }
}

#[async_trait]
impl WebSource for Wikipedia {
    fn server(&self) -> &str {
        WIKIPEDIA_SERVER
    }

    fn tools(&self) -> Vec<DiscoveredTool> {
        vec![
            web_tool(SEARCH, SEARCH_DESCRIPTION),
            web_tool(SUMMARY, SUMMARY_DESCRIPTION),
        ]
    }

    async fn fetch(
        &self,
        tool: &str,
        query: &str,
        max_results: usize,
    ) -> anyhow::Result<Vec<WebResult>> {
        match tool {
            SUMMARY => self.summary(query).await,
            _ => self.search(query, max_results).await,
        }
    }
}
