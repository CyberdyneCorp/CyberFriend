//! `cyberfriend probe <url>`: the container's health check, in an image without a shell tool that
//! speaks HTTP.
use std::time::Duration;

use anyhow::ensure;

const TIMEOUT: Duration = Duration::from_secs(5);

/// Fails unless `url` answers 200.
pub async fn run(url: &str) -> anyhow::Result<()> {
    let client = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .no_proxy()
        .build()?;
    let status = client.get(url).send().await?.status();
    ensure!(status == reqwest::StatusCode::OK, "{url} answered {status}");
    Ok(())
}
