//! Source provenance, from the evidence item to the citation.
//!
//! An answer that blends what a colleague said with what a search engine returned, and renders both
//! the same way, is worse than no answer: the reader cannot tell which half is the team's record.
use cyberfriend_core::{
    app::reasoning::evidence::{Evidence, EvidenceLedger, SOURCE_DISCORD, SOURCE_WEB},
    domain::{
        identity::ChannelRef,
        search::{RelevanceSource, SearchHit},
    },
    testing::{builders::t0, reasoning::evidence},
};

fn web_item(window_id: i64) -> Evidence {
    Evidence {
        channel: ChannelRef::new("web", 0),
        source_system: SOURCE_WEB.into(),
        message_ids: Vec::new(),
        ..evidence(window_id)
    }
}

#[test]
fn a_citation_carries_the_source_system_of_its_evidence() {
    assert_eq!(web_item(2).citation().source_system, SOURCE_WEB);
    assert_eq!(evidence(1).citation().source_system, SOURCE_DISCORD);
}

/// Stated positively, so a source added later is external by default.
#[test]
fn only_the_corpus_counts_as_the_corpus() {
    assert!(evidence(1).from_corpus());
    assert!(!web_item(2).from_corpus());
    assert!(!web_item(2).citation().is_corpus());
}

#[test]
fn a_hit_can_be_tagged_with_the_system_it_came_from() {
    let hit = SearchHit {
        window_id: 5,
        channel: ChannelRef::new("web", 0),
        text: "text".into(),
        starts_at: t0(),
        ends_at: t0(),
        score: 0.1,
        relevance_source: RelevanceSource::FusedRrf,
        message_ids: Vec::new(),
        author_display: String::new(),
    };
    let built = Evidence {
        source_system: SOURCE_WEB.into(),
        ..Evidence::from_hit(hit, "https://example.com", "")
    };
    assert_eq!(built.source_system, SOURCE_WEB);
    assert!(!built.from_corpus());
}

/// The last hop that holds the evidence: a kind dropped here is unrecoverable.
#[test]
fn the_ledger_hands_back_citations_that_still_know_their_source() {
    let mut ledger = EvidenceLedger::default();
    ledger.add([evidence(1), web_item(2)], None);
    let citations = ledger.citations(&[1, 2]);
    let sources: Vec<_> = citations.iter().map(|c| c.source_system.as_str()).collect();
    assert_eq!(sources, [SOURCE_DISCORD, SOURCE_WEB]);
}
