//! Text extraction from the allowlisted formats.
//!
//! Everything here runs against bytes an arbitrary server member uploaded, and is expected to be
//! attacked:
//!
//! - nothing is trusted from the container: declared sizes, entity declarations and nesting depth
//!   are all attacker-controlled;
//! - extraction is *metered*, so a file that decompresses forever is abandoned partway;
//! - XML with a DTD is refused, and with it every entity declaration and external reference, in
//!   every format that is XML underneath, which includes .docx;
//! - a failure is a skip, never an error or a panic.
//!
//! The time and memory limits are *not* here, because a parser that hangs cannot enforce its own
//! timeout. They are in [`isolation`](super::isolation), which kills the process.
use std::{
    borrow::Cow,
    io::{Cursor, Read},
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    sync::LazyLock,
};

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use cyberfriend_core::{
    app::documents::{
        chunking::{detect_headings, split_lines},
        model::{
            DocumentFormat, ExtractedDocument, Metadata, ParseOutcome, SkipReason, TextSegment,
        },
        policy::ParsingLimits,
    },
    pytext::strip,
};
use encoding_rs::Encoding;
use regex::bytes::Regex;
use roxmltree::Node;
use zip::{ZipArchive, result::ZipError};

use super::{csv_rows, pdf};

const DOCX_BODY: &str = "word/document.xml";
/// Word stores notes outside the body, and no reader ever scrolls to them: which is why they are
/// indexed, and why they are fenced as content like everything else.
const DOCX_NOTES: [(&str, &str); 2] = [
    ("word/footnotes.xml", "footnote"),
    ("word/endnotes.xml", "endnote"),
];
const DOCX_CORE_PROPERTIES: &str = "docProps/core.xml";

const WORD: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";

const DEEPEST_HEADING: u8 = 6;

/// A running total of extracted text, checked as it is produced.
///
/// Declared sizes are a hint; this is the enforcement.
struct Budget {
    left: usize,
}

impl Budget {
    fn take<T: AsRef<str>>(&mut self, text: T) -> Result<T, SkipReason> {
        self.left = self
            .left
            .checked_sub(text.as_ref().len())
            .ok_or(SkipReason::ExtractedTooLarge)?;
        Ok(text)
    }
}

type Extracted = Result<(Vec<TextSegment>, Metadata), SkipReason>;

/// Extracts text, or says why not.
///
/// A panic in a parsing library counts as a file it could not parse: the caller is an ingestion
/// loop, and one unparseable upload must cost that upload and nothing else.
pub fn parse(data: &[u8], format: DocumentFormat, limits: &ParsingLimits) -> ParseOutcome {
    let extracted = catch_unwind(AssertUnwindSafe(|| extract(data, format, limits)));
    let (segments, metadata) = extracted.unwrap_or(Err(SkipReason::ParserFailed))?;
    let document = ExtractedDocument {
        media_type: format,
        title: title(&segments, &metadata),
        segments,
        metadata,
    };
    if document.is_empty() {
        return Err(SkipReason::Empty);
    }
    Ok(document)
}

fn extract(data: &[u8], format: DocumentFormat, limits: &ParsingLimits) -> Extracted {
    let mut budget = Budget {
        left: limits.max_extracted_bytes,
    };
    let segments = match format {
        DocumentFormat::Pdf => return pdf_document(data, &mut budget),
        DocumentFormat::Docx => return docx_document(data, limits, &mut budget),
        DocumentFormat::Xml => xml_segments(data, limits, &mut budget)?,
        DocumentFormat::Csv => csv_segments(data, &mut budget)?,
        DocumentFormat::PlainText | DocumentFormat::Markdown => {
            let text = budget.take(decode(data))?;
            detect_headings(split_lines(&text), "")
        }
    };
    Ok((segments, Metadata::new()))
}

fn title(segments: &[TextSegment], metadata: &Metadata) -> Option<String> {
    metadata
        .iter()
        .filter(|(key, _)| key.to_lowercase().ends_with("title"))
        .map(|(_, value)| strip(value))
        .find(|value| !value.is_empty())
        .or_else(|| {
            let heading = segments.iter().find(|segment| segment.is_heading())?;
            Some(&heading.text)
        })
        .map(str::to_owned)
}

/// Best-effort decoding of an unknown text encoding. A wrong guess costs mojibake, never a crash.
pub fn decode(data: &[u8]) -> Cow<'_, str> {
    if let Some((encoding, bom)) = Encoding::for_bom(data) {
        return encoding.decode_without_bom_handling(&data[bom..]).0;
    }
    if let Ok(text) = std::str::from_utf8(data) {
        return Cow::Borrowed(text);
    }
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(data, true);
    let encoding = detector.guess(None, Utf8Detection::Deny);
    encoding.decode_without_bom_handling(data).0
}

