//! What a font of a PDF tells: which text a string of character codes stands for, and how wide it
//! is.
use std::{collections::HashMap, sync::LazyLock};

use lopdf::{Dictionary, Document, Encoding, Object, dictionary};
use regex::bytes::Regex;

use super::MAX_STREAM_BYTES;

/// Width of a character whose simple font does not say, in thousandths of the font size.
const DEFAULT_WIDTH: f64 = 500.0;

/// The same for a composite font, as the PDF standard has it.
const DEFAULT_COMPOSITE_WIDTH: f64 = 1000.0;

pub struct Font<'a> {
    codes: Codes<'a>,
    widths: HashMap<u16, f64>,
    default_width: f64,
}

enum Codes<'a> {
    /// One byte is one character: the text of each.
    Simple(Vec<String>),
    /// Characters are two bytes.
    Composite(Encoding<'a>),
}

impl<'a> Font<'a> {
    pub fn load(document: &'a Document, resources: &'a Dictionary, name: &[u8]) -> Option<Self> {
        let font = resources
            .get_deref(b"Font", document)
            .and_then(Object::as_dict)
            .and_then(|fonts| fonts.get_deref(name, document))
            .and_then(Object::as_dict)
            .ok()?;
        let subtype = font.get(b"Subtype").and_then(Object::as_name);
        if subtype.is_ok_and(|subtype| subtype == b"Type0") {
            return Self::composite(document, font);
        }
        Some(Self {
            codes: Codes::Simple(simple_codes(document, font)?),
            widths: simple_widths(document, font).unwrap_or_default(),
            default_width: DEFAULT_WIDTH,
        })
    }

    fn composite(document: &'a Document, font: &'a Dictionary) -> Option<Self> {
        let encoding = font
            .get_font_encoding_with_limit(document, MAX_STREAM_BYTES)
            .ok()?;
        let descendant = font
            .get_deref(b"DescendantFonts", document)
            .and_then(Object::as_array)
            .ok()
            .and_then(|fonts| dereference(document, fonts.first()?)?.as_dict().ok());
        let widths =
            descendant.and_then(|font| font.get_deref(b"W", document).ok()?.as_array().ok());
        Some(Self {
            codes: Codes::Composite(encoding),
            widths: widths
                .map(|widths| composite_widths(document, widths))
                .unwrap_or_default(),
            default_width: descendant
                .and_then(|font| font.get_deref(b"DW", document).ok()?.as_float_f64().ok())
                .unwrap_or(DEFAULT_COMPOSITE_WIDTH),
        })
    }

    pub fn decode(&self, bytes: &[u8]) -> String {
        match &self.codes {
            Codes::Simple(texts) => bytes
                .iter()
                .map(|byte| texts[usize::from(*byte)].as_str())
                .collect(),
            Codes::Composite(encoding) => encoding.bytes_to_string(bytes).unwrap_or_default(),
        }
    }

    /// The width of each character, in thousandths of the font size, and whether it is the
    /// one-byte space that word spacing applies to.
    pub fn widths(&self, bytes: &[u8]) -> impl Iterator<Item = (f64, bool)> {
        let is_simple = matches!(self.codes, Codes::Simple(_));
        let length = if is_simple { 1 } else { 2 };
        bytes.chunks(length).map(move |code| {
            let number = code.iter().fold(0, |n, byte| n << 8 | u16::from(*byte));
            let width = self.widths.get(&number).copied();
            (width.unwrap_or(self.default_width), code == b" ")
        })
    }
}

fn dereference<'a>(document: &'a Document, object: &'a Object) -> Option<&'a Object> {
    document.dereference(object).ok().map(|(_, object)| object)
}

/// The text of each one-byte code.
fn decoded(document: &Document, font: &Dictionary) -> Option<Vec<String>> {
    let encoding = font
        .get_font_encoding_with_limit(document, MAX_STREAM_BYTES)
        .ok()?;
    let text = |byte| encoding.bytes_to_string(&[byte]).unwrap_or_default();
    Some((0..=u8::MAX).map(text).collect())
}

