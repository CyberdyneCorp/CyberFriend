//! Read-only readers for the external systems we are configured to follow.
//!
//! Three properties hold for every source here:
//!
//! - **Read-only by construction.** There is no write path to call.
//! - **Failure is indistinguishable.** Missing, forbidden and refused are all `None`: reporting
//!   which would confirm that a document exists to whoever posted the link.
//! - **Membership is reported, not judged.** A fetch returns the containers (shared drive, folder,
//!   workspace) the document lives in, and the policy decides whether those are shared with the
//!   team.
//!
//! The credential is on the HTTP client, which [`drive_client`] and [`notion_client`] build, so a
//! source never holds more access than whoever constructed it handed over. A credential that can
//! read more than the team can is refused at start by `ExternalPolicy::verify_credentials`;
//! nothing here can compensate if it is wrong.
use std::{
    collections::BTreeSet,
    sync::{Arc, LazyLock},
    time::Duration,
};

use async_trait::async_trait;
use cyberfriend_core::{
    app::documents::{model::FetchedExternal, ports::ExternalDocumentSource},
    pytext::strip,
};
use regex::Regex;
use reqwest::{
    Client, Response, StatusCode, Url,
    header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue},
    redirect::Policy,
};
use serde_json::{Map, Value};

use super::http::{read, send};

pub const DRIVE_API: &str = "https://www.googleapis.com/drive/v3/files";
pub const NOTION_API: &str = "https://api.notion.com/v1";
pub const NOTION_VERSION: &str = "2022-06-28";

static DRIVE_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"/d/([A-Za-z0-9_-]{10,})|[?&]id=([A-Za-z0-9_-]{10,})").expect("valid pattern")
});
static NOTION_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([0-9a-fA-F]{32})|([0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12})")
        .expect("valid pattern")
});

/// The format a Google Docs file is exported to; it has no bytes of its own. Plain text keeps the
/// parser on the smallest, least attackable path.
fn export_type(media_type: &str) -> Option<&'static str> {
    match media_type {
        "application/vnd.google-apps.document" => Some("text/plain"),
        "application/vnd.google-apps.spreadsheet" => Some("text/csv"),
        _ => None,
    }
}

fn first_group<'a>(pattern: &Regex, url: &'a str) -> Option<&'a str> {
    let found = pattern.captures(url)?;
    found.get(1).or(found.get(2)).map(|id| id.as_str())
}

/// The response, if it is a success. 403 and 404 deliberately collapse together here.
async fn get(
    client: &Client,
    url: &str,
    parameters: &[(&str, &str)],
    timeout: Duration,
) -> anyhow::Result<Option<Response>> {
    let url = Url::parse_with_params(url, parameters)?;
    let response = send(client.get(url), timeout).await.ok();
    Ok(response.filter(|response| response.status() == StatusCode::OK))
}

async fn get_json(
    client: &Client,
    url: &str,
    parameters: &[(&str, &str)],
    timeout: Duration,
) -> anyhow::Result<Option<Map<String, Value>>> {
    let Some(response) = get(client, url, parameters, timeout).await? else {
        return Ok(None);
    };
    let Ok(body) = read(response, usize::MAX, timeout).await else {
        return Ok(None);
    };
    match serde_json::from_slice(&body)? {
        Value::Object(fields) => Ok(Some(fields)),
        _ => Ok(None),
    }
}

async fn get_bytes(
    client: &Client,
    url: &str,
    parameters: &[(&str, &str)],
    max_bytes: usize,
    timeout: Duration,
) -> anyhow::Result<Option<Vec<u8>>> {
    let Some(response) = get(client, url, parameters, timeout).await? else {
        return Ok(None);
    };
    Ok(read(response, max_bytes, timeout).await.ok())
}

/// A field that holds a text which is not empty.
fn text<'a>(fields: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    fields.get(name)?.as_str().filter(|text| !text.is_empty())
}

/// Drive, read-only, through a credential scoped to what the team shares.
pub struct GoogleDriveSource {
    client: Client,
    api: String,
}

impl GoogleDriveSource {
    pub const NAME: &str = "drive";

    pub fn new(client: Client) -> Self {
        Self::with_api(client, DRIVE_API)
    }

    pub fn with_api(client: Client, api: impl Into<String>) -> Self {
        let api = api.into();
        Self { client, api }
    }

    pub fn file_id(url: &str) -> Option<&str> {
        first_group(&DRIVE_ID, url)
    }
}

#[async_trait]
impl ExternalDocumentSource for GoogleDriveSource {
    fn name(&self) -> &str {
        Self::NAME
    }

    async fn fetch(
        &self,
        url: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> anyhow::Result<Option<FetchedExternal>> {
        let Some(id) = Self::file_id(url) else {
            return Ok(None);
        };
        let file = format!("{}/{id}", self.api);
        let about = [
            ("fields", "id,name,mimeType,parents,driveId,modifiedTime"),
            ("supportsAllDrives", "true"),
        ];
        let Some(about) = get_json(&self.client, &file, &about, timeout).await? else {
            return Ok(None);
        };

        let own_type = text(&about, "mimeType").unwrap_or("application/octet-stream");
        let export = export_type(own_type);
        let data = if let Some(export) = export {
            let url = format!("{file}/export");
            let parameters = [("mimeType", export)];
            get_bytes(&self.client, &url, &parameters, max_bytes, timeout).await?
        } else {
            let parameters = [("alt", "media"), ("supportsAllDrives", "true")];
            get_bytes(&self.client, &file, &parameters, max_bytes, timeout).await?
        };
        let Some(data) = data else {
            return Ok(None);
        };

        let parents = about.get("parents").and_then(Value::as_array);
        let containers = parents
            .into_iter()
            .flatten()
            .chain(about.get("driveId"))
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        Ok(Some(FetchedExternal {
            data,
            filename: text(&about, "name").unwrap_or(id).to_owned(),
            media_type: export.unwrap_or(own_type).to_owned(),
            revision: text(&about, "modifiedTime").map(str::to_owned),
            containers,
        }))
    }
}

/// Notion pages, read-only, rendered to plain text before parsing.
pub struct NotionSource {
    client: Client,
    api: String,
}

impl NotionSource {
    pub const NAME: &str = "notion";

