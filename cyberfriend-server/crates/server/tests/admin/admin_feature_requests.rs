//! The console's feature-request screen: operators read, admins triage, all recorded.
use cyberfriend_core::{
    admin::audit::ChangeKind,
    ports::feature_requests::{RequestStatus, TriageEntry},
};
use serde_json::{Value, json};

use crate::console::{Setup, TestConsole, suggestion};

const LIST: &str = "/api/feature-requests";
const SEVENTH: &str = "/api/feature-requests/7";

async fn holding(suggestions: Vec<TriageEntry>) -> TestConsole {
    let setup = Setup {
        suggestions,
        ..Setup::default()
    };
    setup.build().await
}

fn ids(listing: &Value) -> Vec<i64> {
    let items = listing["items"].as_array().unwrap().iter();
    items.map(|item| item["id"].as_i64().unwrap()).collect()
}

#[tokio::test]
async fn operators_read_the_list_newest_first() {
    let voice = TriageEntry {
        text: "voice notes".into(),
        ..suggestion(2)
    };
    let setup = Setup {
        oidc_configured: true,
        suggestions: vec![suggestion(1), voice],
        ..Setup::default()
    };
    let answer = setup.build().await.get(LIST).send().await;
    assert_eq!(answer.status, 200);
    let body = answer.json();
    assert_eq!(ids(&body), [2, 1]);
    assert_eq!(body["total"], 2);
    let expected = json!({
        "id": 2,
        "text": "voice notes",
        "language": "en",
        "status": "new",
        "admin_note": null,
        "duplicate_of": null,
        "source_kind": "command",
        "person": "Sam",
        "same_text_elsewhere": 0,
        "created_at": "2026-01-01T00:00:00+00:00",
        "updated_at": "2026-01-01T00:00:00+00:00",
        "updated_by": null,
    });
    assert_eq!(body["items"][0], expected);
}

#[tokio::test]
async fn the_list_filters_by_status() {
    let planned = TriageEntry {
        status: RequestStatus::Planned,
        ..suggestion(2)
    };
    let console = holding(vec![suggestion(1), planned]).await;
    let listing = console.get(&format!("{LIST}?status=planned")).send().await;
    assert_eq!(ids(&listing.json()), [2]);
}

#[tokio::test]
async fn an_unknown_status_filter_is_refused() {
    let console = TestConsole::new().await;
    let answer = console.get(&format!("{LIST}?status=shipped")).send().await;
    assert_eq!(answer.status, 400);
    assert!(
        answer.error().contains("status must be one of"),
        "{}",
        answer.text
    );
}

#[tokio::test]
async fn an_operator_cannot_triage() {
    let setup = Setup {
        oidc_configured: true,
        suggestions: vec![suggestion(1)],
        ..Setup::default()
    };
    let console = setup.build().await;
    let planned = json!({"status": "planned"});
    let answer = console.patch(&format!("{LIST}/1"), &planned).send().await;
    assert_eq!(answer.both(), (403, json!({"error": "requires admin"})));
    assert!(console.feature_requests.changes.lock().is_empty());
    assert_eq!(console.feature_requests.rows.lock()[&1], suggestion(1));
    assert!(console.recorded().await.is_empty());
}

#[tokio::test]
async fn an_admin_sets_the_status_and_the_change_is_recorded() {
    let console = holding(vec![suggestion(7)]).await;
    let answer = console
        .patch(SEVENTH, &json!({"status": "planned"}))
        .send()
        .await;
    assert_eq!(answer.status, 200);
    let request = &answer.json()["request"];
    assert_eq!(request["status"], "planned");
    assert_eq!(request["updated_by"], "ana");
    let entries = console.recorded().await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].operator, "ana");
    assert_eq!(entries[0].setting, "feature_request.7.status");
    assert_eq!(entries[0].kind, ChangeKind::Applied);
    assert_eq!(entries[0].before.as_deref(), Some("new"));
    assert_eq!(entries[0].after.as_deref(), Some("planned"));
}

#[tokio::test]
async fn the_note_is_recorded_as_set_never_as_its_text() {
    let console = holding(vec![suggestion(7)]).await;
    let note = "talk to Bea about the API budget";
    console
        .patch(SEVENTH, &json!({"admin_note": note}))
        .send()
        .await;
    let entries = console.recorded().await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].setting, "feature_request.7.admin_note");
    assert_eq!(entries[0].before.as_deref(), Some("empty"));
    assert_eq!(entries[0].after.as_deref(), Some("set"));
    let rows = console.feature_requests.rows.lock();
    assert_eq!(rows[&7].admin_note.as_deref(), Some(note));
}

#[tokio::test]
async fn marking_a_duplicate_records_both_fields() {
    let console = holding(vec![suggestion(3), suggestion(7)]).await;
    let body = json!({"status": "duplicate", "duplicate_of": 3});
    assert_eq!(console.patch(SEVENTH, &body).send().await.status, 200);
    let entries = console.recorded().await;
    let mut changed: Vec<_> = entries
        .iter()
        .map(|e| (e.setting.as_str(), e.before.as_deref(), e.after.as_deref()))
        .collect();
    changed.sort_unstable();
    let expected = [
        ("feature_request.7.duplicate_of", None, Some("#3")),
        ("feature_request.7.status", Some("new"), Some("duplicate")),
    ];
    assert_eq!(changed, expected);
}

#[tokio::test]
async fn an_unchanged_value_records_nothing() {
    let console = holding(vec![suggestion(7)]).await;
    let answer = console
        .patch(SEVENTH, &json!({"status": "new"}))
        .send()
        .await;
    assert_eq!(answer.status, 200);
    assert!(console.recorded().await.is_empty());
}

/// Asserts that `body` is refused before anything changes.
async fn assert_refused(body: Value) {
    let console = holding(vec![suggestion(7)]).await;
    let answer = console.patch(SEVENTH, &body).send().await;
    assert_eq!(answer.status, 400, "{body}");
    assert!(console.feature_requests.changes.lock().is_empty(), "{body}");
    assert!(console.recorded().await.is_empty(), "{body}");
}

#[tokio::test]
async fn the_text_cannot_be_changed() {
    assert_refused(json!({"text": "something else"})).await;
}

#[tokio::test]
async fn bad_values_are_refused_before_anything_changes() {
    let bad = [
        json!({}),
        json!({"status": "shipped"}),
        json!({"admin_note": 12}),
        json!({"admin_note": "x".repeat(2001)}),
        json!({"duplicate_of": 7}),
        json!({"duplicate_of": true}),
        json!({"duplicate_of": "seven"}),
    ];
    for body in bad {
        assert_refused(body).await;
    }
}

#[tokio::test]
async fn an_unknown_duplicate_target_is_refused() {
    assert_refused(json!({"duplicate_of": 99})).await;
}

#[tokio::test]
async fn an_unknown_suggestion_is_404() {
    let console = TestConsole::new().await;
    let answer = console.patch(&format!("{LIST}/5"), &json!({"status": "done"}));
    assert_eq!(answer.send().await.status, 404);
    assert!(console.recorded().await.is_empty());
}
