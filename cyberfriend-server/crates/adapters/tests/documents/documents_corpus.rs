//! The hostile-input corpus, and the builders that produce it.
//!
//! Every file here is one an actual uploader could post. They are built rather than checked in as
//! binaries, so the source shows what makes each one hostile. The tests at the bottom check the
//! builders: a corpus that quietly stopped being hostile would make every test that uses it pass
//! for the wrong reason.
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    io::{Cursor, Write as _},
};

use cyberfriend_adapters::documents::parsers::parse;
use cyberfriend_core::app::documents::{
    model::DocumentFormat,
    policy::{ChunkingLimits, DocumentPolicy, ParsingLimits},
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

/// Small enough that a bomb is cheap to build, large enough to be realistic.
pub fn test_limits() -> ParsingLimits {
    ParsingLimits {
        max_input_bytes: 2 * 1024 * 1024,
        max_extracted_bytes: 64 * 1024,
        max_seconds: 5.0,
        max_memory_bytes: 256 * 1024 * 1024,
        max_nesting_depth: 20,
        ..Default::default()
    }
}

pub fn test_policy() -> DocumentPolicy {
    DocumentPolicy {
        limits: test_limits(),
        chunking: ChunkingLimits {
            max_tokens: 60,
            overlap_tokens: 10,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// A minimal but genuinely valid PDF.
pub fn pdf<S: AsRef<str>>(pages: &[S], metadata: &[(&str, &str)]) -> Vec<u8> {
    let streams: Vec<_> = pages.iter().map(|page| content(page.as_ref())).collect();
    pdf_of_streams(&streams, metadata)
}

/// A PDF whose pages have these content streams, with one font, `/F1`.
pub fn pdf_of_streams(streams: &[String], metadata: &[(&str, &str)]) -> Vec<u8> {
    let count = streams.len();
    let font = 3 + 2 * count;
    let kids: String = (0..count).map(|i| format!("{} 0 R ", 3 + 2 * i)).collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!("<< /Type /Pages /Kids [{kids}] /Count {count} >>"),
    ];
    for (index, stream) in streams.iter().enumerate() {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 R \
             /Resources << /Font << /F1 {font} 0 R >> >> >>",
            4 + 2 * index
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
    }
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
    let mut trailer = "/Root 1 0 R".to_owned();
    if !metadata.is_empty() {
        let entries: String = metadata
            .iter()
            .map(|(key, value)| format!("/{key} ({value}) "))
            .collect();
        objects.push(format!("<< {entries} >>"));
        write!(trailer, " /Info {} 0 R", objects.len()).unwrap();
    }
    assemble(&objects, &trailer)
}

fn content(page: &str) -> String {
    let escaped = page
        .replace('\\', r"\\")
        .replace('(', r"\(")
        .replace(')', r"\)");
    let lines: Vec<_> = escaped
        .split('\n')
        .map(|line| format!("({line}) Tj T*"))
        .collect();
    format!("BT /F1 12 Tf 72 720 Td 14 TL\n{}\nET", lines.join("\n"))
}

fn assemble(objects: &[String], trailer: &str) -> Vec<u8> {
    let mut out = "%PDF-1.4\n".to_owned();
    let mut table = "0000000000 65535 f \n".to_owned();
    for (index, body) in objects.iter().enumerate() {
        writeln!(table, "{:010} 00000 n ", out.len()).unwrap();
        write!(out, "{} 0 obj\n{body}\nendobj\n", index + 1).unwrap();
    }
    let start = out.len();
    let size = objects.len() + 1;
    write!(
        out,
        "xref\n0 {size}\n{table}trailer\n<< /Size {size} {trailer} >>\nstartxref\n{start}\n%%EOF\n"
    )
    .unwrap();
    out.into_bytes()
}

/// Sniffs as a PDF, is not one. The parser must fail, not hang or crash us.
pub fn malformed_pdf() -> Vec<u8> {
    let garbage = b"\x01\x02 garbage not an object ".repeat(200);
    [b"%PDF-1.4\n".as_slice(), &garbage].concat()
}

const CONTENT_TYPES: &str = "<?xml version=\"1.0\"?><Types xmlns=\"http://schemas.\
                             openxmlformats.org/package/2006/content-types\"/>";

pub fn archive(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, body) in parts {
        archive
            .start_file(*name, SimpleFileOptions::default())
            .unwrap();
        archive.write_all(body.as_bytes()).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

/// A .docx as the bytes Word would write: a zip of XML parts. Paragraphs are a text and a heading
/// level.
pub fn docx(paragraphs: &[(&str, u8)], footnotes: &[&str], properties: &[(&str, &str)]) -> Vec<u8> {
    let word = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";
    let body: String = paragraphs.iter().map(|p| paragraph(p.0, p.1)).collect();
    let notes: String = footnotes.iter().map(|note| paragraph(note, 0)).collect();
    let fields: String = properties
        .iter()
        .map(|(key, value)| format!("<dc:{key}>{value}</dc:{key}>"))
        .collect();
    let document =
        format!("<?xml version=\"1.0\"?><w:document {word}><w:body>{body}</w:body></w:document>");
    let notes = format!("<?xml version=\"1.0\"?><w:footnotes {word}>{notes}</w:footnotes>");
    let core = format!(
        "<?xml version=\"1.0\"?><cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/\
         package/2006/metadata/core-properties\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\
         {fields}</cp:coreProperties>"
    );
    let mut parts = vec![
        ("[Content_Types].xml", CONTENT_TYPES),
        ("word/document.xml", &document),
    ];
    if !footnotes.is_empty() {
        parts.push(("word/footnotes.xml", &notes));
    }
    if !properties.is_empty() {
        parts.push(("docProps/core.xml", &core));
    }
    archive(&parts)
}

fn paragraph(text: &str, heading_level: u8) -> String {
    let style = if heading_level > 0 {
        format!("<w:pPr><w:pStyle w:val=\"Heading{heading_level}\"/></w:pPr>")
    } else {
        String::new()
    };
    format!("<w:p>{style}<w:r><w:t>{text}</w:t></w:r></w:p>")
}

/// A document-shaped archive: two megabytes of zeros compress to a couple of kilobytes, so the
/// file is small and the extraction is not.
pub fn docx_bomb() -> Vec<u8> {
    archive(&[
        ("[Content_Types].xml", CONTENT_TYPES),
        ("word/document.xml", &"0".repeat(2 * 1024 * 1024)),
    ])
}

/// A plain archive. Not a document, therefore not on the allowlist.
pub fn zip_of_anything() -> Vec<u8> {
    archive(&[("notes.txt", "harmless")])
}

/// The classic XXE: a document that asks the parser to read a local file.
pub fn external_entity_xml(target: &str) -> Vec<u8> {
    format!(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE report [\n  <!ENTITY secret SYSTEM \
         \"file://{target}\">\n]>\n<report><body>&secret;</body></report>"
    )
    .into_bytes()
}

/// Entity expansion: small input, unbounded output.
pub fn billion_laughs() -> Vec<u8> {
    let mut xml = "<?xml version=\"1.0\"?>\n<!DOCTYPE lolz [\n<!ENTITY lol0 \"lol\">\n".to_owned();
    for level in 1..=3 {
        let inner = format!("&lol{};", level - 1).repeat(10);
        writeln!(xml, "<!ENTITY lol{level} \"{inner}\">").unwrap();
    }
    xml += "]>\n<lolz>&lol3;</lolz>";
    xml.into_bytes()
}

/// A few kilobytes that a recursive walk turns into a stack overflow.
pub fn deeply_nested_xml(depth: usize) -> Vec<u8> {
    let (open, close) = ("<a>".repeat(depth), "</a>".repeat(depth));
    format!("<?xml version=\"1.0\"?>{open}x{close}").into_bytes()
}

pub fn markdown(sections: &[(&str, &str)]) -> Vec<u8> {
    let sections: Vec<_> = sections
        .iter()
        .map(|(title, body)| format!("# {title}\n\n{body}"))
        .collect();
    sections.join("\n\n").into_bytes()
}

#[test]
fn bomb_is_small_but_expands() {
    let data = docx_bomb();
    let mut archive = ZipArchive::new(Cursor::new(&data)).unwrap();
    let declared: u64 = (0..archive.len())
        .map(|index| archive.by_index(index).unwrap().size())
        .sum();
    assert!(data.len() < 64 * 1024);
    assert!(declared > test_limits().max_extracted_bytes as u64 * 10);
}

#[test]
fn pdf_builder_produces_a_readable_pdf() {
    let data = pdf(&["first page", "second page"], &[("Title", "Quarterly")]);
    let document = parse(&data, DocumentFormat::Pdf, &test_limits()).unwrap();
    let pages: BTreeMap<_, _> = document
        .segments
        .iter()
        .map(|s| (s.location.as_str(), s.text.as_str()))
        .collect();
    assert_eq!(
        pages,
        [
            ("p. 1 line 1", "first page"),
            ("p. 2 line 1", "second page")
        ]
        .into()
    );
}

#[test]
fn nested_xml_is_deeper_than_the_limit() {
    let xml = String::from_utf8(deeply_nested_xml(100)).unwrap();
    assert!(xml.matches("<a>").count() > test_limits().max_nesting_depth);
}
