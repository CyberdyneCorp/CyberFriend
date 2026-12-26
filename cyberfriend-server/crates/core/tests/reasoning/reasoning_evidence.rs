//! The evidence ledger: deduplication, and what counts as the same query.
use chrono::{DateTime, TimeZone, Utc};
use cyberfriend_core::{
    app::reasoning::evidence::{Evidence, EvidenceLedger, query_signature},
    domain::search::{RelevanceSource, SearchHit, SearchQuery},
    testing::reasoning::channel,
};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 1, 0, 0, 0).unwrap()
}

fn item(window_id: i64) -> Evidence {
    let text = format!("window {window_id}").repeat(40);
    Evidence {
        url: format!("https://discord.com/{window_id}"),
        author_display: "sam".into(),
        message_ids: vec![window_id * 10, window_id * 10 + 1],
        ..Evidence::new(
            window_id,
            channel(100),
            text,
            0.4,
            RelevanceSource::Reranked,
        )
    }
}

#[test]
fn only_unseen_windows_count_as_new() {
    let mut ledger = EvidenceLedger::new();
    assert_eq!(ledger.add(vec![item(1), item(2)], None), 2);
    assert_eq!(ledger.add(vec![item(2), item(3)], None), 1);
    assert_eq!(ledger.window_ids(), [1, 2, 3].into());
    assert_eq!(ledger.len(), 3);
}

#[test]
fn a_query_differing_only_in_word_order_is_the_same_query() {
    let mut ledger = EvidenceLedger::new();
    assert!(ledger.note_query(&SearchQuery::new("deploy script owner")));
    assert!(!ledger.note_query(&SearchQuery::new("Owner DEPLOY script")));
}

#[test]
fn a_wider_result_count_or_time_range_is_a_different_query() {
    let mut ledger = EvidenceLedger::new();
    let deploys = SearchQuery::new("deploys");
    let wider = SearchQuery {
        limit: 40,
        ..deploys.clone()
    };
    let since = SearchQuery {
        since: Some(now()),
        ..wider.clone()
    };
    for query in [deploys, wider, since] {
        assert!(ledger.note_query(&query), "{query:?}");
    }
}

#[test]
fn the_signature_covers_the_facets_a_correction_may_change() {
    let base = SearchQuery::new("deploys");
    let until = SearchQuery {
        until: Some(now()),
        ..base.clone()
    };
    assert_ne!(query_signature(&base), query_signature(&until));
}

#[test]
fn citations_resolve_only_ids_the_run_holds() {
    let mut ledger = EvidenceLedger::new();
    ledger.add(vec![item(1), item(2)], None);
    let citations = ledger.citations(&[2, 999, 2, 1]);

    let messages: Vec<_> = citations.iter().map(|c| c.message_id).collect();
    assert_eq!(messages, [20, 10]);
    assert!(citations.iter().all(|c| c.author_display == "sam"));
    assert!(citations[0].excerpt.chars().count() <= 240);
}

#[test]
fn evidence_is_built_from_a_search_hit_with_its_link() {
    let hit = SearchHit {
        window_id: 5,
        channel: channel(100),
        text: "text".into(),
        starts_at: now(),
        ends_at: now(),
        score: 0.016,
        relevance_source: RelevanceSource::FusedRrf,
        message_ids: vec![50],
        author_display: String::new(),
    };
    let built = Evidence::from_hit(hit, "https://discord.com/5", "kim");

    assert_eq!(built.window_id, 5);
    assert_eq!(built.relevance_source, RelevanceSource::FusedRrf);
    assert_eq!(built.citation().url, "https://discord.com/5");
    assert_eq!(built.source_system, "discord");
}

#[test]
fn a_window_with_no_resolvable_message_still_cites_its_channel() {
    let orphan = Evidence::new(9, channel(100), "text", 0.1, RelevanceSource::Reranked);
    assert_eq!(orphan.citation().message_id, 0);
    assert_eq!(orphan.citation().channel, channel(100));
}
