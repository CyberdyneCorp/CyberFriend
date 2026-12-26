//! News of a suggestion, from its status to the message. The queue is tested with the store.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        clock::fixed_clock, feature_request_news::StatusNewsRunner, feature_requests::SubmitResult,
        language::Language, schedules::TaskMessenger,
    },
    domain::identity::PersonRef,
    ports::{
        feature_requests::{
            FeatureRequestTriage, RequestStatus, SourceKind, SuggestionSource, TriageChange,
        },
        notifications::DeliveryResult,
    },
    testing::Shared,
};
use cyberfriend_postgres::feature_requests_postgres::{
    PostgresFeatureRequestTriage, PostgresStatusNewsStore,
};
use cyberfriend_server::composition::build_feature_requests;

use super::support::{ALICE, BOB, TestDatabase, moment};
use crate::support::person;

fn now() -> DateTime<Utc> {
    moment("2026-09-26T12:00:00Z")
}

#[derive(Default)]
struct Messenger {
    is_broken: bool,
    sent: Shared<Vec<(i64, String)>>,
}

#[async_trait]
impl TaskMessenger for Messenger {
    async fn deliver(&self, _: &PersonRef, id: i64, text: &str) -> anyhow::Result<DeliveryResult> {
        anyhow::ensure!(!self.is_broken, "connection reset");
        self.sent.lock().push((id, text.to_owned()));
        Ok(DeliveryResult::Sent)
    }
}

/// A suggestion whose author asked to hear of it, and which is now planned.
async fn planned(db: &TestDatabase, who: i64, words: &str) -> i64 {
    let service = build_feature_requests(db, fixed_clock(now()));
    let source = SuggestionSource {
        kind: SourceKind::Command,
        platform: "discord".into(),
        guild_id: None,
        channel_id: None,
    };
    let person = person(who);
    let submitted = service
        .submit(&person, words, source, "", Language::English)
        .await;
    let SubmitResult::Recorded {
        request_id: Some(request_id),
    } = submitted.unwrap()
    else {
        panic!("not recorded")
    };
    assert!(service.set_notify(&person, request_id, true).await.unwrap());
    let change = TriageChange {
        status: Some(RequestStatus::Planned),
        ..TriageChange::default()
    };
    let triage = PostgresFeatureRequestTriage::new(db.pool());
    assert!(
        triage
            .triage(request_id, &change, "ana", now())
            .await
            .unwrap()
            .is_ok()
    );
    request_id
}

async fn sweep(db: &TestDatabase, messenger: &Arc<Messenger>) -> usize {
    let store = Arc::new(PostgresStatusNewsStore::new(db.pool()));
    let runner = StatusNewsRunner::new(store, messenger.clone()).with_clock(fixed_clock(now()));
    runner.run_due().await.unwrap()
}

/// A claim that was not delivered is put back, or those authors would never be told.
#[tokio::test]
async fn a_raised_delivery_loses_no_claim() {
    let db = TestDatabase::new().await;
    let first = planned(&db, ALICE, "dark mode").await;
    let second = planned(&db, BOB, "light mode").await;
    let broken = Messenger {
        is_broken: true,
        ..Messenger::default()
    };
    assert_eq!(sweep(&db, &Arc::new(broken)).await, 0);
    let working = Arc::new(Messenger::default());
    assert_eq!(sweep(&db, &working).await, 2);
    let mut told: Vec<_> = working.sent.get().into_iter().map(|(id, _)| id).collect();
    told.sort_unstable();
    assert_eq!(told, [first, second]);
}

#[tokio::test]
async fn the_message_is_in_the_suggestions_language() {
    let db = TestDatabase::new().await;
    let id = planned(&db, ALICE, "tenho uma ideia: modo escuro para o painel").await;
    let messenger = Arc::new(Messenger::default());
    sweep(&db, &messenger).await;
    let sent = messenger.sent.get();
    assert_eq!(sent.len(), 1);
    let begins = format!("Sua sugestão **#{id}** agora está: **planejada**.");
    assert!(sent[0].1.starts_with(&begins), "{}", sent[0].1);
}
