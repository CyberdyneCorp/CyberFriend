//! Sniffing and extraction for the formats we accept.
//!
//! The sniffing tests are the security-relevant half: the format a file is parsed as must come
//! from its bytes, and must agree with what the uploader claimed.
use cyberfriend_adapters::documents::parsers::{self, decode};
use cyberfriend_core::app::documents::{
    model::{DocumentFormat, ExtractedDocument, SkipReason, TextSegment},
    sniffing::{SniffResult, classify, declared_format, sniff},
};

use super::documents_corpus::{
    archive, docx, markdown, pdf, pdf_of_streams, test_limits, zip_of_anything,
};

fn check(data: &[u8], filename: &str, media_type: Option<&str>) -> SniffResult {
    let all = DocumentFormat::ALL.into();
    classify(data, filename, media_type, &all, &test_limits())
}

fn parse(data: &[u8], format: DocumentFormat) -> ExtractedDocument {
    parsers::parse(data, format, &test_limits()).unwrap()
}

fn headings(document: &ExtractedDocument) -> Vec<&str> {
    let headings = document.segments.iter().filter(|s| s.is_heading());
    headings.map(|s| s.text.as_str()).collect()
}

/// The text of a one-page PDF with this content stream.
fn drawn(stream: &str) -> String {
    let data = pdf_of_streams(&[stream.to_owned()], &[]);
    parse(&data, DocumentFormat::Pdf).text()
}

#[test]
fn pdf_is_recognised_from_its_magic_bytes() {
    let data = pdf(&["hello"], &[]);
    assert_eq!(sniff(&data, &test_limits()), Ok(DocumentFormat::Pdf));
}

#[test]
fn docx_is_recognised_from_the_parts_inside_the_zip() {
    let data = docx(&[("Title", 1), ("Body text", 0)], &[], &[]);
    assert_eq!(sniff(&data, &test_limits()), Ok(DocumentFormat::Docx));
}

#[test]
fn a_plain_zip_is_not_a_document() {
    assert_eq!(
        sniff(&zip_of_anything(), &test_limits()),
        Err(SkipReason::NotAllowlisted)
    );
}

#[test]
fn an_archive_that_climbs_or_has_too_many_entries_is_not_a_document() {
    let climbing = archive(&[("word/document.xml", "<a/>"), ("word/../../x", "")]);
    assert_eq!(
        sniff(&climbing, &test_limits()),
        Err(SkipReason::NotAllowlisted)
    );

    let names: Vec<_> = (0..=512).map(|i| format!("part{i}")).collect();
    let parts: Vec<_> = names.iter().map(|name| (name.as_str(), "")).collect();
    assert_eq!(
        sniff(&archive(&parts), &test_limits()),
        Err(SkipReason::ExtractedTooLarge)
    );
}

#[test]
fn binary_content_is_not_treated_as_text() {
    assert!(sniff(&b"\x00\x01\x02\x03".repeat(100), &test_limits()).is_err());
}

#[test]
fn declared_format_prefers_the_extension() {
    let declared = declared_format("notes.md", Some("application/octet-stream"));
    assert_eq!(declared, Some(DocumentFormat::Markdown));
    let declared = declared_format("notes", Some("text/csv"));
    assert_eq!(declared, Some(DocumentFormat::Csv));
    assert_eq!(declared_format("notes.bin", None), None);
}

#[test]
fn text_subtype_comes_from_the_name_because_the_bytes_cannot_say() {
    let result = check(b"a,b\n1,2\n", "rows.csv", Some("text/csv"));
    assert_eq!(result, Ok(DocumentFormat::Csv));
}

#[test]
fn a_format_off_the_allowlist_is_skipped_unparsed() {
    let allowed = [DocumentFormat::PlainText].into();
    let data = pdf(&["hello"], &[]);
    assert_eq!(
        classify(&data, "report.pdf", None, &allowed, &test_limits()),
        Err(SkipReason::NotAllowlisted)
    );
}

#[test]
fn an_oversized_file_is_skipped_before_anything_reads_it() {
    let oversized = vec![b'x'; test_limits().max_input_bytes + 1];
    assert_eq!(
        check(&oversized, "big.txt", None),
        Err(SkipReason::TooLarge)
    );
}

#[test]
fn pdf_text_is_extracted_with_a_page_location_for_each_chunk() {
    let document = parse(
        &pdf(&["first page", "second page"], &[]),
        DocumentFormat::Pdf,
    );
    for page in ["p. 1", "p. 2"] {
        assert!(
            document
                .segments
                .iter()
                .any(|s| s.location.starts_with(page))
        );
    }
}

