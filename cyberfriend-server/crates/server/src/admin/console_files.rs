//! The built interface, served from a directory.
//!
//! Read-only and confined to that directory: `..` cannot leave it, and neither can a symlink in it.
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
};
use chrono::{DateTime, Utc};

use super::http::{Request, content, plain, redirect};

pub struct ConsoleFiles {
    /// Resolved, so what a request resolves to can be compared with it.
    root: PathBuf,
}

/// A file as found: where it is, and what a browser compares its copy with.
struct Found {
    path: PathBuf,
    modified: DateTime<Utc>,
    tag: String,
}

impl ConsoleFiles {
    /// `None` when there is no such directory.
    pub fn open(directory: &Path) -> Option<Self> {
        let root = directory.canonicalize().ok()?;
        root.is_dir().then_some(Self { root })
    }

    pub async fn serve(&self, request: &Request) -> anyhow::Result<Response> {
        let path = self.resolve(&request.path).await;
        if let Some(path) = &path {
            if let Some(file) = file(path).await? {
                return file.answer(StatusCode::OK, &request.headers).await;
            }
            if let Some(index) = self.index_of(path).await? {
                if !request.path.ends_with('/') {
                    let url = request.url_with_path(&format!("{}/", request.path));
                    return Ok(redirect(StatusCode::TEMPORARY_REDIRECT, &url));
                }
                return index.answer(StatusCode::OK, &request.headers).await;
            }
        }
        match file(&self.root.join("404.html")).await? {
            // Always whole: "not modified" would turn the 404 into a success.
            Some(page) => page.answer(StatusCode::NOT_FOUND, &HeaderMap::new()).await,
            None => Ok(plain(StatusCode::NOT_FOUND, "Not Found")),
        }
    }

    /// Where a request's path leads, if it leads to something inside the directory.
    async fn resolve(&self, path: &str) -> Option<PathBuf> {
        let mut parts: Vec<&str> = Vec::new();
        for part in path.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop()?;
                }
                part => parts.push(part),
            }
        }
        let inside = self.root.join(parts.join("/"));
        let real = tokio::fs::canonicalize(inside).await.ok()?;
        real.starts_with(&self.root).then_some(real)
    }

    async fn index_of(&self, directory: &Path) -> anyhow::Result<Option<Found>> {
        let index = tokio::fs::canonicalize(directory.join("index.html")).await;
        match index {
            Ok(index) if index.starts_with(&self.root) => file(&index).await,
            _ => Ok(None),
        }
    }
}

/// The file at `path`, or `None` when it is something else or nothing.
async fn file(path: &Path) -> anyhow::Result<Option<Found>> {
    let Ok(metadata) = tokio::fs::metadata(path).await else {
        return Ok(None);
    };
    if !metadata.is_file() {
        return Ok(None);
    }
    let modified = metadata.modified()?;
    let since_epoch = modified.duration_since(SystemTime::UNIX_EPOCH)?;
    Ok(Some(Found {
        path: path.to_owned(),
        modified: modified.into(),
        tag: format!("\"{:x}-{:x}\"", since_epoch.as_nanos(), metadata.len()),
    }))
}

impl Found {
    async fn answer(&self, status: StatusCode, headers: &HeaderMap) -> anyhow::Result<Response> {
        let mut response = if self.is_current(headers) {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            response
        } else {
            let body = tokio::fs::read(&self.path).await?;
            let mut response = content(status, media_type(&self.path), body);
            let modified = self
                .modified
                .format("%a, %d %b %Y %H:%M:%S GMT")
                .to_string();
            let modified = HeaderValue::try_from(modified)?;
            response
                .headers_mut()
                .insert(header::LAST_MODIFIED, modified);
            response
        };
        let tag = HeaderValue::try_from(&self.tag)?;
        response.headers_mut().insert(header::ETAG, tag);
        Ok(response)
    }

    /// Whether the browser's copy is still this file. The date is read only when no tag was sent.
    fn is_current(&self, headers: &HeaderMap) -> bool {
        let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
        if let Some(tags) = text(header::IF_NONE_MATCH) {
            let mut tags = tags.split(',').map(str::trim);
            return tags.any(|tag| tag == "*" || tag.trim_start_matches("W/") == self.tag);
        }
        let since = text(header::IF_MODIFIED_SINCE);
        let since = since.and_then(|since| DateTime::parse_from_rfc2822(since).ok());
        since.is_some_and(|since| since.timestamp() >= self.modified.timestamp())
    }
}

/// The types an interface bundle holds. Text is always UTF-8.
fn media_type(path: &Path) -> &'static str {
    let extension = path.extension().and_then(|extension| extension.to_str());
    match extension.unwrap_or_default().to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/vnd.microsoft.icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => "text/plain; charset=utf-8",
    }
}
