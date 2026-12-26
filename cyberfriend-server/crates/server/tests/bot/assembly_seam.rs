//! The whole process is built over the edges it is given, and with every feature that is on.
use std::sync::Arc;

use cyberfriend_core::app::scope::ScopeProvider;
use cyberfriend_server::composition::Edges;

use crate::{
    running::assembled,
    support::{Chat, Embeddings, GENERAL, LEADERSHIP, edges},
};

const URL: (&str, &str) = ("ADMIN_PUBLIC_URL", "https://console.example.com");
const ENABLED: (&str, &str) = ("ACCOUNT_PROVISIONING_ENABLED", "true");
const KEY: (&str, &str) = ("PROVISIONING_EMAIL_KEY", "kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk");

#[tokio::test]
async fn assemble_builds_the_whole_process_over_the_edges_it_is_given() {
    let chat = Arc::new(Chat::default());
    let edges = Edges {
        chat: chat.clone(),
        ..edges()
    };
    let process = assembled(edges, &[]).await;

    // The handle of the edges, and two more for each thing built over it.
    assert!(Arc::strong_count(&chat) > 2);
    assert!(chat.schemas.get().is_empty(), "assembly called the model");
    let features = &process.features;
    assert!(features.indexing.is_some());
    assert!(features.channels.is_some());
    assert!(features.notifications.is_some());
    assert!(features.suggestions.is_some());
    assert!(features.privacy.is_some());
    assert!(process.sweeps.notifications.is_some());
    // The database could not be read, which keeps the scope of the environment.
    let scope: Vec<_> = process.scope.current().iter().copied().collect();
    assert_eq!(scope, [GENERAL, LEADERSHIP]);
}

/// What is off is neither a command that works nor a sweep.
#[tokio::test]
async fn what_is_switched_off_is_not_built() {
    let process = assembled(edges(), &[]).await;
    let (features, sweeps) = (&process.features, &process.sweeps);
    assert!(features.schedules.is_none() && sweeps.tasks.is_none());
    assert!(features.alerts.is_none() && sweeps.alerts.is_none());
    assert!(features.accounts.is_none() && sweeps.link_notices.is_none());
    assert!(features.voice.is_none());
}

/// Refused before Discord hears of us.
#[tokio::test]
async fn an_embedding_width_the_schema_does_not_have_refuses_the_process() {
    let narrow = Edges {
        embeddings: Embeddings::of(768),
        ..edges()
    };
    let refused = crate::running::assembling(narrow, &[]).await;
    let refused = refused.err().unwrap().to_string();
    assert!(refused.contains("reindex"), "{refused}");
}

/// A deployment gives no provisioner of its own: the configured client alone is enough.
#[tokio::test]
async fn the_configured_client_offers_the_account_command() {
    let process = assembled(
        edges(),
        &[
            ENABLED,
            KEY,
            URL,
            ("ACCOUNT_PROVISIONING_ISSUER", "https://auth.example.com"),
            ("ACCOUNT_PROVISIONING_CLIENT_ID", "cf-provision"),
            ("ACCOUNT_PROVISIONING_CLIENT_SECRET", "s3cret"),
        ],
    )
    .await;
    assert!(process.features.accounts.is_some());
    assert!(process.sweeps.link_notices.is_some());
}

#[tokio::test]
async fn enabled_without_the_client_offers_no_account_command() {
    let process = assembled(edges(), &[ENABLED, KEY, URL]).await;
    assert!(process.features.accounts.is_none());
    assert!(process.sweeps.link_notices.is_none());
}
