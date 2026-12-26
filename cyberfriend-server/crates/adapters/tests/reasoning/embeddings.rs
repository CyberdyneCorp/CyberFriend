//! Embeddings: batches, both encodings, and the width the schema pins.
use std::sync::Arc;

use cyberfriend_adapters::{http::Response, llm::embeddings::OpenAICompatibleEmbeddings};
use cyberfriend_core::ports::sources::EmbeddingClient;
use serde_json::{Value, json};

use super::support::FakeServer;

fn rows(embeddings: &[Value]) -> Value {
    let rows = embeddings.iter().map(|e| json!({"embedding": e}));
    json!({"data": rows.collect::<Vec<_>>()})
}

fn client(server: &Arc<FakeServer>) -> OpenAICompatibleEmbeddings {
    OpenAICompatibleEmbeddings::new(server.endpoint(), "embedder", 2)
}

fn texts(count: usize) -> Vec<String> {
    (0..count).map(|n| format!("text {n}")).collect()
}

async fn embed(answer: &Value) -> anyhow::Result<Vec<Vec<f32>>> {
    client(&FakeServer::answering(answer))
        .embed(&texts(1))
        .await
}

#[tokio::test]
async fn both_encodings_are_read() {
    // 0.5 and -1.0 as little-endian 32-bit floats.
    let packed = embed(&rows(&[json!("AAAAPwAAgL8=")])).await.unwrap();
    let listed = embed(&rows(&[json!([0.5, -1.0])])).await.unwrap();
    assert_eq!(packed, [[0.5, -1.0]]);
    assert_eq!(listed, packed);
}

#[tokio::test]
async fn texts_are_sent_in_batches_and_come_back_in_order() {
    let answers = [
        rows(&[json!([0.0, 0.0]), json!([1.0, 1.0])]),
        rows(&[json!([2.0, 2.0])]),
    ];
    let server = FakeServer::trying(answers.map(|body| Ok(Response::json(200, &body))));
    let client = client(&server).with_batch_size(2);
    let vectors = client.embed(&texts(3)).await.unwrap();
    assert_eq!(vectors, [[0.0, 0.0], [1.0, 1.0], [2.0, 2.0]]);
    let sent: Vec<_> = server.bodies().iter().map(|b| b["input"].clone()).collect();
    assert_eq!(sent, [json!(["text 0", "text 1"]), json!(["text 2"])]);
}

#[tokio::test]
async fn nothing_to_embed_asks_nothing() {
    let server = Arc::new(FakeServer::default());
    assert!(client(&server).embed(&[]).await.unwrap().is_empty());
    assert_eq!(server.calls(), 0);
}

/// Otherwise it fails at insert, far from the cause.
#[tokio::test]
async fn a_width_the_schema_does_not_have_is_refused() {
    let error = embed(&rows(&[json!([0.5, 0.5, 0.5])])).await.unwrap_err();
    let expected = "embedding model 'embedder' returned 3 dimensions, but the schema expects 2; \
                    changing the model requires a reindex";
    assert_eq!(error.to_string(), expected);
}

#[tokio::test]
async fn an_answer_without_vectors_is_an_error() {
    for answer in [
        json!({"data": []}),
        json!({}),
        rows(&[json!("not base64!")]),
        rows(&[json!("AAAA")]),
        rows(&[json!({"no": 1})]),
    ] {
        assert!(embed(&answer).await.is_err(), "{answer}");
    }
}
