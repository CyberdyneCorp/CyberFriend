//! Reciprocal Rank Fusion over independently ranked result lists.
//!
//! RRF uses only rank, so it combines a BM25 score and a cosine distance without comparing them.
//! The result is NOT a probability or a similarity: with k=60, first place scores about 0.016. Every
//! hit carries its `relevance_source` so a consumer can tell what kind of number it holds.
use indexmap::IndexMap;

use crate::domain::search::{RelevanceSource, SearchHit};

pub const RRF_K: usize = 60;

/// Fuses ranked lists. Input order within each list is the ranking.
pub fn reciprocal_rank_fusion(rankings: &[Vec<SearchHit>], limit: Option<usize>) -> Vec<SearchHit> {
    let mut fused: IndexMap<i64, SearchHit> = IndexMap::new();
    for ranking in rankings {
        for (rank, hit) in ranking.iter().enumerate() {
            let entry = fused.entry(hit.window_id).or_insert_with(|| SearchHit {
                score: 0.0,
                relevance_source: RelevanceSource::FusedRrf,
                ..hit.clone()
            });
            entry.score += 1.0 / (RRF_K + rank + 1) as f64;
        }
    }
    let mut hits: Vec<_> = fused.into_values().collect();
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.window_id.cmp(&b.window_id))
    });
    hits.truncate(limit.unwrap_or(usize::MAX));
    hits
}