#[test]
fn pdf_metadata_is_captured_as_content() {
    let data = pdf(
        &["body"],
        &[("Title", "Quarterly review"), ("Keywords", "rollout")],
    );
    let document = parse(&data, DocumentFormat::Pdf);
    let title = ("Title".to_owned(), "Quarterly review".to_owned());
    assert!(document.metadata.contains(&title));
    assert_eq!(document.title.as_deref(), Some("Quarterly review"));
}

/// Lines and words come from where text is placed, not only from the line operators.
#[test]
fn pdf_lines_and_words_follow_the_position_of_the_text() {
    let cases = [
        (
            "BT /F1 12 Tf 72 720 Td (one) Tj 0 -14 Td (two) Tj ET",
            "one\ntwo",
        ),
        (
            "BT /F1 12 Tf 1 0 0 1 72 720 Tm (one) Tj 1 0 0 1 72 700 Tm (two) Tj ET",
            "one\ntwo",
        ),
        (
            "BT /F1 12 Tf 72 720 Td (one) Tj ET BT /F1 12 Tf 200 720 Td (two) Tj ET",
            "one two",
        ),
        ("BT /F1 12 Tf [(wo) 20 (rd) -300 (next)] TJ ET", "word next"),
        (
            "BT /F1 12 Tf 14 TL (one) Tj (two) ' 1 2 (three) \" ET",
            "one\ntwo\nthree",
        ),
        // The scale is in the page's matrix, and `Q` restores it.
        (
            "q 0.1 0 0 0.1 0 0 cm BT /F1 120 Tf 0 7200 Td (one) Tj ET Q \
             BT /F1 12 Tf 0 720 Td 30 0 Td (two) Tj ET",
            "one two",
        ),
    ];
    for (stream, expected) in cases {
        assert_eq!(drawn(stream), expected, "{stream}");
    }
}

#[test]
fn docx_headings_footnotes_and_properties_all_come_through() {
    let data = docx(
        &[
            ("Deployment procedure", 1),
            ("Roll forward, never back.", 0),
        ],
        &["Approved by the platform team."],
        &[("title", "Runbook"), ("creator", "ops")],
    );
    let document = parse(&data, DocumentFormat::Docx);
    assert_eq!(headings(&document), ["Deployment procedure"]);
    assert!(
        document
            .segments
            .iter()
            .any(|s| s.location.starts_with("footnote"))
    );
    let title = ("title".to_owned(), "Runbook".to_owned());
    assert!(document.metadata.contains(&title));
}

#[test]
fn markdown_headings_become_boundaries() {
    let data = markdown(&[
        ("Scope", "What this covers."),
        ("Risks", "What could go wrong."),
    ]);
    let document = parse(&data, DocumentFormat::Markdown);
    assert_eq!(headings(&document), ["Scope", "Risks"]);
}

#[test]
fn csv_rows_carry_their_column_names() {
    let document = parse(
        b"service,owner\napi,ops\n\nweb,frontend,extra",
        DocumentFormat::Csv,
    );
    assert_eq!(
        document.segments,
        [
            TextSegment::heading("service, owner", "row 1", 1),
            TextSegment::body("service: api; owner: ops", "row 2"),
            // The empty row counts.
            TextSegment::body("service: web; owner: frontend; column 3: extra", "row 4"),
        ]
    );
}

/// Locations and order as `xml.etree.ElementTree` gives them: a tail comes before the children.
#[test]
fn xml_text_is_located_by_the_path_of_its_element() {
    let xml = br#"<?xml version="1.0" encoding="iso-8859-1"?>
        <r xmlns="urn:x">caf<!-- no -->&#233; <b xmlns="">in<c>deep</c></b> tail<![CDATA[ <&>]]></r>"#;
    let document = parse(xml, DocumentFormat::Xml);
    assert_eq!(
        document.segments,
        [
            TextSegment::body("café", "{urn:x}r"),
            TextSegment::body("in", "{urn:x}r/b"),
            TextSegment::body("tail <&>", "{urn:x}r/b"),
            TextSegment::body("deep", "{urn:x}r/b/c"),
        ]
    );
}

#[test]
fn text_is_decoded_from_the_encodings_people_use() {
    let cases: [(&[u8], &str); 5] = [
        ("ação €".as_bytes(), "ação €"),
        (b"\xef\xbb\xbfplain", "plain"),
        (b"\xff\xfe\x14\x20x\x00", "—x"),
        (
            b"A reuni\xe3o de amanh\xe3 est\xe1 confirmada, n\xe3o falte.",
            "A reunião de amanhã está confirmada, não falte.",
        ),
        (b"", ""),
    ];
    for (data, expected) in cases {
        assert_eq!(decode(data), expected);
    }
}

#[test]
fn an_empty_file_is_not_indexed() {
    assert_eq!(
        parsers::parse(b"   \n  ", DocumentFormat::PlainText, &test_limits()),
        Err(SkipReason::Empty)
    );
}
