//! Rank fusion, and the provenance that keeps its scores from being misread.
use chrono::DateTime;
use cyberfriend_core::{
    app::fusion::{RRF_K, reciprocal_rank_fusion},
    domain::{
        identity::ChannelRef,
        search::{RelevanceSource, SearchHit},
    },
};

fn ranking(ids: &[i64], first: f64, step: f64, source: RelevanceSource) -> Vec<SearchHit> {
    let hit = |(place, id): (usize, &i64)| SearchHit {
        window_id: *id,
        channel: ChannelRef::new("discord", 1),
        text: format!("w{id}"),
        starts_at: DateTime::UNIX_EPOCH,
        ends_at: DateTime::UNIX_EPOCH,
        score: first - place as f64 * step,
        relevance_source: source,
        message_ids: vec![],
        author_display: String::new(),
    };
    ids.iter().enumerate().map(hit).collect()
}

fn lexical(ids: &[i64]) -> Vec<SearchHit> {
    ranking(ids, 10.0, 1.0, RelevanceSource::Lexical)
}

fn vector(ids: &[i64]) -> Vec<SearchHit> {
    ranking(ids, 0.9, 0.01, RelevanceSource::Vector)
}

fn ids(hits: &[SearchHit]) -> Vec<i64> {
    hits.iter().map(|h| h.window_id).collect()
}

#[test]
fn agreement_between_rankings_wins() {
    let fused = reciprocal_rank_fusion(&[lexical(&[1, 2, 3]), vector(&[3, 1, 2])], None);
    assert_eq!(fused[0].window_id, 1);
}

#[test]
fn result_in_only_one_ranking_still_appears() {
    let fused = reciprocal_rank_fusion(&[lexical(&[1]), vector(&[2])], None);
    assert_eq!(ids(&fused), [1, 2]);
}

/// A consumer must be able to tell an RRF score from a similarity.
#[test]
fn fused_hits_are_tagged_as_fused() {
    let fused = reciprocal_rank_fusion(&[lexical(&[1, 2]), vector(&[2, 1])], None);
    assert_eq!(fused.len(), 2);
    assert!(
        fused
            .iter()
            .all(|h| h.relevance_source == RelevanceSource::FusedRrf)
    );
}

/// The trap this provenance exists for: first place scores about 0.016.
#[test]
fn first_place_score_is_small_by_construction() {
    let fused = reciprocal_rank_fusion(&[lexical(&[1])], None);
    assert_eq!(fused[0].score, 1.0 / (RRF_K + 1) as f64);
    assert!(fused[0].score < 0.02);
}

#[test]
fn ordering_is_deterministic_on_ties() {
    let rankings = [lexical(&[2, 1]), vector(&[1, 2])];
    let fused = reciprocal_rank_fusion(&rankings, None);
    assert_eq!(fused[0].score, fused[1].score);
    assert_eq!(ids(&fused), [1, 2]);
    assert_eq!(fused, reciprocal_rank_fusion(&rankings, None));
}

#[test]
fn limit_truncates_after_fusion_not_before() {
    let rankings = [lexical(&[1, 2, 3]), vector(&[3, 2, 1])];
    let fused = reciprocal_rank_fusion(&rankings, Some(2));
    assert_eq!(fused, reciprocal_rank_fusion(&rankings, None)[..2]);
}

#[test]
fn empty_rankings_fuse_to_nothing() {
    assert!(reciprocal_rank_fusion(&[], None).is_empty());
    assert!(reciprocal_rank_fusion(&[vec![], vec![]], None).is_empty());
}
