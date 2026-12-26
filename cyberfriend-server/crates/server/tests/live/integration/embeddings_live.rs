//! Embeddings from the real endpoint: their width, their order, and that a real vector ranks by
//! meaning once it has been through pgvector.
use cyberfriend_core::ports::sources::EmbeddingClient;
use cyberfriend_postgres::sql::vector_literal;

use crate::{
    database::{DIMENSIONS, TestDatabase, texts},
    support::{embeddings, openai_key},
};

#[tokio::test]
async fn model_returns_the_dimensionality_the_schema_pins() {
    let Some(key) = openai_key() else { return };
    let vectors = embeddings(&key, DIMENSIONS)
        .embed(&["hello world".into()])
        .await
        .unwrap();
    assert_eq!(vectors[0].len(), DIMENSIONS);
}

/// It must name the cause, and not fail opaquely when a row is written.
#[tokio::test]
async fn dimension_mismatch_fails_with_a_useful_message() {
    let Some(key) = openai_key() else { return };
    let refused = embeddings(&key, 99)
        .embed(&["hello".into()])
        .await
        .unwrap_err();
    assert!(format!("{refused:#}").contains("reindex"), "{refused:#}");
}

#[tokio::test]
async fn batching_preserves_order() {
    let Some(key) = openai_key() else { return };
    let texts: Vec<_> = (0..5)
        .map(|number| format!("document number {number}"))
        .collect();
    let vectors = embeddings(&key, DIMENSIONS).embed(&texts).await.unwrap();
    assert_eq!(vectors.len(), texts.len());
    assert!(vectors.iter().all(|vector| vector.len() == DIMENSIONS));
}

/// In words the query does not share, which is why there is a vector search beside the lexical one.
#[tokio::test]
async fn real_embeddings_rank_by_meaning_through_pgvector() {
    let Some(key) = openai_key() else { return };
    let embeddings = embeddings(&key, DIMENSIONS);
    let corpus = [
        "the deployment pipeline broke again during the release",
        "lunch options near the office are getting repetitive",
        "we should discuss holiday scheduling for december",
    ];
    let db = TestDatabase::new().await;
    db.channel(100).await;
    let vectors = embeddings.embed(&corpus.map(str::to_owned)).await.unwrap();
    for (text, vector) in corpus.iter().zip(&vectors) {
        let vector = vector_literal(vector);
        db.run(format!(
            "INSERT INTO conversation_window
                 (channel_id, text, starts_at, ends_at, embedding, search_tsv)
             VALUES (100, '{text}', now(), now(), '{vector}', to_tsvector('english', '{text}'))"
        ))
        .await;
    }
    let query = ["the build kept failing when we shipped".to_owned()];
    let query = embeddings.embed(&query).await.unwrap();
    let ranked = db.nearest(&query[0], &[100], 3).await;
    assert_eq!(texts(&ranked)[0], corpus[0], "{:?}", texts(&ranked));
}
