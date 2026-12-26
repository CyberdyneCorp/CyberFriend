//! Bounded retrieval of attachment bytes.
//!
//! Attachments are fetched when the message is ingested rather than by keeping the link, because
//! Discord's CDN URLs expire.
//!
//! The size limit applies to the bytes as they arrive rather than to a Content-Length header,
//! because the header is a claim.
use std::time::Duration;

use async_trait::async_trait;
use cyberfriend_core::app::documents::ports::ContentFetcher;
use reqwest::{Client, RequestBuilder, Response, redirect::Policy};
use tokio::time::timeout;

const MAX_REDIRECTS: usize = 3;

/// Why a download was given up.
#[derive(Debug, thiserror::Error)]
pub(super) enum Abandoned {
    #[error("the response is larger than the limit")]
    TooLarge,
    #[error("the server took too long")]
    TimedOut(#[from] tokio::time::error::Elapsed),
    #[error(transparent)]
    Failed(#[from] reqwest::Error),
}

/// Sends a request. The time limit covers everything up to the response's headers.
pub(super) async fn send(request: RequestBuilder, limit: Duration) -> Result<Response, Abandoned> {
    Ok(timeout(limit, request.send()).await??)
}

/// Reads a body, abandoning it mid-stream at the size limit: a server that keeps sending must not
/// decide how much memory we spend. The time limit applies to the wait for each piece.
pub(super) async fn read(
    mut response: Response,
    max_bytes: usize,
    limit: Duration,
) -> Result<Vec<u8>, Abandoned> {
    let mut body = Vec::new();
    while let Some(piece) = timeout(limit, response.chunk()).await?? {
        if body.len() + piece.len() > max_bytes {
            return Err(Abandoned::TooLarge);
        }
        body.extend_from_slice(&piece);
    }
    Ok(body)
}

/// A [`ContentFetcher`] that gives up rather than reading without limit.
pub struct BoundedHttpFetcher {
    client: Client,
}

impl BoundedHttpFetcher {
    /// Follows a few redirects, never off http(s).
    pub fn new() -> reqwest::Result<Self> {
        Self::with_redirects(Policy::limited(MAX_REDIRECTS))
    }

    /// For a caller that has already decided which hosts may be reached: a redirect would take the
    /// request somewhere that decision never saw, so it counts as a failure.
    pub fn without_redirects() -> reqwest::Result<Self> {
        Self::with_redirects(Policy::none())
    }

    fn with_redirects(policy: Policy) -> reqwest::Result<Self> {
        let client = Client::builder().redirect(policy).build()?;
        Ok(Self { client })
    }

    async fn download(
        &self,
        url: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<Option<Vec<u8>>, Abandoned> {
        let response = send(self.client.get(url), timeout).await?;
        // A redirect only gets here when they are not followed, and is not the file.
        if response.status().as_u16() >= 300 {
            return Ok(None);
        }
        read(response, max_bytes, timeout).await.map(Some)
    }
}

fn is_http(url: &str) -> bool {
    let url = url.to_lowercase();
    url.starts_with("http://") || url.starts_with("https://")
}

#[async_trait]
impl ContentFetcher for BoundedHttpFetcher {
    async fn fetch(
        &self,
        url: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        if !is_http(url) {
            return Ok(None);
        }
        Ok(match self.download(url, max_bytes, timeout).await {
            Ok(found) => found,
            Err(Abandoned::TooLarge) => {
                tracing::info!(url, "document.fetch_too_large");
                None
            }
            Err(_) => {
                tracing::info!(url, "document.fetch_failed");
                None
            }
        })
    }
}