    /// The most that Notion returns at once. Longer pages are cut off there.
    const MAX_BLOCKS: &str = "100";

    pub fn new(client: Client) -> Self {
        Self::with_api(client, NOTION_API)
    }

    pub fn with_api(client: Client, api: impl Into<String>) -> Self {
        let api = api.into();
        Self { client, api }
    }

    pub fn page_id(url: &str) -> Option<&str> {
        first_group(&NOTION_ID, url)
    }
}

#[async_trait]
impl ExternalDocumentSource for NotionSource {
    fn name(&self) -> &str {
        Self::NAME
    }

    async fn fetch(
        &self,
        url: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> anyhow::Result<Option<FetchedExternal>> {
        let Some(id) = Self::page_id(url) else {
            return Ok(None);
        };
        let page = format!("{}/pages/{id}", self.api);
        let Some(page) = get_json(&self.client, &page, &[], timeout).await? else {
            return Ok(None);
        };
        let blocks = format!("{}/blocks/{id}/children", self.api);
        let size = [("page_size", Self::MAX_BLOCKS)];
        let Some(blocks) = get_json(&self.client, &blocks, &size, timeout).await? else {
            return Ok(None);
        };

        let mut data = notion_text(&blocks).into_bytes();
        data.truncate(max_bytes);
        Ok(Some(FetchedExternal {
            data,
            filename: format!("{id}.md"),
            media_type: "text/markdown".into(),
            revision: text(&page, "last_edited_time").map(str::to_owned),
            containers: notion_containers(&page),
        }))
    }
}

/// Where the page lives, as Notion reports it.
fn notion_containers(page: &Map<String, Value>) -> BTreeSet<String> {
    let parent = page.get("parent");
    ["workspace_id", "database_id", "page_id"]
        .into_iter()
        .filter_map(|key| parent?.get(key)?.as_str())
        .map(str::to_owned)
        .collect()
}

/// Flattens a block list to markdown-like lines. Headings become `#`, so the chunker can use them
/// as boundaries.
fn notion_text(blocks: &Map<String, Value>) -> String {
    let blocks = blocks.get("results").and_then(Value::as_array);
    let lines: Vec<_> = blocks
        .into_iter()
        .flatten()
        .filter_map(notion_line)
        .collect();
    lines.join("\n\n")
}

fn notion_line(block: &Value) -> Option<String> {
    let kind = block.get("type")?.as_str()?;
    let spans = block.get(kind)?.get("rich_text")?.as_array()?;
    let text: String = spans
        .iter()
        .filter_map(|span| span.get("plain_text")?.as_str())
        .collect();
    let text = strip(&text);
    if text.is_empty() {
        return None;
    }
    let level = kind
        .strip_prefix("heading_")
        .and_then(|level| level.chars().last()?.to_digit(10));
    Some(match level {
        Some(level) => format!("{} {text}", "#".repeat(level as usize)),
        None => text.to_owned(),
    })
}

/// A client that sends the credential, and follows no redirect: one could carry the credential to
/// another host.
fn client(
    access_token: &str,
    connect_timeout: Duration,
    mut headers: HeaderMap,
) -> anyhow::Result<Client> {
    let mut credential = HeaderValue::from_str(&format!("Bearer {access_token}"))?;
    credential.set_sensitive(true);
    headers.insert(AUTHORIZATION, credential);
    Ok(Client::builder()
        .default_headers(headers)
        .connect_timeout(connect_timeout)
        .redirect(Policy::none())
        .build()?)
}

/// A client carrying the Drive credential.
pub fn drive_client(access_token: &str, connect_timeout: Duration) -> anyhow::Result<Client> {
    client(access_token, connect_timeout, HeaderMap::new())
}

/// A client carrying the Notion credential and the API version it expects.
pub fn notion_client(access_token: &str, connect_timeout: Duration) -> anyhow::Result<Client> {
    let version = (
        HeaderName::from_static("notion-version"),
        HeaderValue::from_static(NOTION_VERSION),
    );
    client(
        access_token,
        connect_timeout,
        [version].into_iter().collect(),
    )
}

/// The configured sources. A name with no reader here is not an error, but nothing follows links
/// into it.
pub fn build_sources(
    names: &BTreeSet<String>,
    client: &Client,
) -> Vec<Arc<dyn ExternalDocumentSource>> {
    let mut built: Vec<Arc<dyn ExternalDocumentSource>> = Vec::new();
    for name in names {
        match name.as_str() {
            GoogleDriveSource::NAME => built.push(Arc::new(GoogleDriveSource::new(client.clone()))),
            NotionSource::NAME => built.push(Arc::new(NotionSource::new(client.clone()))),
            _ => tracing::warn!(source = name, "document.unknown_external_source"),
        }
    }
    built
}