/// `lopdf` gives up an encoding altogether over a single glyph name that it does not know, so the
/// names are looked up here one by one. A code whose name says nothing keeps its usual meaning.
fn simple_codes(document: &Document, font: &Dictionary) -> Option<Vec<String>> {
    if font.has(b"ToUnicode") {
        return decoded(document, font);
    }
    let encoding = font.get_deref(b"Encoding", document).ok();
    let (base, names) = match encoding.map(Object::as_dict) {
        Some(Ok(encoding)) => (
            encoding.get_deref(b"BaseEncoding", document).ok(),
            listed_names(document, encoding).unwrap_or_default(),
        ),
        Some(Err(_)) => (encoding, Vec::new()),
        None => (None, built_in_names(document, font).unwrap_or_default()),
    };
    let mut texts = decoded(document, &font_encoded(base.cloned()))?;
    for (code, name) in names {
        if let Some(text) = glyph_text(document, &name) {
            texts[usize::from(code)] = text;
        }
    }
    Some(texts)
}

fn font_encoded(encoding: Option<Object>) -> Dictionary {
    let mut font = dictionary! { "Type" => "Font", "Subtype" => "Type1" };
    if let Some(encoding) = encoding {
        font.set("Encoding", encoding);
    }
    font
}

/// What a glyph name such as `ecaron`, `f_i`, `uni0159` or `a.alt` stands for.
fn glyph_text(document: &Document, name: &[u8]) -> Option<String> {
    let name = name.split(|byte| *byte == b'.').next()?;
    name.split(|byte| *byte == b'_')
        .map(|part| known_glyph(document, part).or_else(|| numbered_glyph(part)))
        .collect()
}

fn known_glyph(document: &Document, name: &[u8]) -> Option<String> {
    let differences = vec![Object::Integer(0), Object::Name(name.to_vec())];
    let encoding = dictionary! { "Type" => "Encoding", "Differences" => differences };
    let font = font_encoded(Some(encoding.into()));
    let encoding = font.get_font_encoding_with_limit(document, MAX_STREAM_BYTES);
    // Code 0 stands for nothing unless the name is known.
    let text = encoding.ok()?.bytes_to_string(&[0]).ok()?;
    Some(text).filter(|text| !text.is_empty())
}

/// `uni0159` or `u0159`.
fn numbered_glyph(name: &[u8]) -> Option<String> {
    let name = std::str::from_utf8(name).ok()?;
    let digits = name.strip_prefix("uni").or(name.strip_prefix('u'))?;
    let number = u32::from_str_radix(digits, 16).ok()?;
    (digits.len() >= 4)
        .then(|| char::from_u32(number))?
        .map(String::from)
}

/// Names by code, from an encoding's list of differences: `code name name ... code name ...`.
fn listed_names(document: &Document, encoding: &Dictionary) -> Option<Vec<(u8, Vec<u8>)>> {
    let differences = encoding.get_deref(b"Differences", document).ok()?;
    let mut code = 0_u8;
    let mut names = Vec::new();
    for entry in differences.as_array().ok()? {
        if let Ok(name) = entry.as_name() {
            names.push((code, name.to_vec()));
            code = code.wrapping_add(1);
        } else {
            code = u8::try_from(entry.as_i64().ok()?).ok()?;
        }
    }
    Some(names)
}

/// Names by code, from the font program embedded for a font that says nothing itself.
///
/// This is how TeX writes its fonts, whose ligatures and accented letters have codes of their own:
/// without it "file" would be read as "le".
fn built_in_names(document: &Document, font: &Dictionary) -> Option<Vec<(u8, Vec<u8>)>> {
    static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\bdup\s+([0-9]{1,3})\s*/([^\s/]+)\s+put\b").expect("valid pattern")
    });
    let program = font
        .get_deref(b"FontDescriptor", document)
        .and_then(Object::as_dict)
        .and_then(|descriptor| descriptor.get_deref(b"FontFile", document))
        .and_then(Object::as_stream)
        .and_then(|program| program.get_plain_content_with_limit(MAX_STREAM_BYTES))
        .ok()?;
    let names = ENTRY.captures_iter(&program).filter_map(|entry| {
        let code = std::str::from_utf8(&entry[1]).ok()?.parse().ok()?;
        Some((code, entry[2].to_vec()))
    });
    Some(names.collect())
}

