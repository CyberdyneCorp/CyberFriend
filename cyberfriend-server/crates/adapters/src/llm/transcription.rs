//! Speech to text over any OpenAI-compatible `/audio/transcriptions` endpoint.
//!
//! One attempt, no retries. A person is waiting on this in a DM, and a retry loop would turn a
//! failing endpoint into a minute of typing indicator before the same "I couldn't understand the
//! audio".
use async_trait::async_trait;
use cyberfriend_core::app::voice::{Transcriber, TranscriptionFailed};
use rand::RngCore;
use serde_json::Value;

use super::endpoint::Endpoint;
use crate::http::{HttpError, Method, Request, Response};

/// The endpoint decides the format by the file name's extension, so the name sent is derived from
/// the verified type, never taken from the upload.
fn extension(media_type: &str) -> &'static str {
    match media_type {
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/wav" => "wav",
        "audio/webm" => "webm",
        _ => "ogg",
    }
}

#[derive(Debug)]
pub struct OpenAICompatibleTranscriber {
    /// Its client must not follow redirects: one would send the recording to a host nobody
    /// configured.
    endpoint: Endpoint,
    model: String,
}

impl OpenAICompatibleTranscriber {
    pub fn new(endpoint: Endpoint, model: impl Into<String>) -> Self {
        Self {
            endpoint,
            model: model.into(),
        }
    }

    fn request(&self, audio: &[u8], media_type: &str) -> Result<Request, HttpError> {
        let boundary = format!("{:032x}", {
            let mut bytes = [0; 16];
            rand::rngs::OsRng.fill_bytes(&mut bytes);
            u128::from_be_bytes(bytes)
        });
        let field = |name: &str, value: &str| {
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
        };
        let mut body = field("model", &self.model) + &field("response_format", "json");
        body += &format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"audio.{}\"\r\nContent-Type: {media_type}\r\n\r\n",
            extension(media_type)
        );
        let mut body = body.into_bytes();
        body.extend_from_slice(audio);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let url = self.endpoint.url("/audio/transcriptions");
        let content_type = format!("multipart/form-data; boundary={boundary}");
        let request = Request::new(Method::POST, &url)?.header("content-type", &content_type)?;
        Ok(Request { body, ..request })
    }
}

#[async_trait]
impl Transcriber for OpenAICompatibleTranscriber {
    async fn transcribe(
        &self,
        audio: Vec<u8>,
        media_type: &str,
        _filename: &str,
    ) -> Result<String, TranscriptionFailed> {
        let failed = |error: HttpError| TranscriptionFailed(error.to_string());
        let request = self.request(&audio, media_type).map_err(failed)?;
        transcript(&self.endpoint.send(request).await.map_err(failed)?)
    }
}

fn transcript(response: &Response) -> Result<String, TranscriptionFailed> {
    if response.status != 200 {
        return Err(TranscriptionFailed(format!("status {}", response.status)));
    }
    let body: Value = response
        .parse()
        .map_err(|_| TranscriptionFailed("not JSON".into()))?;
    let text = body["text"].as_str().map(str::to_owned);
    text.ok_or_else(|| TranscriptionFailed("no text in the reply".into()))
}
