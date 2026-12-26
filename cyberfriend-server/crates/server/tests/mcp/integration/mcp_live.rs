//! The MCP server with a real embedding endpoint.
//!
//! The question shares no words with the text it should find, so only a real embedding can answer
//! it. Then the permission predicate must still hold on the approximate scan, where filtering
//! afterwards would silently return too little.
use std::sync::Arc;

use cyberfriend_adapters::{
    http::ReqwestClient,
    llm::{embeddings::OpenAICompatibleEmbeddings, endpoint::Endpoint},
};
use cyberfriend_core::{
    app::tokens::TokenStore, ports::sources::EmbeddingClient, testing::acl_resolver::FakeAcl,
};
use cyberfriend_postgres::{postgres::HybridSearch, sql::vector_literal};
use cyberfriend_server::mcp::{
    auth::{Authenticator, PostgresTokenStore},
    server::{Served, build_app},
};
use serde_json::json;

use crate::{
    database::{DIMENSIONS, TestDatabase},
    support::{Client, GENERAL, GUILD, LEADERSHIP, alice, bob, channels, listed},
};

const TEXTS: [(i64, &str); 6] = [
    (GENERAL, "the release train ships every friday afternoon"),
    (
        GENERAL,
        "staging was red overnight, rolled back the container image",
    ),
    (GENERAL, "who owns the terraform module for the ingress"),
    (
        LEADERSHIP,
        "salary bands for the senior engineering ladder were revised",
    ),
    (
        LEADERSHIP,
        "the promotion committee meets before the quarterly cycle closes",
    ),
    (
        LEADERSHIP,
        "budget for headcount next year is approved at eleven",
    ),
];

const QUESTION: &str = "how does this company decide what people get paid";

async fn seed(db: &TestDatabase, embeddings: &dyn EmbeddingClient) {
    db.channel(GENERAL).await;
    db.channel(LEADERSHIP).await;
    let texts = TEXTS.map(|(_, text)| text.to_owned());
    let vectors = embeddings.embed(&texts).await.unwrap();
    for ((channel, text), vector) in TEXTS.iter().zip(&vectors) {
        let vector = vector_literal(vector);
        db.run(format!(
            "INSERT INTO conversation_window
                 (channel_id, text, starts_at, ends_at, search_tsv, embedding)
             VALUES ({channel}, '{text}', '2026-09-13Z', '2026-09-13Z',
                 to_tsvector('english', '{text}'), '{vector}')"
        ))
        .await;
    }
}

#[tokio::test]
#[ignore = "asks the OpenAI API: needs OPENAI_API_KEY and costs a few tenths of a cent"]
async fn a_paraphrased_question_finds_only_what_the_viewer_may_read() {
    let key = std::env::var("OPENAI_API_KEY").expect("OPENAI_API_KEY holds a key");
    let http = ReqwestClient::new(std::time::Duration::from_secs(60), None).unwrap();
    let endpoint = Endpoint::new(Arc::new(http), "https://api.openai.com/v1", &key);
    let model = "text-embedding-3-small";
    let embeddings = Arc::new(OpenAICompatibleEmbeddings::new(endpoint, model, DIMENSIONS));
    let db = TestDatabase::new().await;
    seed(&db, embeddings.as_ref()).await;

    let acl = FakeAcl::letting(&alice(), channels([GENERAL]));
    acl.let_read(&bob(), channels([GENERAL, LEADERSHIP]));
    let tokens = PostgresTokenStore::new(db.pool());
    let app = build_app(Served::new(
        Arc::new(HybridSearch::new(db.pool(), embeddings)),
        Authenticator::new(Arc::new(tokens.clone()), Arc::new(acl)),
        GUILD,
    ));
    let mut seen = Vec::new();
    for person in [alice(), bob()] {
        let issued = tokens.issue(&person, "").await.unwrap();
        let client = Client::new(&app, &issued.token);
        let query = json!({"query": QUESTION});
        seen.push(client.answer("search_messages", query).await);
    }

    let private = LEADERSHIP.to_string();
    assert!(listed(&seen[1]["results"]).contains(&private));
    assert_eq!(seen[1]["results"][0]["relevance_source"], "fused_rrf");
    // Not ranked lower for the narrower person, but absent.
    assert!(!listed(&seen[0]["results"]).contains(&private));
}