fn simple_widths(document: &Document, font: &Dictionary) -> Option<HashMap<u16, f64>> {
    let first = font.get_deref(b"FirstChar", document).ok()?.as_i64().ok()?;
    let widths = font.get_deref(b"Widths", document).ok()?.as_array().ok()?;
    let codes = u16::try_from(first).ok()?..=u16::MAX;
    let known = codes.zip(widths).filter_map(|(code, width)| {
        let width = dereference(document, width)?.as_float_f64().ok()?;
        Some((code, width))
    });
    Some(known.collect())
}

/// Reads `first [width width ...]` and `first last width`, mixed.
fn composite_widths(document: &Document, entries: &[Object]) -> HashMap<u16, f64> {
    let mut widths = HashMap::new();
    let mut entries = entries
        .iter()
        .map_while(|entry| dereference(document, entry));
    let code = |entry: &Object| u16::try_from(entry.as_i64().ok()?).ok();
    while let (Some(first), Some(next)) = (entries.next().and_then(code), entries.next()) {
        if let Ok(list) = next.as_array() {
            let list = list.iter().map(|width| width.as_float_f64().ok());
            let known = (first..=u16::MAX).zip(list);
            widths.extend(known.filter_map(|(code, width)| Some((code, width?))));
        } else if let (Some(last), Some(Ok(width))) =
            (code(next), entries.next().map(Object::as_float_f64))
        {
            widths.extend((first..=last).map(|code| (code, width)));
        }
    }
    widths
}

#[cfg(test)]
mod tests {
    use lopdf::Stream;

    use super::*;

    fn with_font<T>(font: Dictionary, look: impl FnOnce(Font<'_>) -> T) -> T {
        let resources = dictionary! { "Font" => dictionary! { "F1" => font } };
        let document = Document::new();
        look(Font::load(&document, &resources, b"F1").unwrap())
    }

    #[test]
    fn differences_with_an_unknown_name_still_give_the_others() {
        let names: Vec<Object> = vec![
            1.into(),
            "ecaron".into(),
            "f_i".into(),
            "uni0159".into(),
            "a.alt".into(),
            65.into(),
            "g23".into(),
        ];
        let encoding = dictionary! { "BaseEncoding" => "WinAnsiEncoding", "Differences" => names };
        let font = dictionary! { "Type" => "Font", "Subtype" => "Type1", "Encoding" => encoding };
        let text = with_font(font, |font| font.decode(b"\x01\x02\x03\x04AB\xe9"));
        assert_eq!(text, "ěfiřaABé");
    }

    #[test]
    fn a_font_without_an_encoding_uses_that_of_its_program() {
        let program = b"/Encoding 256 array\ndup 12 /fi put\ndup 97 /a put\n\
            dup 7 /csquotedblright put\nreadonly def\ncurrentfile eexec \x00\xff";
        let mut document = Document::new();
        let program = document.add_object(Stream::new(Dictionary::new(), program.to_vec()));
        let font = dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "FontDescriptor" => dictionary! { "FontFile" => program },
        };
        let resources = dictionary! { "Font" => dictionary! { "F1" => font } };
        let font = Font::load(&document, &resources, b"F1").unwrap();
        assert_eq!(font.decode(b"\x0cle a"), "\u{fb01}le a");
    }

    #[test]
    fn widths_are_read_from_both_kinds_of_font() {
        let simple = dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "FirstChar" => 32,
            "Widths" => vec![250.into(), 333.into()],
        };
        let widths = with_font(simple, |font| font.widths(b" !z").collect::<Vec<_>>());
        assert_eq!(widths, [(250.0, true), (333.0, false), (500.0, false)]);

        let entries: Vec<Object> = vec![
            3.into(),
            vec![100.into(), 200.into()].into(),
            10.into(),
            11.into(),
            300.into(),
        ];
        let descendant = dictionary! { "DW" => 900, "W" => entries };
        let composite = dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "DescendantFonts" => vec![descendant.into()],
        };
        let widths = with_font(composite, |font| {
            let widths = font.widths(b"\0\x03\0\x04\0\x0b\0\x20");
            widths.map(|(width, _)| width).collect::<Vec<_>>()
        });
        assert_eq!(widths, [100.0, 200.0, 300.0, 900.0]);
    }
}
