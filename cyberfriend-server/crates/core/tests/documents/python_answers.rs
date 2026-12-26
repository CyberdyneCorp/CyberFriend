//! The answers of the Python release, from `parity/export_fixtures.py`.
use chrono::DateTime;
use cyberfriend_core::{
    app::documents::{
        chunking::{ProseChunker, detect_headings, split_lines},
        fencing::neutralise,
        links::links_from_message,
        model::{DocumentFormat, TextSegment},
        pipeline::content_hash,
        policy::{ChunkingLimits, DocumentPolicy, ExternalPolicy, ExternalSource, ParsingLimits},
        sniffing::{declared_format, sniff},
    },
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::Message,
    },
};
use serde_json::{Map, Value, json};

const HOSTS: [&str; 10] = [
    "com",
    "test",
    "so",
    "org",
    "net",
    "io",
    "example",
    "app",
    "dev",
    "localhost",
];

fn segments(text: &str) -> Vec<TextSegment> {
    detect_headings(split_lines(text), "p. 1")
}

fn headings(text: &str) -> Value {
    segments(text)
        .iter()
        .filter(|s| s.is_heading())
        .map(|s| json!([s.text, s.location, s.heading_level]))
        .collect()
}

fn chunks(text: &str) -> Value {
    let limits = ChunkingLimits {
        max_tokens: 40,
        overlap_tokens: 12,
        ..Default::default()
    };
    let found = ProseChunker::new(limits).chunk(&segments(text));
    if found.is_empty() {
        return json!([]);
    }
    let parts: Vec<_> = found
        .iter()
        .flat_map(|chunk| {
            [
                chunk.ordinal.to_string(),
                chunk.text.clone(),
                chunk.location.clone(),
                chunk.heading.clone().unwrap_or_else(|| "None".into()),
            ]
        })
        .collect();
    let digest = content_hash(parts.join("\u{1f}").as_bytes());
    json!([found.len(), digest[..16]])
}

fn links(text: &str) -> Vec<String> {
    let policy = DocumentPolicy {
        external: ExternalPolicy {
            enabled: true,
            sources: vec![ExternalSource {
                name: "any".into(),
                hosts: HOSTS.map(str::to_owned).into(),
                ..Default::default()
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    let message = Message::new(
        1,
        ChannelRef::new("discord", 1),
        PersonRef::new("discord", 1),
        text,
        DateTime::UNIX_EPOCH,
    );
    links_from_message(&message, &policy)
        .into_iter()
        .map(|link| link.url)
        .collect()
}

fn sniffed(data: &[u8]) -> Option<&'static str> {
    match sniff(data, &ParsingLimits::default()) {
        Ok(DocumentFormat::PlainText) => None,
        Ok(format) => Some(format.as_str()),
        Err(reason) => Some(reason.as_str()),
    }
}

fn utf16(text: &str) -> Vec<u8> {
    std::iter::once(0xfeff)
        .chain(text.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Every answer but null, false and [], which the fixtures leave out.
fn answers(text: &str) -> Map<String, Value> {
    let neutralised = neutralise(text);
    let all = json!({
        "chunks": chunks(text),
        "chunks_of_many_lines": chunks(&[text; 12].join("\n")),
        "chunks_of_one_line": chunks(&[text; 12].join(" ")),
        "declared_by_name": declared_format(text, None).map(DocumentFormat::as_str),
        "declared_by_type": declared_format("notes", Some(text)).map(DocumentFormat::as_str),
        "headings": headings(text),
        "links": links(text),
        "neutralised": (neutralised != text).then_some(neutralised),
        "sniffed": sniffed(text.as_bytes()),
        "sniffed_utf16": sniffed(&utf16(text)),
    });
    let Value::Object(mut all) = all else {
        unreachable!()
    };
    all.retain(|_, value| ![json!(null), json!(false), json!([])].contains(value));
    all
}

#[test]
fn text_functions_answer_as_in_python() {
    let cases: Vec<(String, Map<String, Value>)> =
        serde_json::from_str(include_str!("../fixtures/documents.json")).unwrap();
    let differences: Vec<_> = cases
        .iter()
        .map(|(text, expected)| (text, expected, answers(text)))
        .filter(|(_, expected, actual)| actual != *expected)
        .map(|(text, expected, actual)| {
            format!("{text:?}\n  python {expected:?}\n  rust   {actual:?}")
        })
        .collect();
    assert!(cases.len() > 1000);
    assert!(
        differences.is_empty(),
        "{} differences\n{}",
        differences.len(),
        differences.join("\n")
    );
}
