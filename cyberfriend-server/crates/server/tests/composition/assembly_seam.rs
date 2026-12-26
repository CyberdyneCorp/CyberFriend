//! The edges a process is built over: what production puts there, and that they are used.
use std::time::Duration;

use cyberfriend_server::composition::{
    Edges, build_answer_stack, build_chat_model, build_summary_model,
};

use crate::support::{Embeddings, edges, settings};

#[tokio::test]
async fn production_edges_are_the_components_the_process_always_had() {
    let settings = settings(&[]);
    let edges = Edges::production(&settings).unwrap();
    let chat = build_chat_model(&settings, &edges.http).unwrap();
    assert_eq!(chat.model(), settings.chat_model);
    let summary = build_summary_model(&settings, &edges.http).unwrap();
    assert_eq!(summary.model(), settings.extraction_model);
    let width = i64::try_from(edges.embeddings.dimensions()).unwrap();
    assert_eq!(width, settings.embedding_dimensions);

    let to = edges.pool.connect_options();
    assert_eq!((to.get_host(), to.get_port()), ("127.0.0.1", 1));
    assert_eq!(to.get_database(), Some("none"));
    assert!(edges.account_provisioner.is_none());
}

/// sqlx would wait 30 seconds for a connection, and a person that long for the refusal.
#[tokio::test]
async fn a_database_that_is_down_is_noticed_quickly() {
    let edges = Edges::production(&settings(&[])).unwrap();
    assert_eq!(
        edges.pool.options().get_acquire_timeout(),
        Duration::from_secs(5)
    );
    assert_eq!(edges.pool.options().get_max_connections(), 15);
}

/// Refused before the first question, and by the stack, whoever's edges they are.
#[tokio::test]
async fn the_embedding_width_is_still_checked_against_the_edges() {
    let narrow = Edges {
        embeddings: Embeddings::of(768),
        ..edges()
    };
    let refused = build_answer_stack(&settings(&[]), false, &narrow).await;
    let message = refused.err().unwrap().to_string();
    assert!(message.contains("reindex"), "{message}");
}
