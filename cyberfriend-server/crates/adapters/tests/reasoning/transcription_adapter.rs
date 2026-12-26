//! The OpenAI-compatible transcriber: the request it sends, and what it accepts back.
use std::sync::Arc;

use cyberfriend_adapters::{
    http::{HttpError, Response},
    llm::{endpoint::Endpoint, transcription::OpenAICompatibleTranscriber},
};
use cyberfriend_core::app::voice::{Transcriber, TranscriptionFailed};
use serde_json::json;

use super::support::FakeServer;

fn ogg() -> Vec<u8> {
    [b"OggS".as_slice(), &[0; 32]].concat()
}

async fn transcribe(server: &Arc<FakeServer>) -> Result<String, TranscriptionFailed> {
    let endpoint = Endpoint::new(server.clone(), "https://api.openai.com/v1/", "media-key");
    let transcriber = OpenAICompatibleTranscriber::new(endpoint, "gpt-4o-mini-transcribe");
    let name = "../../etc/passwd";
    transcriber.transcribe(ogg(), "audio/ogg", name).await
}

fn contains(body: &[u8], part: &[u8]) -> bool {
    body.windows(part.len()).any(|window| window == part)
}

#[tokio::test]
async fn the_request_is_a_multipart_post_to_audio_transcriptions() {
    let server = FakeServer::answering(&json!({"text": "o que decidimos?"}));
    assert_eq!(transcribe(&server).await.unwrap(), "o que decidimos?");

    let requests = server.requests.get();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "POST");
    let url = "https://api.openai.com/v1/audio/transcriptions";
    assert_eq!(request.url.as_str(), url);
    assert_eq!(request.headers["authorization"], "Bearer media-key");
    for part in [
        b"name=\"model\"\r\n\r\ngpt-4o-mini-transcribe".as_slice(),
        b"name=\"response_format\"\r\n\r\njson",
        // The name comes from the verified type, never from the upload.
        b"filename=\"audio.ogg\"\r\nContent-Type: audio/ogg\r\n\r\nOggS",
        &ogg(),
    ] {
        let part_text = String::from_utf8_lossy(part);
        assert!(contains(&request.body, part), "{part_text}");
    }
    assert!(!contains(&request.body, b"passwd"));

    // The body ends with the boundary the header announces.
    let content_type = request.headers["content-type"].to_str().unwrap();
    let boundary = content_type.strip_prefix("multipart/form-data; boundary=");
    let closing = format!("\r\n--{}--\r\n", boundary.unwrap());
    assert!(request.body.ends_with(closing.as_bytes()));
}

#[tokio::test]
async fn anything_but_a_transcript_is_a_failure() {
    let nothing = json!({});
    for answer in [
        Response::json(500, &json!({"error": "boom"})),
        Response::json(401, &json!({"error": "bad key"})),
        Response::new(200, "not json"),
        Response::json(200, &json!({"nope": 1})),
        Response::json(200, &json!(["text"])),
        Response::json(302, &nothing),
    ] {
        let server = FakeServer::trying([Ok(answer.clone())]);
        assert!(transcribe(&server).await.is_err(), "{answer:?}");
        // One attempt: a person is waiting.
        assert_eq!(server.calls(), 1);
    }
}

/// The recording goes to the configured host alone.
#[tokio::test]
async fn a_redirect_is_not_followed() {
    let mut redirect = Response::new(307, "");
    let elsewhere = "https://evil.example/steal".parse().unwrap();
    redirect.headers.insert("location", elsewhere);
    let server = FakeServer::trying([Ok(redirect)]);
    assert!(transcribe(&server).await.is_err());
    let requests = server.requests.get();
    let hosts: Vec<_> = requests.iter().map(|request| request.host()).collect();
    assert_eq!(hosts, ["api.openai.com"]);
}

#[tokio::test]
async fn a_transport_error_is_a_failure() {
    let refused = HttpError::Connection("refused".into());
    let server = FakeServer::trying([Err(refused)]);
    assert!(transcribe(&server).await.is_err());
}