/// Rows as segments, each with its column names: a bare "42, 17, closed" means nothing on its own
/// and embeds badly.
fn csv_segments(data: &[u8], budget: &mut Budget) -> Result<Vec<TextSegment>, SkipReason> {
    let rows = csv_rows::rows(&decode(data)).map_err(|_| SkipReason::ParserFailed)?;
    let mut rows = rows.iter().zip(1..).filter(|(row, _)| !row.is_empty());
    let Some((first, _)) = rows.next() else {
        return Ok(Vec::new());
    };
    let header: Vec<_> = first.iter().map(|name| strip(name)).collect();
    let heading = budget.take(header.join(", "))?;
    let mut segments = vec![TextSegment::heading(heading, "row 1", 1)];
    for (row, number) in rows {
        let cells: Vec<_> = row
            .iter()
            .enumerate()
            .map(|(index, value)| match header.get(index) {
                Some(name) => format!("{name}: {value}"),
                None => format!("column {}: {value}", index + 1),
            })
            .collect();
        let text = budget.take(cells.join("; "))?;
        segments.push(TextSegment::body(text, format!("row {number}")));
    }
    Ok(segments)
}

fn pdf_document(data: &[u8], budget: &mut Budget) -> Extracted {
    let document = pdf::load(data)?;
    let mut segments = Vec::new();
    for (page, number) in document.page_iter().zip(1..) {
        let text = budget.take(pdf::page_text(&document, page, budget.left)?)?;
        segments.extend(detect_headings(split_lines(&text), &format!("p. {number}")));
    }
    let mut metadata = pdf::metadata(&document);
    metadata.retain(|(_, value)| !strip(value).is_empty());
    for (_, value) in &metadata {
        budget.take(value)?;
    }
    Ok((segments, metadata))
}

/// XML as text, in the encoding its byte order mark or declaration names.
fn xml_text(data: &[u8]) -> Result<Cow<'_, str>, SkipReason> {
    static DECLARED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\A<\?xml[^>]*?\sencoding\s*=\s*["']([A-Za-z0-9._-]+)["']"#)
            .expect("valid pattern")
    });
    let (encoding, bom) = match Encoding::for_bom(data) {
        Some(found) => found,
        None => {
            let encoding = match DECLARED.captures(data) {
                Some(declared) => {
                    Encoding::for_label(&declared[1]).ok_or(SkipReason::ParserFailed)?
                }
                None => encoding_rs::UTF_8,
            };
            (encoding, 0)
        }
    };
    encoding
        .decode_without_bom_handling_and_without_replacement(&data[bom..])
        .ok_or(SkipReason::ParserFailed)
}

/// Parses XML with every external-resolution feature refused.
///
/// Refusing the DTD stops the entity declarations that a billion-laughs or external-entity
/// document needs; `roxmltree` never opens a file or a connection in any case.
fn with_xml<T>(
    data: &[u8],
    read: impl FnOnce(Node<'_, '_>) -> Result<T, SkipReason>,
) -> Result<T, SkipReason> {
    let text = xml_text(data)?;
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        ..Default::default()
    };
    let document = roxmltree::Document::parse_with_options(&text, options)
        .map_err(|_| SkipReason::ParserFailed)?;
    read(document.root_element())
}

/// The text among `nodes` before the first element, comments left out.
fn text_until_element<'a, 'input: 'a>(nodes: impl Iterator<Item = Node<'a, 'input>>) -> String {
    nodes
        .take_while(|node| !node.is_element())
        .filter(Node::is_text)
        .filter_map(|node| node.text())
        .collect()
}

/// The text of an element before its first child element.
fn leading_text(element: Node<'_, '_>) -> String {
    text_until_element(element.children())
}

/// `{namespace}name`.
fn qualified_name(element: Node<'_, '_>) -> String {
    let tag = element.tag_name();
    // `xmlns=""` puts an element in no namespace.
    match tag.namespace().filter(|namespace| !namespace.is_empty()) {
        Some(namespace) => format!("{{{namespace}}}{}", tag.name()),
        None => tag.name().to_owned(),
    }
}

