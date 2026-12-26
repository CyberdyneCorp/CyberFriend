//! The client that reaches the network, against a local server.
use std::time::Duration;

use cyberfriend_adapters::http::{HttpClient, HttpError, Request, ReqwestClient, redact};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_json, header, method, path, query_param},
};

const SECOND: Duration = Duration::from_secs(1);

fn client() -> ReqwestClient {
    ReqwestClient::new(SECOND, Some("a reader")).unwrap()
}

#[tokio::test]
async fn a_request_arrives_as_it_was_built() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/latest"))
        .and(query_param("from", "USD"))
        .and(query_param("next", ""))
        .and(header("x-key", "k"))
        .and(header("user-agent", "a reader"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .mount(&server)
        .await;
    let body = json!({"method": "eth_call"});
    Mock::given(method("POST"))
        .and(header("content-type", "application/json"))
        .and(body_json(&body))
        .respond_with(ResponseTemplate::new(429).set_body_string("slow down"))
        .mount(&server)
        .await;

    let get = Request::get(&format!("{}/v1/latest", server.uri())).unwrap();
    let get = get
        .query([("from", "USD"), ("next", "")])
        .header("x-key", "k")
        .unwrap();
    let answer = client().send(get).await.unwrap();
    assert_eq!(answer.parse::<Value>().unwrap(), json!({"ok": true}));

    // A status that says it failed is an answer, not an error.
    let post = Request::post_json(&server.uri(), &body).unwrap();
    let answer = client().send(post).await.unwrap();
    assert_eq!((answer.status, &*answer.text()), (429, "slow down"));
    assert_eq!(answer.successful().unwrap_err(), HttpError::Status(429));
}

/// One would send the request, and the key it carries, to a host nobody allowed.
#[tokio::test]
async fn a_redirect_is_not_followed() {
    let server = MockServer::start().await;
    let elsewhere = format!("{}/elsewhere", server.uri());
    Mock::given(path("/"))
        .respond_with(ResponseTemplate::new(301).insert_header("location", &*elsewhere))
        .expect(1)
        .mount(&server)
        .await;

    let answer = client()
        .send(Request::get(&server.uri()).unwrap())
        .await
        .unwrap();

    assert_eq!(answer.status, 301);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_failure_never_quotes_the_url() {
    // Hangs up on everyone.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { while listener.accept().await.is_ok() {} });
    let request = Request::get(&format!("http://127.0.0.1:{port}/v3/s3cret?key=s3cret")).unwrap();
    assert!(!format!("{request:?}").contains("s3cret"));

    let error = client().send(request).await.unwrap_err();

    assert!(matches!(error, HttpError::Connection(_)), "{error:?}");
    assert!(
        !format!("{error} {error:?}").contains("s3cret"),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_slow_answer_is_a_timeout() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(SECOND * 30))
        .mount(&server)
        .await;

    let request = Request::get(&server.uri())
        .unwrap()
        .timeout(Duration::from_millis(50));

    assert_eq!(
        client().send(request).await.unwrap_err(),
        HttpError::Timeout
    );
}

#[test]
fn an_empty_secret_hides_nothing() {
    assert_eq!(redact("v3/key", "key"), "v3/***");
    assert_eq!(redact("v3/key", ""), "v3/key");
}

/// A provider gone wrong must not fill the memory.
#[tokio::test]
async fn an_endless_answer_is_refused() {
    let server = MockServer::start().await;
    Mock::given(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; (32 << 20) + 1]))
        .mount(&server)
        .await;
    let client = ReqwestClient::new(Duration::from_secs(30), None).unwrap();
    let answer = client.send(Request::get(&server.uri()).unwrap()).await;
    let error = answer.err().unwrap().to_string();
    assert_eq!(error, "the answer is larger than 33554432 bytes");
}
