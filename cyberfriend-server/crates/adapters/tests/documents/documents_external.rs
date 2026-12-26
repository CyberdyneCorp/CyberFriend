//! The external readers and the attachment fetcher, against a local server.
//!
//! A fetch reports the containers a document lives in so the policy can judge scope, and every
//! kind of failure looks identical from outside: the difference between a 404 and a 403 is the
//! fact that the document exists.
use std::{collections::BTreeSet, time::Duration};

use cyberfriend_adapters::documents::{
    external::{
        GoogleDriveSource, NOTION_VERSION, NotionSource, build_sources, drive_client, notion_client,
    },
    http::BoundedHttpFetcher,
};
use cyberfriend_core::app::documents::{
    model::FetchedExternal,
    ports::{ContentFetcher, ExternalDocumentSource},
};
use reqwest::Client;
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, query_param, query_param_is_missing},
};

const DRIVE_FILE: &str = "https://drive.google.com/file/d/FILE1234567/view";
const NOTION_PAGE: &str = "https://www.notion.so/team/Spec-0123456789abcdef0123456789abcdef";
const TIMEOUT: Duration = Duration::from_secs(5);

fn set(values: &[&str]) -> BTreeSet<String> {
    values.iter().map(|v| (*v).to_owned()).collect()
}

fn about(media_type: &str) -> Value {
    json!({
        "id": "FILE1234567",
        "name": "spec.md",
        "mimeType": media_type,
        "parents": ["team-drive"],
        "driveId": "the-drive",
        "modifiedTime": "2026-09-01T00:00:00Z",
    })
}