/// Every text in the document, located by the path of its element.
///
/// Iterative and depth-bounded: a document nested ten thousand levels deep is a small file, and
/// walking it recursively is how a small file takes the process down.
fn xml_segments(
    data: &[u8],
    limits: &ParsingLimits,
    budget: &mut Budget,
) -> Result<Vec<TextSegment>, SkipReason> {
    with_xml(data, |root| {
        let mut segments = Vec::new();
        let mut stack: Vec<(Node<'_, '_>, usize, Rc<str>)> = vec![(root, 0, "".into())];
        while let Some((element, depth, path)) = stack.pop() {
            if depth > limits.max_nesting_depth {
                return Err(SkipReason::TooDeep);
            }
            let name = qualified_name(element);
            let here: Rc<str> = if path.is_empty() {
                name.into()
            } else {
                format!("{path}/{name}").into()
            };
            let tail = text_until_element(element.next_siblings().skip(1));
            for text in [leading_text(element), tail] {
                let text = strip(&text);
                if !text.is_empty() {
                    segments.push(TextSegment::body(budget.take(text)?, &*here));
                }
            }
            let children = element.children().rev().filter(Node::is_element);
            stack.extend(children.map(|child| (child, depth + 1, here.clone())));
        }
        Ok(segments)
    })
}

type Archive<'a> = ZipArchive<Cursor<&'a [u8]>>;

/// Reads one zip member, refusing one that expands past the limit whatever size it declares.
fn docx_part(
    archive: &mut Archive<'_>,
    name: &str,
    limits: &ParsingLimits,
) -> Result<Option<Vec<u8>>, SkipReason> {
    let limit = limits.max_extracted_bytes as u64;
    let part = match archive.by_name(name) {
        Ok(part) => part,
        Err(ZipError::FileNotFound) => return Ok(None),
        Err(_) => return Err(SkipReason::ParserFailed),
    };
    if part.size() > limit {
        return Err(SkipReason::ExtractedTooLarge);
    }
    let mut data = Vec::new();
    part.take(limit + 1)
        .read_to_end(&mut data)
        .map_err(|_| SkipReason::ParserFailed)?;
    if data.len() as u64 > limit {
        return Err(SkipReason::ExtractedTooLarge);
    }
    Ok(Some(data))
}

fn docx_document(data: &[u8], limits: &ParsingLimits, budget: &mut Budget) -> Extracted {
    let mut archive = ZipArchive::new(Cursor::new(data)).map_err(|_| SkipReason::ParserFailed)?;
    let body = docx_part(&mut archive, DOCX_BODY, limits)?.ok_or(SkipReason::ParserFailed)?;
    let mut segments = docx_paragraphs(&body, "paragraph", heading_level, budget)?;
    for (name, label) in DOCX_NOTES {
        if let Some(notes) = docx_part(&mut archive, name, limits)? {
            segments.extend(docx_paragraphs(&notes, label, |_| 0, budget)?);
        }
    }
    let metadata = match docx_part(&mut archive, DOCX_CORE_PROPERTIES, limits)? {
        Some(core) => docx_properties(&core, budget)?,
        None => Metadata::new(),
    };
    Ok((segments, metadata))
}

/// The paragraphs that hold text, each numbered among all of them.
fn docx_paragraphs(
    part: &[u8],
    label: &str,
    level: impl Fn(Node<'_, '_>) -> u8,
    budget: &mut Budget,
) -> Result<Vec<TextSegment>, SkipReason> {
    with_xml(part, |root| {
        let mut segments = Vec::new();
        let paragraphs = root.descendants().filter(|n| n.has_tag_name((WORD, "p")));
        for (paragraph, number) in paragraphs.zip(1..) {
            let runs = paragraph
                .descendants()
                .filter(|n| n.has_tag_name((WORD, "t")));
            let text: String = runs.map(leading_text).collect();
            let text = budget.take(strip(&text))?;
            if !text.is_empty() {
                let location = format!("{label} {number}");
                segments.push(TextSegment::heading(text, location, level(paragraph)));
            }
        }
        Ok(segments)
    })
}

fn word_child<'a, 'input>(parent: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    let mut children = parent.children();
    children.find(|child| child.has_tag_name((WORD, name)))
}

/// 0 for a paragraph whose style is not a heading.
fn heading_level(paragraph: Node<'_, '_>) -> u8 {
    let style = word_child(paragraph, "pPr")
        .and_then(|properties| word_child(properties, "pStyle")?.attribute((WORD, "val")))
        .unwrap_or_default()
        .to_lowercase();
    if !style.starts_with("heading") {
        return 0;
    }
    let digits: String = style.chars().filter(char::is_ascii_digit).collect();
    match digits.trim_start_matches('0') {
        "" => u8::from(digits.is_empty()),
        digits => digits.parse().unwrap_or(u8::MAX).min(DEEPEST_HEADING),
    }
}

fn docx_properties(core: &[u8], budget: &mut Budget) -> Result<Metadata, SkipReason> {
    with_xml(core, |root| {
        let mut metadata = Metadata::new();
        for property in root.children().filter(Node::is_element) {
            let value = leading_text(property);
            let value = strip(&value);
            if !value.is_empty() {
                let name = property.tag_name().name().to_owned();
                metadata.push((name, budget.take(value)?.to_owned()));
            }
        }
        Ok(metadata)
    })
}
