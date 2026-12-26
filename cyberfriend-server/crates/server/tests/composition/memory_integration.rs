//! Conversation memory, reached from the composed ask service.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        clock::fixed_clock,
        conversation::{ConversationSummariser, Conversations, MemoryPolicy},
    },
    testing::memory_store::FakeMemoryStore,
};
use cyberfriend_server::composition::{AskParts, build_ask_service, memory_policy};

use crate::ingesting::{EVERYTHING_OFF, job_names};
use crate::support::{Answers, Chat, GENERAL, LEAD, ask, load, now, readers, settings};

const EARLIER: &str = "what did we decide about the deploy freeze?";

/// Also what `the_composed_ask_service_resolves_profiles_from_the_guild` looked for: the profile the
/// answer service is handed is the one the guild knows.
#[tokio::test]
async fn a_question_asked_through_the_built_bot_is_remembered_and_recalled() {
    let store = Arc::new(FakeMemoryStore::default());
    let clock = fixed_clock(now());
    let policy = MemoryPolicy::default();
    let summariser = ConversationSummariser::new(store.clone(), Arc::new(Chat::default()), policy);
    let conversations = Conversations::new(store.clone(), summariser, None).unwrap();
    let answers = Answers::saying("ok");
    let parts = AskParts {
        conversations: Some(Arc::new(conversations)),
        ..AskParts::default()
    };
    let asks = build_ask_service(readers(), answers.clone(), parts, clock);

    ask(&asks, LEAD, EARLIER, Some(GENERAL)).await;
    ask(&asks, LEAD, "and last month?", Some(GENERAL)).await;

    assert_eq!(store.questions(), [EARLIER, "and last month?"]);
    let seen = answers.seen.get();
    let recalled = &seen.last().unwrap().memory.turns;
    let recalled: Vec<_> = recalled.iter().map(|turn| &*turn.question).collect();
    assert_eq!(recalled, [EARLIER]);
}

#[tokio::test]
async fn the_composed_ask_service_resolves_profiles_from_the_guild() {
    let answers = Answers::saying("ok");
    let parts = AskParts::default();
    let asks = build_ask_service(readers(), answers.clone(), parts, fixed_clock(now()));
    ask(&asks, LEAD, "who owns billing?", Some(GENERAL)).await;
    let seen = answers.seen.get();
    let profile = seen[0].asker_profile.as_ref().expect("no profile");
    assert!(
        profile.role_names.iter().any(|role| role == "lead"),
        "{profile:?}"
    );
}

#[test]
fn blank_memory_settings_fall_back_to_their_defaults() {
    let settings = settings(&[
        ("MEMORY_RECENT_TURNS", ""),
        ("MEMORY_SUMMARISE_AFTER_TURNS", "  "),
        ("MEMORY_RETENTION_DAYS", ""),
    ]);
    assert_eq!(settings.memory_recent_turns, 6);
    assert_eq!(settings.memory_summarise_after_turns, 12);
    assert_eq!(settings.memory_retention_days, 30);
    let policy = memory_policy(&settings).unwrap();
    assert_eq!(
        (policy.recent_turns(), policy.summarise_after_turns()),
        (6, 12)
    );
}

#[test]
fn memory_settings_that_cannot_work_refuse_to_boot() {
    let refused: [&[(&str, &str)]; 3] = [
        &[
            ("MEMORY_RECENT_TURNS", "12"),
            ("MEMORY_SUMMARISE_AFTER_TURNS", "12"),
        ],
        &[("MEMORY_RETENTION_DAYS", "0")],
        &[("MEMORY_RECENT_TURNS", "-1")],
    ];
    for changes in refused {
        assert!(load(changes).is_err(), "{changes:?}");
    }
}

/// Unconditional: what was remembered while something was on still ages out once it is off.
#[tokio::test]
async fn the_ingest_process_runs_the_retention_sweep() {
    assert!(job_names(&EVERYTHING_OFF).contains(&"memory"));
}
