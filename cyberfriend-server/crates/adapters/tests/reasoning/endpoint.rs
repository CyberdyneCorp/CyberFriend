//! One model endpoint: its key, its quick retries, and the chat adapter's own above them.
use std::{sync::Arc, time::Duration};

use cyberfriend_adapters::{
    http::{HttpError, Response},
    llm::{
        asks_extraction::OpenAICompatibleAskExtractor, embeddings::OpenAICompatibleEmbeddings,
        endpoint::Endpoint, transcription::OpenAICompatibleTranscriber,
    },
};
use cyberfriend_core::{
    app::{
        reasoning::{capabilities::Stage, ports::ChatModel},
        voice::Transcriber,
    },
    ports::sources::EmbeddingClient,
};
use serde_json::json;
use tokio::time::Instant;

use super::support::{BASE_URL, FakeServer, Hanging, KEY, capture_logs, chat, config, saying};

type Answer = Result<Response, HttpError>;

fn status(code: u16) -> Answer {
    Ok(Response::json(
        code,
        &json!({"error": format!("your key {KEY}")}),
    ))
}

fn telling(code: u16, header: &'static str, value: &str) -> Answer {
    let mut response = Response::new(code, "");
    response.headers.insert(header, value.parse().unwrap());
    Ok(response)
}

fn answered() -> Answer {
    Ok(Response::json(200, &saying("hi")))
}

/// What a completion came to, how long it took and how many requests it needed.
async fn ask(
    answers: impl IntoIterator<Item = Answer>,
) -> (anyhow::Result<String>, Duration, usize) {
    let server = FakeServer::trying(answers);
    let started = Instant::now();
    let answer = chat(&server, Stage::Synthesize)
        .complete_text("sys", "q")
        .await;
    (answer.map(|a| a.text), started.elapsed(), server.calls())
}

fn seconds(range: std::ops::RangeInclusive<f64>, took: Duration) -> bool {
    range.contains(&took.as_secs_f64())
}

