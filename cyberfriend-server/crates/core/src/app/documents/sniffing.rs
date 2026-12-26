//! Deciding what a file actually is.
//!
//! The format must be on the allowlist, and it is decided by the file's *content*, with which the
//! uploader's claim must agree. A disagreement between claim and content is itself a signal, and
//! the file is skipped rather than parsed as whichever of the two we happened to prefer.
use std::{collections::BTreeSet, io::Cursor};

use zip::{read::Config, unstable::read::ZipIterable};

use super::{
    model::{DocumentFormat, SkipReason},
    policy::ParsingLimits,
};
use crate::pytext;

/// How much of a file is looked at to classify it, so classification cannot be made expensive.
const SNIFF_BYTES: usize = 8192;

const PDF_MAGIC: &[u8] = b"%PDF-";
const ZIP_MAGIC: &[u8] = b"PK\x03\x04";
const XML_PREFIXES: [&[u8]; 2] = [b"<?xml", b"<!doctype"];
const BOMS: [&[u8]; 3] = [b"\xef\xbb\xbf", b"\xff\xfe", b"\xfe\xff"];

const DOCX_MARKER: &str = "word/document.xml";

/// What the file is, or why we will not touch it.
pub type SniffResult = Result<DocumentFormat, SkipReason>;

/// Whether the format is plain text underneath. A claim and a sniff must agree on this; which text
/// subtype it is comes from the name, because the bytes are the same.
///
/// XML belongs here because an XML document with no declaration is indistinguishable from prose
/// that opens with a tag, and forcing a decision would skip valid files.
fn is_text(format: DocumentFormat) -> bool {
    !matches!(format, DocumentFormat::Pdf | DocumentFormat::Docx)
}

fn format_of_extension(extension: &str) -> Option<DocumentFormat> {
    Some(match extension {
        "txt" | "text" | "log" => DocumentFormat::PlainText,
        "md" | "markdown" => DocumentFormat::Markdown,
        "csv" | "tsv" => DocumentFormat::Csv,
        "pdf" => DocumentFormat::Pdf,
        "docx" => DocumentFormat::Docx,
        "xml" => DocumentFormat::Xml,
        _ => return None,
    })
}

fn format_of_media_type(media_type: &str) -> Option<DocumentFormat> {
    match media_type {
        "text/tab-separated-values" => Some(DocumentFormat::Csv),
        "text/xml" => Some(DocumentFormat::Xml),
        other => DocumentFormat::parse(other),
    }
}

/// The lower-cased extension of the last path component. A leading dot starts a hidden file's name,
/// not an extension.
fn extension(filename: &str) -> Option<String> {
    let name = filename
        .split('/')
        .rfind(|part| !part.is_empty() && *part != ".")?;
    let (stem, extension) = name.rsplit_once('.')?;
    (!stem.is_empty() && !extension.is_empty()).then(|| extension.to_lowercase())
}

/// What the uploader claims this is, from its name and declared type.
///
/// The name wins: Discord derives the type from it anyway, and the mismatch that matters is
/// against the bytes.
pub fn declared_format(filename: &str, media_type: Option<&str>) -> Option<DocumentFormat> {
    extension(filename)
        .and_then(|extension| format_of_extension(&extension))
        .or_else(|| {
            let essence = media_type?.split(';').next()?;
            format_of_media_type(&pytext::strip(essence).to_lowercase())
        })
}

fn is_ascii_space(byte: &u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn starts_as_xml(sample: &[u8]) -> bool {
    let text = BOMS
        .iter()
        .find_map(|bom| sample.strip_prefix(*bom))
        .unwrap_or(sample);
    let start = text.iter().take_while(|byte| is_ascii_space(byte)).count();
    let text = &text[start..];
    XML_PREFIXES.iter().any(|prefix| {
        text.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    })
}

/// A cheap binary test: NUL bytes, or too much unprintable content.
fn looks_textual(sample: &[u8]) -> bool {
    let printable = sample
        .iter()
        .filter(|&&byte| matches!(byte, 9 | 10 | 13 | 32..=126 | 128..))
        .count();
    !sample.contains(&0) && printable as f64 / sample.len() as f64 > 0.85
}

/// Classifies a zip container, and refuses one shaped like a bomb.
///
/// The declared sizes are attacker-controlled, so they are no guarantee (the extractor enforces
/// the real limit as it reads), but a file that announces a terabyte is not worth opening at all.
fn sniff_zip(data: &[u8], limits: &ParsingLimits) -> SniffResult {
    let unreadable = |_| SkipReason::NotAllowlisted;
    // Unlike `ZipArchive`, this gives the entry count before it reads any entry, and it does not
    // merge the entries that share a name.
    let mut archive =
        ZipIterable::try_new(Cursor::new(data), Config::default()).map_err(unreadable)?;
    if archive.len() > limits.max_archive_entries {
        return Err(SkipReason::ExtractedTooLarge);
    }

    let mut declared: u64 = 0;
    let mut climbs = false;
    let mut is_docx = false;
    for entry in archive.files().map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let name = entry.name().map_err(unreadable)?;
        declared = declared.saturating_add(entry.size());
        climbs |= name.split('/').any(|part| part == "..");
        is_docx |= name == DOCX_MARKER;
    }
    if declared > limits.max_extracted_bytes as u64
        || declared as f64 / data.len() as f64 > limits.max_expansion_ratio
    {
        return Err(SkipReason::ExtractedTooLarge);
    }
    // A zip that is not a document is just an archive, and archives are not on the allowlist.
    if climbs || !is_docx {
        return Err(SkipReason::NotAllowlisted);
    }
    Ok(DocumentFormat::Docx)
}

/// Classifies by content alone. No filename reaches this function.
pub fn sniff(data: &[u8], limits: &ParsingLimits) -> SniffResult {
    if data.is_empty() {
        return Err(SkipReason::Empty);
    }
    let sample = &data[..data.len().min(SNIFF_BYTES)];
    if sample.starts_with(PDF_MAGIC) {
        return Ok(DocumentFormat::Pdf);
    }
    if sample.starts_with(ZIP_MAGIC) {
        return sniff_zip(data, limits);
    }
    if starts_as_xml(sample) {
        return Ok(DocumentFormat::Xml);
    }
    if looks_textual(sample) {
        return Ok(DocumentFormat::PlainText);
    }
    Err(SkipReason::NotAllowlisted)
}

/// Decides whether to parse this file, and as what.
///
/// Both the claim and the content must be allowlisted, and they must agree. The result is the
/// sniffed format, refined to a text subtype from the claim where the bytes cannot say.
pub fn classify(
    data: &[u8],
    filename: &str,
    media_type: Option<&str>,
    allowed: &BTreeSet<DocumentFormat>,
    limits: &ParsingLimits,
) -> SniffResult {
    if data.len() > limits.max_input_bytes {
        return Err(SkipReason::TooLarge);
    }
    let claimed = declared_format(filename, media_type)
        .filter(|format| allowed.contains(format))
        .ok_or(SkipReason::NotAllowlisted)?;
    let sniffed = sniff(data, limits)?;
    if claimed == sniffed || (is_text(claimed) && is_text(sniffed)) {
        Ok(claimed)
    } else {
        Err(SkipReason::FormatMismatch)
    }
}
