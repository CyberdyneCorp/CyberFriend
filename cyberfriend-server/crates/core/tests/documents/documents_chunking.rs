//! Prose chunking, and why it is not conversational windowing.
//!
//! A retrievable chunk ends at a boundary a reader would recognise, carries the heading it sits
//! under, overlaps its neighbour, and knows where in the document it came from.
use cyberfriend_core::app::documents::{
    chunking::{ProseChunker, detect_headings},
    model::{DocumentChunk, TextSegment},
    policy::ChunkingLimits,
};

fn chunk(segments: &[TextSegment]) -> Vec<DocumentChunk> {
    let small = ChunkingLimits {
        max_tokens: 40,
        overlap_tokens: 12,
        ..Default::default()
    };
    ProseChunker::new(small).chunk(segments)
}

fn body(text: impl Into<String>) -> TextSegment {
    TextSegment::body(text, "p. 1")
}

fn heading(text: &str) -> TextSegment {
    TextSegment::heading(text, "p. 1", 1)
}

#[test]
fn short_documents_stay_in_one_piece() {
    let chunks = chunk(&[body("A single short paragraph.")]);
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].text, "A single short paragraph.");
}

#[test]
fn a_long_document_is_split_into_overlapping_units() {
    let paragraphs: Vec<_> = (0..12)
        .map(|i| body(format!("Paragraph number {i} with a few words in it.")))
        .collect();
    let chunks = chunk(&paragraphs);
    assert!(chunks.len() > 1);
    // An answer straddling the boundary is still in one retrievable unit.
    let tail = chunks[0].text.lines().last().unwrap();
    assert!(chunks[1].text.contains(tail));
}

#[test]
fn headings_are_hard_boundaries_and_are_carried_into_the_chunk() {
    let chunks = chunk(&[
        heading("Deployment"),
        body("Roll forward, never back."),
        heading("Rollback"),
        body("Only with the on-call present."),
    ]);
    let headings: Vec<_> = chunks.iter().map(|c| c.heading.as_deref()).collect();
    assert_eq!(headings, [Some("Deployment"), Some("Rollback")]);
    // The text on either side is about a different thing; overlapping them blurs both.
    assert!(!chunks[1].text.contains("Roll forward"));
}

#[test]
fn each_chunk_records_where_in_the_document_it_starts() {
    let mut segments = vec![body("Opening line.")];
    segments.extend((0..20).map(|i| TextSegment::body(format!("Later line {i}."), "p. 4")));
    let chunks = chunk(&segments);
    assert_eq!(chunks[0].location, "p. 1");
    assert!(chunks.iter().any(|c| c.location == "p. 4"));
}

#[test]
fn a_paragraph_larger_than_the_budget_splits_at_sentence_ends() {
    let sentences: Vec<_> = (0..40)
        .map(|i| format!("This is sentence number {i}."))
        .collect();
    let chunks = chunk(&[body(sentences.join(" "))]);
    assert!(chunks.len() > 1);
    assert!(chunks.iter().all(|c| c.text.trim().ends_with('.')));
}

/// Minified text, or an attempt to defeat chunking, is still indexed.
#[test]
fn a_single_unbroken_run_is_still_chunked_rather_than_dropped() {
    let chunks = chunk(&[body("word ".repeat(600))]);
    assert!(chunks.len() > 1);
    assert!(chunks.iter().all(|c| !c.text.is_empty()));
}

#[test]
fn heading_detection_finds_markdown_and_numbered_sections() {
    let lines = [
        "# Overview",
        "Some prose here.",
        "2.1 Rollback procedure",
        "More prose.",
    ];
    let segments = detect_headings(lines, "p. 2");
    let headings: Vec<_> = segments
        .iter()
        .filter(|s| s.is_heading())
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(headings, ["Overview", "2.1 Rollback procedure"]);
    assert_eq!(segments[0].location, "p. 2 line 1");
}

#[test]
fn a_trailing_heading_with_no_body_is_not_a_chunk() {
    let chunks = chunk(&[body("Body."), heading("Appendix")]);
    assert_eq!(chunks.len(), 1);
    assert!(!chunks[0].text.contains("Appendix"));
}

/// A guard against the refactor that "deduplicates" the two. Window logic splits on silence and
/// message counts, which a document does not have: here far more segments than a window holds
/// stay together, because they fit the token budget.
#[test]
fn chunking_is_not_the_conversational_windower() {
    let segments: Vec<_> = (0..30).map(|_| body("a")).collect();
    let chunks = chunk(&segments);
    assert_eq!(chunks.len(), 1);
    let source = include_str!("../../src/app/documents/chunking.rs");
    assert!(!source.contains("WindowBuilder"));
}