#[tokio::test(start_paused = true)]
async fn a_passing_failure_is_retried_quickly() {
    for failure in [
        status(408),
        status(409),
        status(429),
        status(500),
        status(503),
        Err(HttpError::Timeout),
        Err(HttpError::Connection("refused".into())),
    ] {
        let case = format!("{failure:?}");
        let (answer, took, calls) = ask([failure, answered()]).await;
        assert_eq!((answer.unwrap().as_str(), calls), ("hi", 2), "{case}");
        // Half a second, less at most a quarter of it.
        assert!(seconds(0.37..=0.51, took), "{case}: {took:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_wait_the_server_asks_for_is_taken() {
    for (header, value, expected) in [
        ("retry-after", "7", 7.0),
        ("retry-after", "0.25", 0.25),
        ("retry-after-ms", "1500", 1.5),
    ] {
        let (answer, took, _) = ask([telling(429, header, value), answered()]).await;
        assert!(answer.is_ok());
        let near = expected - 0.01..=expected + 0.01;
        assert!(seconds(near, took), "{header}: {value}: {took:?}");
    }
}

/// Neither level waits two minutes on a server's word: the adapter's own second is waited instead.
#[tokio::test(start_paused = true)]
async fn too_long_a_wait_is_not_taken() {
    let (answer, took, calls) = ask([telling(429, "retry-after", "600"), answered()]).await;
    assert_eq!((answer.unwrap().as_str(), calls), ("hi", 2));
    assert!(seconds(1.0..=1.01, took), "{took:?}");
}

#[tokio::test(start_paused = true)]
async fn the_server_can_say_whether_to_retry() {
    let (_, took, _) = ask([telling(500, "x-should-retry", "false"), answered()]).await;
    assert!(seconds(1.0..=1.01, took), "{took:?}");
    let (_, took, _) = ask([telling(400, "x-should-retry", "true"), answered()]).await;
    assert!(seconds(0.37..=0.51, took), "{took:?}");
}

/// Five attempts of the adapter, each of three requests, with 1, 2, 4 and 8 seconds between them.
#[tokio::test(start_paused = true)]
async fn a_lasting_failure_is_given_up_on() {
    let (answer, took, calls) = ask([status(503)]).await;
    assert_eq!(answer.unwrap_err().to_string(), "Error code: 503");
    assert_eq!(calls, 15);
    assert!(seconds(20.0..=22.6, took), "{took:?}");
}

/// A refusal is not retried quickly, but the adapter still asks five times, as Python does.
#[tokio::test(start_paused = true)]
async fn a_refusal_is_asked_again_by_the_adapter_alone() {
    let (answer, took, calls) = ask([status(401)]).await;
    assert_eq!(answer.unwrap_err().to_string(), "Error code: 401");
    assert_eq!(calls, 5);
    assert!(seconds(15.0..=15.1, took), "{took:?}");
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_answer_is_not_asked_for_again() {
    let (answer, _, calls) = ask([Ok(Response::new(200, "<html>"))]).await;
    assert!(answer.is_err());
    assert_eq!(calls, 1);
}

/// The limit travels with the request, so a client applies it to each attempt.
#[tokio::test]
async fn a_request_carries_its_limit_and_its_key() {
    let server = FakeServer::answering(&saying("hi"));
    let endpoint = server.endpoint().with_timeout(Duration::from_secs(30));
    let chat = cyberfriend_adapters::llm::chat::OpenAICompatibleChat::new(
        endpoint,
        config(Stage::Synthesize),
    );
    chat.unwrap().complete_text("sys", "q").await.unwrap();
    let request = server.requests.get().remove(0);
    assert_eq!(request.timeout, Some(Duration::from_secs(30)));
    assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
    let url = "https://llm.example/v1/chat/completions";
    assert_eq!(request.url.as_str(), url);
}

/// Dropping the answer drops the request: nothing goes on asking for somebody who has gone.
#[tokio::test(start_paused = true)]
async fn a_cancelled_question_stops_asking() {
    let endpoint = Endpoint::new(Arc::new(Hanging), BASE_URL, KEY);
    let config = config(Stage::Synthesize);
    let chat = cyberfriend_adapters::llm::chat::OpenAICompatibleChat::new(endpoint, config);
    let chat = chat.unwrap();
    let asking = chat.complete_text("sys", "q");
    let limited = tokio::time::timeout(Duration::from_secs(5), asking).await;
    assert!(limited.is_err());

    let server = FakeServer::trying([status(503)]);
    let chat = self::chat(&server, Stage::Synthesize);
    let asking = chat.complete_text("sys", "q");
    let limit = Duration::from_millis(200);
    assert!(tokio::time::timeout(limit, asking).await.is_err());
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(server.calls(), 1);
}

/// Endpoints repeat the key they refuse, so no answer of theirs is quoted either.
#[tokio::test(start_paused = true)]
async fn the_key_is_in_no_log_error_or_debug_output() {
    let logs = capture_logs();
    let server = FakeServer::trying([status(401)]);
    let endpoint = server.endpoint();
    let chat = chat(&server, Stage::Synthesize);
    let embeddings = OpenAICompatibleEmbeddings::new(endpoint.clone(), "m", 2);
    let extractor = OpenAICompatibleAskExtractor::new(endpoint.clone(), "m");
    let transcriber = OpenAICompatibleTranscriber::new(endpoint.clone(), "m");
    let mut written = format!("{endpoint:?} {chat:?} {embeddings:?} {extractor:?} {transcriber:?}");

    let chat_error = chat.complete_text("sys", "q").await.unwrap_err();
    let embed_error = embeddings.embed(&["q".into()]).await.unwrap_err();
    let heard = transcriber.transcribe(Vec::new(), "audio/ogg", "").await;
    written += &format!("{chat_error:?} {embed_error:?} {:?}", heard.unwrap_err());
    written += &format!("{:?}", server.requests.get());

    let logged = logs.text();
    assert!(logged.contains("chat.retry") && logged.contains("embed.retry"));
    assert!(logged.contains("AuthenticationError"));
    for text in [written, logged] {
        assert!(
            !text.contains(KEY) && !text.contains("very-secret"),
            "{text}"
        );
    }
}
