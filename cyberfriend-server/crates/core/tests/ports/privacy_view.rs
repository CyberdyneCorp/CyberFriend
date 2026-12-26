//! What the inventory hands to a server channel. The rendering belongs to another area.
use cyberfriend_core::ports::{
    facts::FactKind,
    privacy::{ErasureCounts, ErasureStep, HeldFact, Inventory, MediaCounts, MemoryCounts},
};
use serde_json::json;

const EMAIL: &str = "leo@example.com";
const QUESTION: &str = "when is the secret launch?";

fn inventory() -> Inventory {
    let fact = |kind, value: &str| HeldFact {
        kind,
        value: value.into(),
    };
    Inventory {
        known: true,
        facts: vec![
            fact(FactKind::EthWallet, "0xaaa"),
            fact(FactKind::Email, EMAIL),
            fact(FactKind::EthWallet, "0xbbb"),
        ],
        recent_questions: vec![QUESTION.into()],
        memory: MemoryCounts {
            direct_turns: 3,
            channel_summaries: 2,
            ..MemoryCounts::default()
        },
        media: MediaCounts {
            by_kind: vec![("voice".into(), 2), ("image".into(), 1)],
            with_text: 1,
        },
        ..Inventory::default()
    }
}

#[test]
fn the_summary_type_has_nowhere_to_put_a_value() {
    let summary = inventory().summary();
    // Each kind once, in the order of the facts.
    assert_eq!(summary.fact_kinds, [FactKind::EthWallet, FactKind::Email]);
    let written = format!("{summary:?}");
    for private in [EMAIL, QUESTION, "0xaaa", "0xbbb"] {
        assert!(!written.contains(private), "{private}");
    }
}

#[test]
fn erasure_counts_come_from_the_inventory_and_survive_storage() {
    let counts = ErasureCounts::of(&inventory());
    assert_eq!((counts.facts, counts.memory, counts.media), (3, 5, 3));
    let stored = serde_json::to_value(counts).unwrap();
    assert_eq!(
        serde_json::from_value::<ErasureCounts>(stored).ok(),
        Some(counts)
    );
    // A row written by another version of the program.
    let other = json!({"facts": 2, "retired": 9});
    let read: ErasureCounts = serde_json::from_value(other).unwrap();
    let expected = ErasureCounts {
        facts: 2,
        ..ErasureCounts::default()
    };
    assert_eq!(read, expected);
}

#[test]
fn erasure_steps_are_numbered_as_they_are_stored() {
    let numbers = ErasureStep::ALL.map(ErasureStep::number);
    assert_eq!(numbers, [1, 2, 4, 5, 6, 7, 8]);
    assert_eq!(ErasureStep::from_number(4), Some(ErasureStep::TracesMarked));
    assert_eq!(ErasureStep::from_number(3), None);
}
