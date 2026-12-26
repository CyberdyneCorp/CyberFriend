//! What conversation memory will write, and on what provenance.
//!
//! A turn is withheld when its channels are unreadable, and that check is only as good as the
//! channels recorded. So anything whose readability cannot be checked again is not stored.
use std::sync::Arc;

use cyberfriend_core::{
    app::memory::{ConversationMemory, Provenance, answer_provenance},
    domain::identity::{ChannelRef, Channels, Viewer},
    ports::{
        answers::{Answer, Citation},
        memory::{ConversationLocation, Recollection, RememberedSummary, RememberedTurn},
    },
    testing::{
        builders::{alice, t0},
        memory_store::FakeMemoryStore,
        reasoning::{channel, channels},
    },
};

const GENERAL: i64 = 10;
const ENG: i64 = 11;

fn here() -> ConversationLocation {
    ConversationLocation {
        platform: "discord".into(),
        platform_location_id: GENERAL,
        direct: false,
    }
}

fn elsewhere(source: &str) -> ChannelRef {
    ChannelRef::new(source, 0)
}

fn cite(channel: ChannelRef) -> Citation {
    Citation {
        source_system: channel.platform.clone(),
        ..Citation::corpus(channel, 1, "someone", "excerpt", "https://x")
    }
}

fn citing(cited: impl IntoIterator<Item = ChannelRef>) -> Answer {
    Answer {
        citations: cited.into_iter().map(cite).collect(),
        ..Answer::new("the answer")
    }
}

fn provenance(answer: &Answer, consulted: &Channels, shown: &Recollection) -> Option<Channels> {
    answer_provenance(&here(), answer, consulted, shown)
}

fn unprompted(
    answer: &Answer,
    consulted: impl IntoIterator<Item = ChannelRef>,
) -> Option<Channels> {
    let consulted = consulted.into_iter().collect();
    provenance(answer, &consulted, &Recollection::default())
}

#[test]
fn corpus_citations_are_recorded_by_channel() {
    let answer = citing([channel(GENERAL), channel(ENG)]);
    assert_eq!(unprompted(&answer, []), Some(channels(&[GENERAL, ENG])));
}

/// An uncited sentence paraphrased from a window must not outlive a revocation of its channel.
#[test]
fn consulted_but_uncited_channels_are_part_of_provenance() {
    let answer = citing([channel(GENERAL)]);
    let found = unprompted(&answer, [channel(ENG)]);
    assert_eq!(found, Some(channels(&[GENERAL, ENG])));
}

#[test]
fn web_results_carry_no_channel() {
    let answer = citing([elsewhere("web")]);
    let found = unprompted(&answer, [elsewhere("web")]);
    assert_eq!(found, Some(Channels::new()));
}

#[test]
fn an_answer_resting_on_nothing_has_empty_not_unknown_provenance() {
    assert_eq!(unprompted(&citing([]), []), Some(Channels::new()));
}

/// A source added later, or a federated tool with its own access rules, cannot be checked again
/// against Discord channels.
#[test]
fn an_unknown_source_system_makes_provenance_unknown() {
    let answer = citing([channel(GENERAL), elsewhere("issues")]);
    assert_eq!(unprompted(&answer, []), None);
}

#[test]
fn an_unknown_consulted_platform_makes_provenance_unknown() {
    let answer = citing([channel(GENERAL)]);
    assert_eq!(unprompted(&answer, [elsewhere("issues")]), None);
}

/// One turn that drew on `turn`, and a summary covering `summary` unless that is empty.
fn shown(turn: Channels, summary: Channels) -> Recollection {
    let summary = (!summary.is_empty()).then(|| RememberedSummary {
        text: "digest".into(),
        through_turn_id: 1,
        created_at: t0(),
        covered_channels: summary,
    });
    Recollection {
        summaries: summary.into_iter().collect(),
        turns: vec![RememberedTurn {
            turn_id: 2,
            question: "q".into(),
            answer: "a".into(),
            asked_at: t0(),
            source_channels: turn,
        }],
    }
}

