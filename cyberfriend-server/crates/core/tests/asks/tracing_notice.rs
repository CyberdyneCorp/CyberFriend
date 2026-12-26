//! The one-time "your questions are recorded" notice: its text, and when it is due.
use std::{collections::BTreeSet, sync::Arc};

use cyberfriend_core::{
    app::{
        clock::fixed_clock,
        language::Language,
        tracing_notice::{NOTICE_VERSION, TracingNotice, notice_text, recording_statement},
    },
    testing::{
        builders::{alice, bob, t0},
        tracing_notice_store::FakeNoticeStore,
    },
};

const EN_NOTICE: &str = "**Note:** Your questions and my answers are recorded for up to 90 days, and \
     CyberFriend admins can read them. Use `/privacy` to see how many are kept or to delete them.";
const PT_NOTICE: &str = "**Aviso:** Suas perguntas e minhas respostas ficam registradas por até 90 \
     dias, e os administradores do CyberFriend podem lê-las. Use `/privacy` para ver quantas estão \
     guardadas ou apagá-las.";

#[test]
fn the_notice_texts() {
    assert_eq!(notice_text(Language::English, 90), EN_NOTICE);
    assert_eq!(notice_text(Language::Portuguese, 90), PT_NOTICE);
    // A language the notice is not written in gets English.
    assert_eq!(notice_text(Language::Unknown, 90), EN_NOTICE);
}

#[test]
fn the_period_comes_from_the_setting() {
    let cases = [
        (Language::English, 30, "up to 30 days"),
        (Language::English, 1, "up to 1 day,"),
        (Language::Portuguese, 1, "por até 1 dia,"),
    ];
    for (language, days, period) in cases {
        let statement = recording_statement(language, days);
        assert!(statement.contains(period), "{statement}");
    }
}

fn notice(store: &Arc<FakeNoticeStore>) -> TracingNotice {
    TracingNotice::new(store.clone(), 90).with_clock(fixed_clock(t0()))
}

#[tokio::test]
async fn it_is_due_once_per_person_and_version() {
    let store = Arc::new(FakeNoticeStore::default());
    assert!(notice(&store).due(&alice()).await);
    assert!(!notice(&store).due(&alice()).await);
    assert!(notice(&store).due(&bob()).await);
    assert_eq!(store.told.get()[&alice()], (NOTICE_VERSION, t0()));

    let newer = notice(&store).with_version(NOTICE_VERSION + 1);
    assert!(newer.due(&alice()).await);
    assert!(!newer.due(&alice()).await);
}

/// They are never exported, so the notice would be false.
#[tokio::test]
async fn it_is_never_due_to_an_opted_out_person() {
    let store = Arc::new(FakeNoticeStore {
        opted_out: BTreeSet::from([alice()]),
        ..FakeNoticeStore::default()
    });
    assert!(!notice(&store).due(&alice()).await);
    assert!(store.told.get().is_empty());
}

#[tokio::test]
async fn a_failing_store_means_no_notice_and_no_error() {
    let store = Arc::new(FakeNoticeStore {
        fail: true,
        ..FakeNoticeStore::default()
    });
    assert!(!notice(&store).due(&alice()).await);
}