async fn drive_with(about: Value, body: &[u8]) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path("/FILE1234567"))
        .and(query_param_is_missing("alt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(about))
        .mount(&server)
        .await;
    Mock::given(path("/FILE1234567"))
        .and(query_param("alt", "media"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
        .mount(&server)
        .await;
    server
}

async fn answering(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(response)
        .mount(&server)
        .await;
    server
}

async fn fetch_drive(api: &str, max_bytes: usize) -> Option<FetchedExternal> {
    GoogleDriveSource::with_api(Client::new(), api)
        .fetch(DRIVE_FILE, max_bytes, TIMEOUT)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_drive_document_comes_back_with_its_containers() {
    let server = drive_with(about("text/markdown"), b"# Spec\n\nText.").await;
    let fetched = fetch_drive(&server.uri(), 1_000_000).await.unwrap();
    assert_eq!(fetched.data, b"# Spec\n\nText.");
    assert_eq!(fetched.filename, "spec.md");
    assert_eq!(fetched.media_type, "text/markdown");
    assert_eq!(fetched.containers, set(&["team-drive", "the-drive"]));
    assert_eq!(fetched.revision.as_deref(), Some("2026-09-01T00:00:00Z"));
}

/// A Google Doc has no bytes to download.
#[tokio::test]
async fn a_google_doc_is_exported_as_plain_text() {
    let server = drive_with(about("application/vnd.google-apps.document"), b"").await;
    Mock::given(path("/FILE1234567/export"))
        .and(query_param("mimeType", "text/plain"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"exported"))
        .mount(&server)
        .await;
    let fetched = fetch_drive(&server.uri(), 1_000_000).await.unwrap();
    assert_eq!(fetched.data, b"exported");
    assert_eq!(fetched.media_type, "text/plain");
}

/// Neither may confirm that the document exists. A redirect is not followed either.
#[tokio::test]
async fn forbidden_and_missing_are_the_same_answer() {
    for status in [403, 404, 302, 500] {
        let server = answering(ResponseTemplate::new(status)).await;
        assert_eq!(
            fetch_drive(&server.uri(), 1_000_000).await,
            None,
            "{status}"
        );
    }
}

#[tokio::test]
async fn a_url_with_no_document_id_fetches_nothing() {
    let server = answering(ResponseTemplate::new(200)).await;
    let drive = GoogleDriveSource::with_api(Client::new(), server.uri());
    let fetched = drive.fetch("https://drive.google.com/", 1, TIMEOUT).await;
    assert_eq!(fetched.unwrap(), None);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_document_larger_than_the_limit_is_abandoned() {
    let server = drive_with(about("text/markdown"), &[b'x'; 5000]).await;
    assert_eq!(fetch_drive(&server.uri(), 100).await, None);
}

#[tokio::test]
async fn a_transport_error_is_not_raised_at_the_caller() {
    // Nothing listens on port 1.
    assert_eq!(fetch_drive("http://127.0.0.1:1", 1_000_000).await, None);
}

#[tokio::test]
async fn a_notion_page_becomes_markdown_with_its_workspace_as_container() {
    let id = NotionSource::page_id(NOTION_PAGE).unwrap();
    let server = MockServer::start().await;
    let block =
        |kind: &str, text: &str| json!({"type": kind, kind: {"rich_text": [{"plain_text": text}]}});
    let blocks = json!({
        "results": [
            block("heading_1", "Rollout"),
            block("paragraph", "Thursday."),
            block("paragraph", "  "),
            {"type": "divider", "divider": {}},
        ]
    });
    let page = json!({
        "parent": {"workspace_id": "team-workspace"},
        "last_edited_time": "2026-09-02T00:00:00Z",
    });
    for (route, body) in [
        (format!("/blocks/{id}/children"), blocks),
        (format!("/pages/{id}"), page),
    ] {
        Mock::given(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    let fetched = NotionSource::with_api(Client::new(), server.uri())
        .fetch(NOTION_PAGE, 1_000_000, TIMEOUT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fetched.data, b"# Rollout\n\nThursday.");
    assert_eq!(fetched.filename, format!("{id}.md"));
    assert_eq!(fetched.containers, set(&["team-workspace"]));
    assert_eq!(fetched.revision.as_deref(), Some("2026-09-02T00:00:00Z"));
}

#[test]
fn only_implemented_sources_are_built() {
    let built = build_sources(&set(&["drive", "notion", "sharepoint"]), &Client::new());
    let names: Vec<_> = built.iter().map(|source| source.name()).collect();
    assert_eq!(names, ["drive", "notion"]);
}

/// A source cannot hold more access than whoever built it handed over: the client sends the
/// credential, and never to a host it is redirected to.
#[tokio::test]
async fn the_credential_lives_on_the_client_not_in_the_source() {
    let elsewhere = answering(ResponseTemplate::new(200)).await;
    let redirect = ResponseTemplate::new(302).insert_header("location", elsewhere.uri());
    let server = answering(redirect).await;

    let drive = GoogleDriveSource::with_api(drive_client("token", TIMEOUT).unwrap(), server.uri());
    drive.fetch(DRIVE_FILE, 100, TIMEOUT).await.unwrap();
    let notion = NotionSource::with_api(notion_client("token", TIMEOUT).unwrap(), server.uri());
    notion.fetch(NOTION_PAGE, 100, TIMEOUT).await.unwrap();

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.headers["authorization"], "Bearer token");
    }
    assert_eq!(requests[1].headers["notion-version"], NOTION_VERSION);
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
}

/// The cap is enforced on the stream, not on a Content-Length claim.
#[tokio::test]
async fn attachment_bytes_are_capped_against_what_arrives() {
    let server = answering(ResponseTemplate::new(200).set_body_bytes([b'y'; 10_000])).await;
    let fetcher = BoundedHttpFetcher::new().unwrap();
    let url = format!("{}/f.md", server.uri());
    let whole = fetcher.fetch(&url, 10_000, TIMEOUT).await.unwrap();
    assert_eq!(whole.unwrap().len(), 10_000);
    assert_eq!(fetcher.fetch(&url, 100, TIMEOUT).await.unwrap(), None);
}

#[tokio::test]
async fn a_server_that_does_not_answer_in_time_is_given_up() {
    let slow = ResponseTemplate::new(200).set_delay(Duration::from_secs(30));
    let server = answering(slow).await;
    let fetcher = BoundedHttpFetcher::new().unwrap();
    let limit = Duration::from_millis(100);
    let fetched = fetcher.fetch(&server.uri(), 100, limit).await;
    assert_eq!(fetched.unwrap(), None);
}

#[tokio::test]
async fn a_non_http_url_is_never_opened() {
    let fetcher = BoundedHttpFetcher::new().unwrap();
    for url in ["file:///etc/passwd", "ftp://host/file", "", "http:/x"] {
        assert_eq!(fetcher.fetch(url, 1000, TIMEOUT).await.unwrap(), None);
    }
}

#[tokio::test]
async fn at_most_three_redirects_are_followed_and_never_off_http() {
    let server = MockServer::start().await;
    let hop = |to: String| ResponseTemplate::new(302).insert_header("location", to);
    for step in 1..=4 {
        Mock::given(path(format!("/{step}")))
            .respond_with(hop(format!("/{}", step - 1)))
            .mount(&server)
            .await;
    }
    Mock::given(path("/0"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"file"))
        .mount(&server)
        .await;
    Mock::given(path("/local"))
        .respond_with(hop("file:///etc/passwd".into()))
        .mount(&server)
        .await;
    let fetcher = BoundedHttpFetcher::new().unwrap();
    let fetch = async |route: &str| {
        let url = format!("{}/{route}", server.uri());
        fetcher.fetch(&url, 1000, TIMEOUT).await.unwrap()
    };
    assert_eq!(fetch("3").await.as_deref(), Some(b"file".as_slice()));
    assert_eq!(fetch("4").await, None);
    assert_eq!(fetch("local").await, None);
}

/// The voice path fetches only from the Discord CDN; a redirect there must neither be followed
/// elsewhere nor handed back as the file's bytes.
#[tokio::test]
async fn with_redirects_off_a_redirect_is_a_failure_not_a_file() {
    let elsewhere = answering(ResponseTemplate::new(200).set_body_bytes(b"evil")).await;
    let redirect = ResponseTemplate::new(302)
        .insert_header("location", elsewhere.uri())
        .set_body_bytes(b"moved");
    let server = answering(redirect).await;
    let fetcher = BoundedHttpFetcher::without_redirects().unwrap();
    let fetched = fetcher.fetch(&server.uri(), 1000, TIMEOUT).await;
    assert_eq!(fetched.unwrap(), None);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
}