/// Regression: a follow-up may restate what it was reminded of.
#[test]
fn a_turn_inherits_the_channels_of_the_memory_it_was_shown() {
    let shown = shown(channels(&[ENG]), channels(&[12]));
    let found = provenance(&citing([channel(GENERAL)]), &Channels::new(), &shown);
    assert_eq!(found, Some(channels(&[GENERAL, ENG, 12])));
}

/// The empty set passes every check, so a web answer shown #eng memory must not be stored with it.
#[test]
fn a_web_only_turn_shown_memory_is_not_channel_free() {
    let shown = shown(channels(&[ENG]), Channels::new());
    let consulted = Channels::from([elsewhere("web")]);
    let found = provenance(&citing([]), &consulted, &shown);
    assert_eq!(found, Some(channels(&[ENG])));
}

#[test]
fn memory_on_a_foreign_platform_makes_provenance_unknown() {
    let shown = shown(
        Channels::from([ChannelRef::new("slack", ENG)]),
        Channels::new(),
    );
    let found = provenance(&citing([channel(GENERAL)]), &Channels::new(), &shown);
    assert_eq!(found, None);
}

// --- the service ---------------------------------------------------------

fn viewer() -> Viewer {
    Viewer {
        person: alice(),
        visible_channels: channels(&[GENERAL]),
    }
}

fn memory(store: &Arc<FakeMemoryStore>, recent_turns: usize) -> ConversationMemory {
    ConversationMemory::new(store.clone(), recent_turns, None).unwrap()
}

async fn remember(store: &Arc<FakeMemoryStore>, answer: &Answer, consulted: &[i64]) -> bool {
    let read = Provenance {
        consulted: &channels(consulted),
        informed_by: &Recollection::default(),
    };
    let memory = memory(store, 6);
    let stored = memory.remember(&viewer(), &here(), "q", answer, read).await;
    stored.unwrap()
}

#[tokio::test]
async fn unverifiable_turns_never_reach_the_store() {
    let store = Arc::new(FakeMemoryStore::default());
    assert!(!remember(&store, &citing([elsewhere("issues")]), &[]).await);
    assert!(store.turns.lock().is_empty());
}

#[tokio::test]
async fn a_turn_is_stored_under_the_viewers_own_person() {
    let store = Arc::new(FakeMemoryStore::default());
    assert!(remember(&store, &citing([channel(GENERAL)]), &[ENG]).await);
    let turns = store.turns.get();
    assert_eq!(turns.len(), 1);
    let kept = &turns[0];
    assert_eq!((&kept.person, &kept.location), (&alice(), &here()));
    assert_eq!(
        (&*kept.row.question, &*kept.row.answer),
        ("q", "the answer")
    );
    assert_eq!(kept.row.source_channels, channels(&[GENERAL, ENG]));
}

#[tokio::test]
async fn recall_passes_the_viewer_and_the_bound() {
    let store = Arc::new(FakeMemoryStore::default());
    memory(&store, 3).recall(&viewer(), &here()).await.unwrap();
    assert_eq!(store.recalls.get(), [(viewer(), here(), 3)]);
}

#[test]
fn a_non_positive_bound_is_refused() {
    let store = Arc::new(FakeMemoryStore::default());
    assert!(ConversationMemory::new(store, 0, None).is_err());
}

/// Regression: every wallet, positions and price answer was dropped as unverifiable, so a follow-up
/// had no earlier question to take its address from.
#[test]
fn a_turn_resting_on_public_chain_or_market_data_is_remembered() {
    for source in [
        "chain_balances",
        "defi_positions",
        "market_crypto",
        "market_fx",
        "market_index",
    ] {
        let found = unprompted(&citing([elsewhere(source)]), [elsewhere(source)]);
        assert_eq!(found, Some(Channels::new()), "{source}");
    }
}

/// Public data is known to have no access rule; an MCP server is not.
#[test]
fn an_allowlisted_mcp_server_is_still_not_remembered() {
    let source = || elsewhere("context7");
    assert_eq!(unprompted(&citing([source()]), [source()]), None);
}
